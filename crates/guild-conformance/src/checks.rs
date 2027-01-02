//! The checks. Names start with the rule or the part of the contract that they prove.

use std::{
	collections::BTreeSet,
	future::Future,
	pin::Pin,
	process::Stdio,
	sync::Arc,
	time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use guild_client::{
	AnswerToConfirm, Client, Credential, Events, Heard, Held, RequestToConfirm,
	contract::{
		ask::*,
		common::*,
		confirmation::{Confirmation, ConfirmedAnswer, ConfirmedBy, ConfirmedRequest},
		contracts::{ApproveContract, ContractQuery, CreateContract, MoveContractRun, StartContract, VersionState},
		erasure::*,
		error::ErrorCode as E,
		event::*,
		identity::{ClearIdentity, Subject},
		ids::{AgentId, AskId, ContractId, GuidanceId, RuntimeId, WorkItemId, WorkspaceId},
		inbox::{AuditOutcome, InboxQuery, InboxReason, InboxState},
		lifecycle::{Cause, Status},
		operation::{EventOrder, EventQuery, StreamQuery},
		org::*,
		request::Received,
		runtime::*,
		signing::{GITHUB_HEADER, ID_HEADER, SIGNATURE_HEADER, Secret, TIMESTAMP_HEADER, sign_for_github},
		trigger::*,
		usage::*,
		values::*,
		work::*,
	},
};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::kit::{Desk, Kit, Office, Skipped, agent_named, client, conflict, is, key, refused, task};

type Outcome = anyhow::Result<()>;
type Check = Box<dyn Fn(Arc<Kit>) -> Pin<Box<dyn Future<Output = Outcome> + Send>>>;

/// The shortest lease that a claim may ask for.
const LEASE: u32 = 30;
/// An expired lease, the wait before the next attempt, and room for a slow machine.
const NEXT_ATTEMPT: u64 = 90;

macro_rules! checks {
	($($name:ident)*) => {
		pub fn all() -> Vec<(&'static str, Check)> {
			vec![$((stringify!($name), Box::new(|kit| Box::pin($name(kit)))),)*]
		}
	};
}

// They start in this order. The first one waits for more than a minute, and the others run beside it.
checks! {
	a_person_is_erased_from_a_workspace
	sign_in
	workspaces_and_members
	who_leaves_and_returns_is_the_same
	a_chosen_name_stays
	where_a_person_can_work
	idempotency_keys
	requests_are_checked
	contract_versions_and_availability
	connecting_and_signed_events
	agents_keep_their_id
	a_model_is_a_label
	a_runtime_archives_an_agent_by_its_id
	an_agent_moves_to_another_runtime
	an_owner_changes_a_runtime
	a_product_finds_what_it_made
	work_from_offer_to_result
	time_taken_by_the_finishing_agent
	w3_a_failed_push_comes_again
	w4_one_claim_wins
	w23_a_program_says_for_whom_it_calls
	w10_a_repeated_claim
	w6_w8_only_the_current_fence
	w15_a_killed_executor_is_replaced
	children
	a_closed_parent_closes_its_children
	a_spent_root_holds_what_is_below_it
	a_lost_scope_returns_the_work
	an_agent_cannot_name_hidden_work
	a_persons_token_does_not_let_an_agent_decide
	blockers
	a_limit_asks_a_person
	a_limit_on_children_ends_the_run
	another_tenant_learns_nothing
	disconnecting
	events_over_a_stream
	an_agent_is_seen_once_its_runtime_listens
	a_person_follows_a_workspace
	a_creator_hears_of_its_work
	follow_ups_end
	messages_while_working
	a_restart_message_ends_a_time_pause
	questions
	questions_end
	a_person_answers_elsewhere
	a_person_approves_one_request
	pauses
	comments_and_artifacts
	agents_talk_about_work_of_others
	plans_change
	a_patch_changes_the_keys_it_names
	hand_offs
	a_result_has_the_values_that_work_requires
	who_returns_text_only_gets_no_such_work
	who_only_gives_work_cannot_be_chosen
	inbox_and_audit
	who_stops_watching_hears_no_more
	reviews
	departments_and_projects
	a_project_changes
	a_key_belongs_to_one_agent
	an_agent_calls_by_itself
	a_service_reports_the_spend
	a_leader_routes
	work_for_a_role_goes_to_whoever_has_it
	nobody_checks_what_they_did
	whoever_has_the_role_reviews
	a_coordinator_routes_and_reads
	an_agent_passes_an_ask_on
	a_lead_hears_a_question_to_a_person_first
	an_agent_that_is_off_is_asked_nothing
	an_old_answer_does_not_count
	a_map_can_be_drawn
	a_workspace_changes
	a_limit_on_a_period
	a_link_lets_a_person_join
	a_new_owner_agrees_to_pay
	an_admin_has_the_last_word
	a_viewer_can_read_work_they_created_as_a_member
	the_agent_of_a_viewer_does_nothing
	labels_find_work
	a_list_begins_at_either_end
	the_log_of_a_run
	a_schedule_and_a_webhook
	the_issues_of_a_repository
	a_stopped_workspace_stands_still
	an_administrator_clears_a_sign_in
	nyxid_events
}

fn first_page() -> PageQuery {
	PageQuery::default()
}

fn claim() -> Claim {
	Claim { lease_seconds: Some(LEASE), accepts_guidance: false }
}

fn submit(summary: &str) -> Submit {
	let result = Submission { summary: summary.into(), output: None };
	Submit { result, artifacts: vec![], model: None, usage: None, continuation: None }
}

fn release(continuation: Option<&str>) -> Release {
	Release { reason: String::new(), counts: false, continuation: continuation.map(Into::into), usage: None }
}

fn moved(to: Status) -> impl Fn(&EventBody) -> Option<WorkMoved> {
	move |body| match body {
		EventBody::WorkItemMoved(moved) if moved.work_item.status == to => Some(moved.clone()),
		_ => None,
	}
}

impl Office {
	/// Creates a task, waits for its offer and claims it.
	async fn start(&self, task: &CreateWorkItem) -> anyhow::Result<(WorkItem, Held)> {
		let item = self.assign(task).await?;
		self.desk.offer(&item, 1, 15).await?;
		let briefing = self.worker().claim_work_item(&self.workspace.id, &item.id, &claim(), &key()).await?;
		Ok((item, Held::from(&briefing)))
	}
}

async fn sign_in(kit: Arc<Kit>) -> Outcome {
	kit.anonymous.get_health().await?;
	let wanted = kit.new_workspace();
	refused("no token", kit.anonymous.create_workspace(&wanted, &key()).await, E::Unauthenticated)?;
	let service = &kit.runtime.1;
	let runtime = serde_json::from_value(json!({"name":"Desk","delivery":{"type":"stream"}}))?;
	for (operation, error, allowed) in [
		("createWorkspace", service.create_workspace(&wanted, &key()).await.err(), false),
		("createRuntime", service.create_runtime(&runtime, &key()).await.err(), true),
	] {
		let Some(guild_client::Error::Refused(refusal)) = error else {
			bail!("{operation} by a service account expected person_required, got {error:?}");
		};
		ensure!(
			refusal.problem.code == E::PersonRequired && refusal.problem.approvable_on_page == Some(allowed),
			"{operation} expected person_required with approvable_on_page {allowed}, got {:?}",
			refusal.problem
		);
	}
	Ok(())
}

async fn where_a_person_can_work(kit: Arc<Kit>) -> Outcome {
	let (alice, bob) = (&kit.person, &kit.other_person);
	let workspace = alice.1.create_workspace(&kit.new_workspace(), &key()).await?;
	let id = &workspace.id;
	let mine = alice.1.get_my_workspaces().await?;
	let place = mine.workspaces.iter().find(|one| one.id == *id).context("`getMyWorkspaces` misses the new one")?;
	ensure!(place.role == Role::Owner && place.entered && place.owner == workspace.owner, "it shows {place:?}");
	let theirs = bob.1.get_my_workspaces().await?.workspaces;
	ensure!(theirs.iter().all(|one| one.id != *id), "`getMyWorkspaces` shows a stranger's workspace");
	refused("a service account", kit.runtime.1.get_my_workspaces().await, E::PersonRequired)?;

	let about = FindWorkspaces { subject: alice.0.subject.clone(), organization_ids: vec![] };
	refused("asking about someone else", bob.1.find_workspaces(&about).await, E::Forbidden)?;
	refused("a service account that is not listed", kit.runtime.1.find_workspaces(&about).await, E::Forbidden)?;

	// No organization has a say in the workspace of a person.
	refused("taking it over", bob.1.recover_workspace(id).await, E::NotFound)?;
	let open = Some(OrganizationAccess::Members);
	let wanted = CreateWorkspace { organization_access: open, ..kit.new_workspace() };
	refused("opening it to an organization", alice.1.create_workspace(&wanted, &key()).await, E::InvalidRequest)?;
	let wanted = UpdateWorkspace { organization_access: open, ..Default::default() };
	let changed = alice.1.update_workspace(id, workspace.revision, &wanted, &key()).await;
	refused("opening it later", changed, E::InvalidRequest)
}

async fn workspaces_and_members(kit: Arc<Kit>) -> Outcome {
	let (alice, bob) = (&kit.person, &kit.other_person);
	let wanted = kit.new_workspace();
	let workspace = alice.1.create_workspace(&wanted, &key()).await?;
	let id = &workspace.id;
	ensure!(workspace.spend_unit == "credit", "a workspace without a named unit counts in {}", workspace.spend_unit);
	refused("the same key prefix", alice.1.create_workspace(&wanted, &key()).await, E::AlreadyExists)?;
	ensure!(alice.1.get_workspace(id).await? == workspace, "`getWorkspace` differs from the creation");
	let me = alice.1.get_me().await?;
	ensure!(me.subject == alice.0.subject && me.person_present, "`getMe` does not show the signed-in person");
	ensure!(!me.partial, "`getMe` leaves something out");
	let ready = alice.1.get_readiness().await?;
	ensure!(me.version.is_some(), "`getMe` does not say which version this is");
	ensure!(me.version == ready.version, "`getMe` says {:?}, and `/readyz` {:?}", me.version, ready.version);
	let mine = me.memberships.iter().find(|m| m.workspace_id == *id).context("`getMe` misses the new workspace")?;
	ensure!(mine.role == Role::Owner && mine.workspace_name == workspace.name, "`getMe` shows {mine:?}");

	refused("a stranger", bob.1.get_workspace(id).await, E::NotFound)?;
	let member = PutMember::new("Second", Role::Viewer);
	let added = alice.1.put_member(id, &bob.0.subject, &member).await?;
	bob.1.get_workspace(id).await?;
	refused("a viewer", bob.1.create_work_item(id, &task(None), &key()).await, E::Forbidden)?;
	refused("a viewer removing an owner", bob.1.remove_member(id, &alice.0.subject).await, E::Forbidden)?;
	for _ in 0..2 {
		bob.1.remove_member(id, &bob.0.subject).await?;
		refused("whoever left", bob.1.get_workspace(id).await, E::NotFound)?;
	}
	let back = alice.1.put_member(id, &bob.0.subject, &member).await?;
	ensure!(back.id == added.id && back.active, "who comes back is {back:?}, and was {added:?}");
	let added = back;

	let one = PageQuery { limit: Some(1), cursor: None };
	let page = alice.1.list_members(id, &one).await?;
	let next = PageQuery { cursor: Some(page.next_cursor.context("the first page has no `next_cursor`")?), ..one };
	let rest = alice.1.list_members(id, &next).await?;
	ensure!(rest.next_cursor.is_none(), "the last page has a `next_cursor`");
	let both = [page.items, rest.items].concat();
	ensure!(both.len() == 2 && both.contains(&added), "two pages of one do not hold both members");
	let counts = both.iter().all(|one| one.active && one.effective_role == Some(one.role));
	ensure!(counts, "in the workspace of a person, the role that counts is the one that was given: {both:?}");

	let owner = PutMember::new("Second", Role::Owner);
	alice.1.put_member(id, &bob.0.subject, &owner).await?;
	alice.1.remove_member(id, &alice.0.subject).await?;
	let now = bob.1.get_workspace(id).await?;
	ensure!(now.escalation_contact == added.id, "the escalation contact left and nobody took over");
	ensure!(now.owner == Owner::Person(bob.0.subject.clone()), "its owner left, and now it belongs to {:?}", now.owner);
	alice_returns(kit.clone(), id).await?;

	refused("the last owner leaving", alice.1.remove_member(id, &alice.0.subject).await, E::InvalidState)?;
	alice.1.remove_member(id, &bob.0.subject).await?;
	refused("a removed member", bob.1.get_workspace(id).await, E::NotFound)?;
	let left = bob.1.get_me().await?.memberships.iter().all(|m| m.workspace_id != *id);
	ensure!(left, "`getMe` shows a workspace that the caller was removed from");
	Ok(())
}

/// Undoes the first half of the check above, so that the first person is the last owner again.
async fn alice_returns(kit: Arc<Kit>, id: &WorkspaceId) -> Outcome {
	let (alice, bob) = (&kit.person, &kit.other_person);
	let member = |role| PutMember::new("Someone", role);
	bob.1.put_member(id, &alice.0.subject, &member(Role::Owner)).await?;
	alice.1.put_member(id, &bob.0.subject, &member(Role::Viewer)).await?;
	Ok(())
}

async fn who_leaves_and_returns_is_the_same(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, runtime) = (&office.desk, &office.workspace.id, &office.desk.runtime.id);
	let (alice, bob) = (&kit.person, &kit.other_person);
	let owner = |name: &str| PutMember::new(name, Role::Owner);
	alice.1.put_member(id, &bob.0.subject, &owner("Second")).await?;
	let all = alice.1.list_members(id, &first_page()).await?.items;
	let was = all.into_iter().find(|one| one.subject == alice.0.subject).context("the owner is not listed")?;
	refused(
		"a runtime that takes its owner out",
		{ desk.client.remove_member(id, &alice.0.subject).await },
		E::PersonRequired,
	)?;
	let own = alice.1.as_agent(&office.agent.id).remove_member(id, &alice.0.subject).await;
	ensure!(own.is_err(), "a person left in the name of an agent");
	desk.caught_up(&bob.1).await?;
	let before = desk.events()?.len();

	alice.1.remove_member(id, &alice.0.subject).await?;
	// The runtime is `private`, so it goes with its owner, and this is the last that it hears.
	let gone =
		|body: &EventBody| matches!(body, EventBody::ConnectionUpdated(change) if !change.connected).then_some(());
	desk.event("the end of the connection", runtime.as_str(), 15, gone).await?;
	let heard = desk.events()?.split_off(before);
	let about = heard.iter().filter(|event| event.subject == office.agent.id.as_str()).map(|event| &event.body);
	let states: Vec<_> = about
		.map(|body| match body {
			EventBody::AgentUpdated(change) => Some((change.state, &*change.external_id)),
			_ => None,
		})
		.collect();
	ensure!(states == [Some((AgentState::Archived, "worker"))], "of the agent, the runtime heard {heard:?}");
	ensure!(heard.len() == 2, "the runtime heard {heard:?}");

	let back = bob.1.put_member(id, &alice.0.subject, &owner(&was.display_name)).await?;
	ensure!(back.id == was.id && back.active, "who comes back is {back:?}, and was {was:?}");
	alice.1.put_connection(id, runtime, &PutConnection::new(vec![Scope::AgentsManage])).await?;
	let agent = alice.1.get_agent(id, &office.agent.id, &Default::default()).await?;
	ensure!(agent.state == AgentState::Archived, "the agent came back by itself as {:?}", agent.state);
	let again = desk.hire("worker", &alice.0).await?;
	ensure!(again.id == agent.id && again.state == AgentState::Active, "it came back as {again:?}");
	Ok(())
}

async fn a_chosen_name_stays(kit: Arc<Kit>) -> Outcome {
	let (alice, bob) = (&kit.person, &kit.other_person);
	let id = &alice.1.create_workspace(&kit.new_workspace(), &key()).await?.id;
	// The development sign-in takes the name after the token. Elsewhere only NyxID knows it.
	let said = bob.0.token().starts_with("dev-person-").then_some("Robert");
	let named = said.map(|name| bob.1.with(Credential::Bearer(format!("{}~{name}", bob.0.token()))));
	let named = named.as_ref().unwrap_or(&bob.1);
	let after_work = async |display_name: &str| -> anyhow::Result<[Member; 2]> {
		let member = PutMember::new(display_name, Role::Member);
		let put = alice.1.put_member(id, &bob.0.subject, &member).await?;
		named.create_work_item(id, &task(None), &key()).await?;
		let all = alice.1.list_members(id, &first_page()).await?.items;
		Ok([put, all.into_iter().find(|one| one.subject == bob.0.subject).context("the member is gone")?])
	};
	let [put, now] = after_work("Chosen").await?;
	ensure!(now == put, "an admin chose {put:?}, and now there is {now:?}");
	let [_, now] = after_work(&bob.0.subject).await?;
	ensure!(said.is_none_or(|name| now.display_name == name), "NyxID says {said:?}, and there is {now:?}");
	let [put, again] = after_work(&now.display_name).await?;
	ensure!(again == put, "nothing changed the name, and there was {put:?} and is {again:?}");
	Ok(())
}

async fn idempotency_keys(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person, same) = (&office.workspace.id, office.person(), key());
	let first = person.create_work_item(id, &office.task(), &same).await?;
	let second = person.create_work_item(id, &office.task(), &same).await?;
	ensure!(first == second, "a repeat gave another answer");
	let mut other = office.task();
	other.title = "Something else".into();
	refused("the same key for something else", person.create_work_item(id, &other, &same).await, E::IdempotencyConflict)
}

async fn requests_are_checked(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let url = format!("{}/v1/workspaces/{}/work-items", kit.url.trim_end_matches('/'), office.workspace.id);
	let send = async |body: serde_json::Value, with_key: bool| {
		let mut request = reqwest::Client::new().post(&url).bearer_auth(kit.person.0.token());
		if with_key {
			request = request.header("idempotency-key", key());
		}
		let response = request.header("content-type", "application/json").body(body.to_string()).send().await?;
		let status = response.status().as_u16();
		let kind = response.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
		let problem: serde_json::Value = serde_json::from_slice(&response.bytes().await?)?;
		ensure!(kind.starts_with("application/problem+json"), "a refusal came as `{kind}`");
		anyhow::Ok((status, problem["code"].as_str().unwrap_or("").to_owned()))
	};
	let good = json!({ "title": "t", "goal": "g" });
	let cases = [
		("an unknown field", json!({ "title": "t", "goal": "g", "colour": "red" }), true, (400, "invalid_request")),
		(
			"a field of another kind of review",
			json!({ "title": "t", "goal": "g", "review": { "type": "none", "reviewer": {} } }),
			true,
			(400, "invalid_request"),
		),
		(
			"an unknown empty field inside another",
			json!({ "title": "t", "goal": "g", "limits": { "extra": [] } }),
			true,
			(400, "invalid_request"),
		),
		("a missing field", json!({ "title": "t" }), true, (400, "invalid_request")),
		("a title of two lines", json!({ "title": "a\nb", "goal": "g" }), true, (400, "invalid_request")),
		("a title that nobody sees", json!({ "title": " \u{200b}", "goal": "g" }), true, (400, "invalid_request")),
		(
			"an address with a program in it",
			json!({ "title": "t", "goal": "g", "resources": [{ "kind": "url", "name": "n", "uri": "javascript:1" }] }),
			true,
			(400, "invalid_request"),
		),
		("no `Idempotency-Key`", good, false, (428, "precondition_required")),
	];
	for (what, body, with_key, expected) in cases {
		let (status, code) = send(body, with_key).await?;
		ensure!((status, code.as_str()) == expected, "{what}: got {status} {code}");
	}
	Ok(())
}

async fn contract_versions_and_availability(kit: Arc<Kit>) -> Outcome {
	let person = &kit.person.1;
	let id = &person.create_workspace(&kit.new_workspace(), &key()).await?.id;
	let item = person.create_work_item(id, &task(None), &key()).await?.id;
	let contract = ContractId::try_from("ctr_01kd2yq6v8w3x5z7a9b1c2d3e4".to_owned())?;
	let source = CreateContract::BuiltIn { built_in: "example".into() };
	let approval = ApproveContract { hash: "ab".repeat(32), roles: Default::default(), checks: Default::default() };
	let start: StartContract = serde_json::from_value(json!({ "needs": {} }))?;
	let catalog = person.list_built_in_contracts().await;
	if catalog.as_ref().is_err_and(|err| err.code() == Some(E::NotFound)) {
		refused("listBuiltInContracts", catalog, E::NotFound)?;
		refused("listContracts", person.list_contracts(id, &ContractQuery::default()).await, E::NotFound)?;
		refused("createContract", person.create_contract(id, &source, &key()).await, E::NotFound)?;
		refused("getContract", person.get_contract(id, &contract).await, E::NotFound)?;
		refused(
			"listContractVersions",
			person.list_contract_versions(id, &contract, &first_page()).await,
			E::NotFound,
		)?;
		refused(
			"publishContractVersion",
			person.publish_contract_version(id, &contract, &source, &key()).await,
			E::NotFound,
		)?;
		refused("getContractVersion", person.get_contract_version(id, &contract, 1).await, E::NotFound)?;
		refused("approveContract", person.approve_contract(id, &contract, 1, &approval).await, E::NotFound)?;
		refused("revokeContractApproval", person.revoke_contract_approval(id, &contract, 1).await, E::NotFound)?;
	} else {
		ensure!(
			catalog?.items.iter().all(|c| c.version.state == VersionState::Built && c.version.source.is_none()),
			"a built-in contract has no build or shows its source"
		);
		let outline = json!({
			"name":"Checks", "needs":[], "roles":[], "limits":{"steps":1,"at_once":1,"days":1},
			"steps":[], "states":[], "commands":[]
		})
		.to_string();
		let rust = "fn check() {}";
		let files = CreateContract::Source { outline: outline.clone(), source: rust.into() };
		let same = key();
		let created = person.create_contract(id, &files, &same).await?;
		ensure!(created.newest_version == 1 && created.approved_version.is_none(), "the first version needs approval");
		ensure!(person.create_contract(id, &files, &same).await? == created, "createContract did not replay");
		refused("a different contract", person.create_contract(id, &source, &same).await, E::IdempotencyConflict)?;
		let cid = &created.id;
		let next = person.publish_contract_version(id, cid, &files, &key()).await?;
		ensure!(
			next.number == 2 && next.state == VersionState::Submitted && next.source.is_none(),
			"publish returned the wrong version"
		);
		let read = person.get_contract_version(id, cid, 1).await?;
		ensure!(read.state == VersionState::Submitted && read.hash == next.hash, "the same files need the same hash");
		let returned = read.source.context("the files are missing")?;
		ensure!(returned.outline == outline && returned.rust == rust, "the files changed");
		let listed = person.list_contract_versions(id, cid, &first_page()).await?;
		ensure!(listed.items.iter().all(|v| v.source.is_none()), "only a single read may return source");
		let request = ApproveContract { hash: read.hash, ..approval };
		refused("approve submitted files", person.approve_contract(id, cid, 1, &request).await, E::InvalidState)?;
		ensure!(person.get_contract(id, cid).await?.approved_version.is_none(), "submitted files were approved");
	}
	refused("startContract", person.start_contract(id, &contract, &start, &key()).await, E::NotFound)?;
	refused("getContractRun", person.get_contract_run(id, &item).await, E::NotFound)?;
	refused("getContractGraph", person.get_contract_graph(id, &item).await, E::NotFound)?;
	refused("listContractHistory", person.list_contract_history(id, &item, &first_page()).await, E::NotFound)?;
	refused("verifyContractRun", person.verify_contract_run(id, &item).await, E::NotFound)?;
	refused(
		"moveContractRun",
		person.move_contract_run(id, &item, &MoveContractRun { to_version: 2 }, &key()).await,
		E::NotFound,
	)?;
	Ok(())
}

async fn connecting_and_signed_events(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id) = (&office.desk, &office.workspace.id);
	let runtime = &desk.runtime.id;
	let connected = |body: &EventBody| match body {
		EventBody::ConnectionUpdated(change) if change.connected => Some(change.scopes.clone()),
		_ => None,
	};
	let scopes = desk.event("the connection", runtime.as_str(), 15, connected).await?;
	ensure!(scopes == [Scope::AgentsManage, Scope::WorkPerform], "the event has the scopes {scopes:?}");

	let mine = desk.client.list_runtime_connections(runtime, &first_page()).await?;
	ensure!(mine.items.len() == 1 && mine.items[0].workspace_id == *id, "the runtime does not see its connection");
	let other = &kit.other_runtime.1;
	refused("another runtime", other.list_runtime_connections(runtime, &first_page()).await, E::NotFound)?;
	runtimes_are_seen_by_those_who_may(&office).await?;

	desk.client.resume_connection(id, runtime, &key()).await?;
	office.person().put_connection(id, runtime, &PutConnection::new(vec![Scope::WorkPerform])).await?;
	let again = desk.client.put_agent(id, runtime, "late", &agent_named("late", &kit.person.0)).await;
	refused("registering without `agents_manage`", again, E::Forbidden)
}

async fn runtimes_are_seen_by_those_who_may(office: &Office) -> Outcome {
	let (desk, id, person) = (&office.desk, &office.workspace.id, office.person());
	let runtime = &desk.runtime;
	for (who, client) in [("the owner", person), ("the principal", &desk.client)] {
		ensure!(client.get_runtime(&runtime.id).await? == *runtime, "{who} reads another runtime");
		ensure!(client.get_me().await?.runtimes.contains(&runtime.id), "`getMe` of {who} misses the runtime");
		ensure!(lists(client, &runtime.id).await?, "`listRuntimes` of {who} misses the runtime");
	}
	ensure!(!desk.client.get_me().await?.person_present, "`getMe` takes a service account for a person");
	for client in [person, &desk.client.as_agent(&office.agent.id)] {
		let connections = client.list_connections(id, &first_page()).await?.items;
		ensure!(connections.len() == 1 && connections[0].runtime_id == runtime.id, "got {connections:?}");
	}

	let (login, other) = &office.kit.other_person;
	refused("a stranger", other.get_runtime(&runtime.id).await, E::NotFound)?;
	refused("a stranger", other.list_connections(id, &first_page()).await, E::NotFound)?;
	ensure!(!lists(other, &runtime.id).await?, "a stranger's list has a `private` runtime");
	let viewer = PutMember::new("Second", Role::Viewer);
	person.put_member(id, &login.subject, &viewer).await?;
	let seen = other.get_runtime(&runtime.id).await?;
	let Delivery::Push { url, .. } = &seen.delivery else { bail!("the delivery is {:?}", seen.delivery) };
	let hidden = url.split("://").nth(1).is_some_and(|rest| !rest.trim_end_matches('/').contains('/'));
	ensure!(seen.id == runtime.id && hidden, "a member who is not the owner reads the address `{url}`");
	Ok(())
}

/// Whether any page of the caller's runtimes has this one.
async fn lists(client: &Client, runtime: &RuntimeId) -> anyhow::Result<bool> {
	let mut query = ExternalIdQuery::default();
	loop {
		let page = client.list_runtimes(&query).await?;
		if page.items.iter().any(|r| r.id == *runtime) {
			return Ok(true);
		}
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			return Ok(false);
		}
	}
}

async fn agents_keep_their_id(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, first) = (&office.desk, &office.workspace.id, &office.agent);
	let same = desk.hire("worker", &kit.person.0).await?;
	ensure!(same == *first, "sending the same agent again changed it");
	let mut wanted = agent_named("worker", &kit.person.0);
	wanted.description = "Now with another model".into();
	let changed = desk.client.put_agent(id, &desk.runtime.id, "worker", &wanted).await?;
	ensure!(changed.id == first.id && changed.revision > first.revision, "a change made another agent");
	wanted.state = Some(AgentState::Archived);
	desk.client.put_agent(id, &desk.runtime.id, "worker", &wanted).await?;
	wanted.description = "Changed while archived".into();
	let archived = desk.client.put_agent(id, &desk.runtime.id, "worker", &wanted).await?;
	wanted.description = "Changed once more".into();
	let again = desk.client.put_agent(id, &desk.runtime.id, "worker", &wanted).await?;
	ensure!(again.revision > archived.revision, "a change to an archived agent has no new revision");
	let mut leaky = wanted.clone();
	leaky.resources = vec![ResourceRef {
		kind: "url".into(),
		name: "memory".into(),
		uri: "https://user:word@example.org/x".into(),
		version: None,
	}];
	let leaky = desk.client.put_agent(id, &desk.runtime.id, "worker", &leaky).await;
	refused("a resource address with a password", leaky, E::InvalidRequest)?;
	let parted = desk.client.put_agent(id, &desk.runtime.id, "worker/two", &agent_named("two", &kit.person.0)).await;
	refused("an id that would divide an address", parted, E::InvalidRequest)?;
	wanted.state = Some(AgentState::Active);
	let back = desk.client.put_agent(id, &desk.runtime.id, "worker", &wanted).await?;
	ensure!(back.id == first.id, "an archived agent came back as another one");
	ensure!(office.person().get_agent(id, &first.id, &Default::default()).await? == back, "`getAgent` differs");
	let mut all = office.person().list_agents(id, &AgentQuery::default()).await?.items;
	// Only the list has it.
	all.iter_mut().for_each(|agent| agent.last_seen_at = None);
	ensure!(all == [back], "`listAgents` does not hold exactly this agent");
	Ok(())
}

/// Others see what an agent is and what a run used only if someone said so.
async fn a_model_is_a_label(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, worker, person) = (&office.desk, &office.workspace.id, office.worker(), office.person());
	ensure!(office.agent.model.is_none(), "an agent shows a model that nobody named");
	let mut wanted = agent_named("worker", &kit.person.0);
	wanted.model = Some("Model one".into());
	wanted.skills = vec![SkillRef { name: "release-notes".into(), uri: None, version: None }];
	desk.client.put_agent(id, &desk.runtime.id, "worker", &wanted).await?;
	let agent = person.get_agent(id, &office.agent.id, &Default::default()).await?;
	ensure!(agent.model == wanted.model, "the agent shows the model {:?}", agent.model);
	ensure!(agent.skills == wanted.skills, "a skill without an address became {:?}", agent.skills);
	for wrong in [String::new(), "x".repeat(101)] {
		let wrong = PutAgent { model: Some(wrong), ..wanted.clone() };
		let answer = desk.client.put_agent(id, &desk.runtime.id, "worker", &wrong).await;
		refused("a model of the wrong length", answer, E::InvalidRequest)?;
	}
	let mut leaky = wanted.clone();
	leaky.skills[0].uri = Some("https://user:word@example.org/x".into());
	let leaky = desk.client.put_agent(id, &desk.runtime.id, "worker", &leaky).await;
	refused("a skill address with a password", leaky, E::InvalidRequest)?;

	let item = office.assign(&office.task()).await?;
	let briefing = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(briefing.skills == wanted.skills, "the briefing has other skills");
	ensure!(briefing.run.model.is_none(), "the run shows a model that its holder has not named");
	let held = Held::from(&briefing);
	let beat = |model: Option<&str>| Heartbeat { model: model.map(Into::into), ..Default::default() };
	refused("a long model", worker.heartbeat_run(&held, &beat(Some(&"x".repeat(101)))).await, E::InvalidRequest)?;
	for (sent, shown) in [(None, None), (Some("Model two"), Some("Model two")), (None, Some("Model two"))] {
		let run = worker.heartbeat_run(&held, &beat(sent)).await?;
		ensure!(run.model.as_deref() == shown, "after {sent:?} the run shows the model {:?}", run.model);
	}
	let result = Submit { model: Some("Model three".into()), ..submit("Done") };
	worker.submit_run(&held, &result, &key()).await?;
	let run = person.get_run(id, &held.run_id).await?;
	ensure!(run.model == result.model, "the finished run shows the model {:?}", run.model);

	wanted.model = None;
	desk.client.put_agent(id, &desk.runtime.id, "worker", &wanted).await?;
	let agent = person.get_agent(id, &office.agent.id, &Default::default()).await?;
	ensure!(agent.model.is_none(), "the agent still shows a model that was taken back");
	Ok(())
}

/// For a product that no longer knows whose agent it was.
async fn a_runtime_archives_an_agent_by_its_id(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, runtime) = (&office.desk, &office.workspace.id, &office.desk.runtime.id);
	let (item, held) = office.start(&office.task()).await?;
	let stranger = kit.other_runtime.1.archive_agent(id, runtime, "worker").await;
	refused("another runtime", stranger, E::NotFound)?;
	desk.client.archive_agent(id, runtime, "nobody").await?;
	ensure!(
		office.person().get_agent(id, &office.agent.id, &Default::default()).await?.state == AgentState::Active,
		"the wrong agent ended"
	);

	desk.client.archive_agent(id, runtime, "worker").await?;
	let archived = |body: &EventBody| match body {
		EventBody::AgentUpdated(change) if change.state == AgentState::Archived => Some(()),
		_ => None,
	};
	desk.event("the archived agent", office.agent.id.as_str(), 15, archived).await?;
	let run = office.person().get_run(id, &held.run_id).await?;
	ensure!(run.state == RunState::Revoked, "the run of an archived agent is {:?}", run.state);
	let left = office.person().get_work_item(id, item.id.as_str()).await?;
	ensure!(left.assignee.is_none() && left.status == Status::Waiting, "its work is {:?}", left.status);

	let before = office.person().get_agent(id, &office.agent.id, &Default::default()).await?;
	desk.client.archive_agent(id, runtime, "worker").await?;
	ensure!(
		office.person().get_agent(id, &office.agent.id, &Default::default()).await? == before,
		"archiving it again changed it"
	);
	let back = desk.hire("worker", &kit.person.0).await?;
	ensure!(back.id == office.agent.id && back.state == AgentState::Active, "it came back as {back:?}");

	let person = office.person();
	person.archive_agent_as_person(id, runtime, "worker").await?;
	let still = desk.hire("worker", &kit.person.0).await?;
	ensure!(
		still.id == back.id && still.state == AgentState::Archived && still.removed.is_some(),
		"registration brought back a removed agent"
	);
	let restore = key();
	let active = person.restore_agent(id, &back.id, still.revision, &restore).await?;
	ensure!(active.state == AgentState::Active && active.removed.is_none(), "the agent did not return");
	let again = person.restore_agent(id, &back.id, still.revision, &restore).await?;
	ensure!(active == again, "the repeated restoration gave another answer");
	Ok(())
}

async fn an_agent_moves_to_another_runtime(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (old, id, agent) = (&office.desk, &office.workspace.id, &office.agent);
	let new = kit.desk(&office.workspace, &kit.other_runtime, 0).await?;
	let (item, held) = office.start(&office.task()).await?;

	let there = MoveAgent { runtime_id: new.runtime.id.clone(), external_id: "worker-here".into() };
	let itself = old.client.move_agent(id, &agent.id, &there, &key()).await;
	refused("a runtime that moves an agent", itself, E::PersonRequired)?;
	let parted = MoveAgent { external_id: "..".into(), ..there.clone() };
	let parted = office.person().move_agent(id, &agent.id, &parted, &key()).await;
	refused("an id that stands for a folder", parted, E::InvalidRequest)?;
	let moved = office.person().move_agent(id, &agent.id, &there, &key()).await?;
	ensure!(moved.id == agent.id, "the move made another agent");
	ensure!((&moved.runtime_id, &moved.external_id) == (&there.runtime_id, &there.external_id), "it shows {moved:?}");

	// The new runtime may also get the first offer, from before the move. That one counts no more, and the
	// next one comes after a pause.
	new.offer(&item, 2, 45).await?;
	let late = office.worker().heartbeat_run(&held, &Heartbeat::default()).await;
	refused("a heartbeat from the old runtime", late, E::NotFound)?;
	let worker = new.client.as_agent(&agent.id);
	let next = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(next.run.fence > held.fence, "the new run has no higher fence");
	ensure!(next.run.holder == Party::Agent(agent.id.clone()), "the work went to {:?}", next.run.holder);

	let off = UpdateAgent { enabled: false };
	let paused = office.person().update_agent(id, &agent.id, moved.revision, &off, &key()).await?;
	ensure!(!paused.enabled && paused.revision > moved.revision, "`updateAgent` changed nothing");
	let stale = office.person().update_agent(id, &agent.id, moved.revision, &off, &key()).await;
	refused("an old revision", stale, E::RevisionMismatch)
}

async fn an_owner_changes_a_runtime(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (owner, desk) = (office.person(), &office.desk);
	let (id, revision) = (&desk.runtime.id, desk.runtime.revision);
	let named = UpdateRuntime { name: Some("Another name".into()), ..Default::default() };
	let itself = desk.client.update_runtime(id, revision, &named, &key()).await;
	refused("a runtime that changes itself", itself, E::PersonRequired)?;
	let changed = owner.update_runtime(id, revision, &named, &key()).await?;
	ensure!(changed.runtime.name == "Another name" && changed.runtime.revision > revision, "it shows {changed:?}");
	ensure!(changed.signing_secret.is_none(), "a new name gave a new secret");
	let away = UpdateRuntime { state: Some(Lifecycle::Archived), ..Default::default() };
	let away = owner.update_runtime(id, changed.runtime.revision, &away, &key()).await;
	refused("archiving a connected runtime", away, E::InvalidState)?;

	// A push that was signed before the change may arrive after it. The old secret ends at once, so
	// every later one is signed with the new one alone.
	desk.caught_up(owner).await?;
	let rotated = owner.rotate_runtime_secret(id, &RotateSecret { overlap_seconds: Some(0) }, &key()).await?;
	desk.only_trust(&rotated.secret)?;
	let item = office.assign(&office.task()).await?;
	desk.offer(&item, 1, 15).await
}

/// A product that does not know whether its request arrived looks for its own id, and sends it again if it is not there.
async fn a_product_finds_what_it_made(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (alice, bob, id) = (office.person(), &kit.other_person.1, &office.workspace.id);
	let own = format!("conformance:{}", key());
	let external_id = Some(own.clone());
	let look = ExternalIdQuery { external_id: external_id.clone(), ..Default::default() };

	let wanted = CreateWorkspace { external_id: external_id.clone(), ..kit.new_workspace() };
	let workspace = alice.create_workspace(&wanted, &key()).await?;
	ensure!(workspace.external_id == external_id, "the workspace has the id {:?}", workspace.external_id);
	let second = CreateWorkspace { external_id: external_id.clone(), ..kit.new_workspace() };
	refused("a second workspace with the id", alice.create_workspace(&second, &key()).await, E::AlreadyExists)?;
	let mine = alice.get_my_workspaces().await?.workspaces;
	let found: Vec<_> = mine.iter().filter(|place| place.external_id == external_id).map(|place| &place.id).collect();
	ensure!(found == [&workspace.id], "`getMyWorkspaces` shows the id at {found:?}");

	let wanted = CreateRuntime {
		name: "Conformance check".into(),
		principal: Some(kit.runtime.0.subject.clone()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: external_id.clone(),
	};
	ensure!(alice.list_runtimes(&look).await?.items.is_empty(), "a runtime has the id before it is made");
	let runtime = alice.create_runtime(&wanted, &key()).await?.runtime;
	refused("a second runtime with the id", alice.create_runtime(&wanted, &key()).await, E::AlreadyExists)?;
	ensure!(alice.list_runtimes(&look).await?.items == [runtime.clone()], "`listRuntimes` does not find it");
	ensure!(bob.list_runtimes(&look).await?.items.is_empty(), "someone else finds it by its id");
	let named = |id: &str| UpdateRuntime { external_id: Some(id.to_owned()), ..Default::default() };
	let renamed = alice.update_runtime(&runtime.id, runtime.revision, &named("other"), &key()).await;
	refused("another id for it", renamed, E::InvalidState)?;
	let without = &office.desk.runtime;
	let taken = alice.update_runtime(&without.id, without.revision, &named(&own), &key()).await;
	refused("an id that another runtime has", taken, E::AlreadyExists)?;
	let own = format!("conformance:{}", key());
	let named = alice.update_runtime(&without.id, without.revision, &named(&own), &key()).await?.runtime;
	ensure!(named.external_id == Some(own), "a runtime without an id does not get one: {named:?}");

	let wanted = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(office.agent.id.clone()),
		members: vec![],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id,
		extensions: Default::default(),
	};
	let department = alice.create_department(id, &wanted, &key()).await?;
	let second = CreateDepartment { name: "Another".into(), ..wanted };
	refused("a second department with the id", alice.create_department(id, &second, &key()).await, E::AlreadyExists)?;
	let other = CreateDepartment { external_id: None, ..second };
	alice.create_department(id, &other, &key()).await?;
	ensure!(alice.list_departments(id, &look).await?.items == [department], "`listDepartments` does not find it");
	Ok(())
}

async fn time_taken_by_the_finishing_agent(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let (item, held) = office.start(&office.task()).await?;
	ensure!(item.first_agent_started_at.is_none(), "the clock started before the first claim");
	let start = person.get_run(id, &held.run_id).await?.started_at;
	let second = office.desk.hire("second", &kit.person.0).await?;
	let give = HandOff { to: Assignee::Agent(second.id.clone()), note: "Finish".into(), usage: None };
	office.worker().hand_off_run(&held, &give, &key()).await?;
	office.desk.offer(&item, 2, 15).await?;
	let worker = office.desk.client.as_agent(&second.id);
	let next = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	let done = worker.submit_run(&Held::from(&next), &submit("Done"), &key()).await?;
	ensure!(done.first_agent_started_at == Some(start), "the first agent start differs from the run");
	let end = done.closed_at.context("completed work has no closing time")?;
	let ms = (end.0.as_millisecond() - start.0.as_millisecond()) as f64;
	let query = WorkStatsQuery {
		by: WorkStatsBy::Agent,
		from: None,
		to: None,
		all: Some(true),
		id: None,
		cursor: None,
		limit: None,
	};
	refused("a work report without workspace_read", worker.get_work_stats(id, &query).await, E::Forbidden)?;
	let report = person.get_work_stats(id, &query).await?;
	ensure!(report.items.len() == 1 && report.next_cursor.is_none(), "one task gave {report:?}");
	let row = &report.items[0];
	ensure!(row.id == second.id.as_str() && row.name == second.name, "the work went to {row:?}");
	ensure!(
		(row.completed, row.timed, row.mean_ms, row.median_ms) == (1, 1, Some(ms), Some(ms)),
		"one task of {ms} ms gave {row:?}"
	);
	ensure!(person.get_work_stats(id, &query).await? == report, "a repeat changed the figures");
	Ok(())
}

async fn work_from_offer_to_result(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, worker) = (&office.desk, &office.workspace.id, office.worker());
	let item = office.assign(&office.task()).await?;
	let candidates = desk
		.event("the offer", item.id.as_str(), 15, |body| match body {
			EventBody::WorkItemOffered(offer) => Some(offer.candidates.clone()),
			_ => None,
		})
		.await?;
	ensure!(candidates == [Party::Agent(office.agent.id.clone())], "the offer names {candidates:?}");
	let query = WorkItemQuery { claimable: Some(true), ..Default::default() };
	let offers = worker.list_work_items(id, &query).await?.items;
	ensure!(offers.len() == 1 && offers[0].id == item.id, "`claimable` does not find the offer");
	let offers = desk.client.as_runtime(&desk.runtime.id).list_work_items(id, &query).await?.items;
	ensure!(offers.len() == 1 && offers[0].id == item.id, "`claimable` does not find the offer for the runtime");
	ensure!(offers[0].claimable_by == [office.agent.id.clone()], "it does not name the agent that can claim");
	let until = offers[0].unclaimed_until;
	ensure!(until > Some(item.created_at), "`unclaimed_until` of the offer is {until:?}");

	let briefing = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(briefing.work_item.goal == item.goal, "the briefing has another goal");
	ensure!(briefing.work_item.unclaimed_until.is_none(), "`unclaimed_until` stays after the claim");
	ensure!(briefing.run.lease_expires_at.is_some(), "an agent's run has no lease");
	let held = Held::from(&briefing);
	let usage = Usage { input_tokens: 10, output_tokens: 5, spend_micros: 7 };
	let beat =
		Heartbeat { progress: Some("Half way".into()), percent: Some(50), usage: Some(usage), ..Default::default() };
	for _ in 0..2 {
		ensure!(worker.heartbeat_run(&held, &beat).await?.state == RunState::Active, "the heartbeat ended the run");
	}
	let artifact = NewArtifact {
		name: "Report".into(),
		uri: "https://example.com/report".into(),
		media_type: None,
		size_bytes: None,
		sha256: None,
		extensions: Default::default(),
	};
	let result = Submit { artifacts: vec![artifact], ..submit("It holds") };
	let done = worker.submit_run(&held, &result, &key()).await?;
	ensure!(done.status == Status::Completed, "the work item is {:?}", done.status);
	let used = Used { runs_of_unknown_cost: Some(0), ..usage.into() };
	ensure!(done.usage == used, "a usage report that was repeated once gives {:?}", done.usage);
	let event = desk.event("the completion", item.id.as_str(), 15, moved(Status::Completed)).await?;
	ensure!(event.work_item.closed, "the event of the end does not say that the work is over");
	ensure!(event.cause == Cause::Submit, "the cause is {:?}", event.cause);

	let person = office.person();
	for key in [item.key.clone(), item.key.to_lowercase()] {
		let read = person.get_work_item(id, &key).await?;
		ensure!(
			WorkItem { comment_count: None, reviews: None, ..read } == done,
			"reading by {key} gives something else"
		);
		let query = WorkItemQuery { q: Some(key.clone()), ..Default::default() };
		let found: Vec<_> = person.list_work_items(id, &query).await?.items.into_iter().map(|item| item.id).collect();
		ensure!(found == [item.id.clone()], "`q` with {key} finds {found:?}");
	}
	ensure!(person.list_artifacts(id, &item.id, &first_page()).await?.items.len() == 1, "the artifact is missing");
	let run = person.get_run(id, &held.run_id).await?;
	ensure!(run.state == RunState::Submitted && run.result == done.result, "the run does not hold the result");
	let order: Vec<_> = desk.events()?.iter().map(|e| e.sequence).collect();
	ensure!(order.is_sorted(), "events arrived out of order");
	Ok(())
}

async fn w3_a_failed_push_comes_again(kit: Arc<Kit>) -> Outcome {
	let workspace = kit.person.1.create_workspace(&kit.new_workspace(), &key()).await?;
	let desk = kit.desk(&workspace, &kit.runtime, 2).await?;
	let agent = desk.hire("worker", &kit.person.0).await?;
	let wanted = task(Some(Assignee::Agent(agent.id)));
	let item = kit.person.1.create_work_item(&workspace.id, &wanted, &key()).await?;
	desk.offer(&item, 1, 30).await?;
	let attempts = desk.attempts();
	ensure!(attempts.len() >= 3 && !attempts[1].2, "the receiver was not called again");
	for repeat in &attempts[1..3] {
		ensure!(repeat.0 == attempts[0].0, "a repeat has another `webhook-id`");
		ensure!(repeat.1 == attempts[0].1, "a repeat has another body");
	}
	let order: Vec<_> = desk.events()?.iter().map(|e| e.sequence).collect();
	ensure!(order.is_sorted(), "events arrived out of order");
	Ok(())
}

async fn w4_one_claim_wins(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let item = office.assign(&office.task()).await?;
	office.desk.offer(&item, 1, 15).await?;
	let mut race = tokio::task::JoinSet::new();
	for _ in 0..20 {
		let (worker, workspace, item) = (office.worker(), office.workspace.id.clone(), item.id.clone());
		race.spawn(async move { worker.claim_work_item(&workspace, &item, &claim(), &key()).await });
	}
	let mut won = 0;
	while let Some(outcome) = race.join_next().await {
		match outcome? {
			Ok(_) => won += 1,
			lost => refused("a lost claim", lost, E::NotClaimable)?,
		}
	}
	ensure!(won == 1, "{won} of 20 claims succeeded");
	Ok(())
}

async fn w23_a_program_says_for_whom_it_calls(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, desk) = (&office.workspace.id, &office.desk);
	let item = office.assign(&office.task()).await?;
	desk.offer(&item, 1, 15).await?;
	let nobody = desk.client.claim_work_item(id, &item.id, &claim(), &key()).await;
	refused("a claim without `Acting-As`", nobody, E::NotFound)?;
	let itself = desk.client.as_runtime(&desk.runtime.id);
	ensure!(itself.get_workspace(id).await?.id == *id, "a runtime that names itself reads another workspace");
	let made = itself.claim_work_item(id, &item.id, &claim(), &key()).await;
	refused("a claim of a runtime for itself", made, E::Forbidden)?;
	office.worker().claim_work_item(id, &item.id, &claim(), &key()).await?;
	Ok(())
}

async fn w10_a_repeated_claim(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker, same) = (&office.workspace.id, office.worker(), key());
	let item = office.assign(&office.task()).await?;
	office.desk.offer(&item, 1, 15).await?;
	let first = worker.claim_work_item(id, &item.id, &claim(), &same).await?;
	let second = worker.claim_work_item(id, &item.id, &claim(), &same).await?;
	ensure!(first == second, "the repeat gave another briefing");
	worker.release_run(&Held::from(&first), &release(None), &key()).await?;
	refused("a repeat after the end", worker.claim_work_item(id, &item.id, &claim(), &same).await, E::StaleFence)
}

async fn w6_w8_only_the_current_fence(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let (item, old) = office.start(&office.task()).await?;
	let wrong = Held { fence: Fence(old.fence.0 + 1), ..old.clone() };
	refused("a wrong fence", worker.heartbeat_run(&wrong, &Heartbeat::default()).await, E::StaleFence)?;
	worker.release_run(&old, &release(Some("page 7")), &key()).await?;
	office.desk.offer(&item, 2, 45).await?;
	let briefing = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(briefing.run.fence > old.fence, "the fence did not rise");
	ensure!(briefing.continuation.as_deref() == Some("page 7"), "the continuation is {:?}", briefing.continuation);
	refuse_old_run(&office, &worker, &item, &old).await?;
	worker.submit_run(&Held::from(&briefing), &submit("Done by the second run"), &key()).await?;
	Ok(())
}

/// An ended run can change nothing, even while the same agent holds the work item again.
async fn refuse_old_run(office: &Office, worker: &Client, item: &WorkItem, old: &Held) -> Outcome {
	refused("an old heartbeat", worker.heartbeat_run(old, &Heartbeat::default()).await, E::StaleFence)?;
	refused("an old result", worker.submit_run(old, &submit("Too late"), &key()).await, E::StaleFence)?;
	refused("an old release", worker.release_run(old, &release(None), &key()).await, E::StaleFence)?;
	let child = CreateWorkItem { parent_id: Some(item.id.clone()), ..office.task() };
	let child = worker.during(old).create_work_item(&office.workspace.id, &child, &key()).await;
	refused("a child of an old run", child, E::StaleFence)
}

/// The executor process. It holds one work item until someone kills it.
pub async fn work_until_killed(
	client: Client,
	workspace: &WorkspaceId,
	item: &WorkItemId,
	key: &str,
) -> anyhow::Result<std::process::ExitCode> {
	let briefing = client.claim_work_item(workspace, item, &claim(), key).await?;
	let held = Held::from(&briefing);
	let beat = Heartbeat { continuation: Some("step 3 of 5".into()), ..Default::default() };
	client.heartbeat_run(&held, &beat).await?;
	println!("{}", serde_json::to_string(&briefing.run)?);
	loop {
		tokio::time::sleep(Duration::from_secs(5)).await;
		client.heartbeat_run(&held, &Heartbeat::default()).await?;
	}
}

/// The product stops an agent's process without warning and starts another one. The agent stays the
/// same: same id, same work, same past. Another agent sees none of it.
async fn w15_a_killed_executor_is_replaced(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, agent) = (&office.desk, &office.workspace.id, &office.agent.id);
	let item = office.assign(&office.task()).await?;
	desk.offer(&item, 1, 15).await?;

	let first_key = key();
	let mut executor = tokio::process::Command::new(std::env::current_exe()?)
		.args(["executor", id.as_str(), agent.as_str(), item.id.as_str(), &first_key])
		.env("GUILD_URL", &kit.url)
		.env("GUILD_CHECK_RUNTIME", kit.runtime.0.to_string())
		.stdout(Stdio::piped())
		.kill_on_drop(true)
		.spawn()?;
	let mut lines = BufReader::new(executor.stdout.take().context("the executor has no output")?).lines();
	let line = tokio::time::timeout(Duration::from_secs(20), lines.next_line()).await??;
	let run: Run = serde_json::from_str(&line.context("the executor stopped before its claim")?)?;
	executor.kill().await?;
	let old = Held { workspace_id: id.clone(), run_id: run.id, fence: run.fence };

	// The new executor knows only the product's own lasting id for the agent.
	let fresh = client(&kit.url, Some(&kit.runtime.0))?;
	let mut described = agent_named("worker", &kit.person.0);
	described.description = "New machine, new model".into();
	let same = fresh.put_agent(id, &desk.runtime.id, "worker", &described).await?;
	ensure!(same.id == *agent, "the new executor got another agent id");
	let fresh = fresh.as_agent(&same.id);

	desk.offer(&item, 2, NEXT_ATTEMPT).await?;
	let briefing = fresh.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(briefing.run.holder == Party::Agent(agent.clone()), "the holder is {:?}", briefing.run.holder);
	ensure!(briefing.continuation.as_deref() == Some("step 3 of 5"), "the saved continuation is gone");
	let earlier: Vec<_> = briefing.earlier_runs.iter().map(|r| (&r.id, r.state)).collect();
	ensure!(earlier == [(&old.run_id, RunState::Expired)], "the earlier runs are {earlier:?}");
	refuse_old_run(&office, &fresh, &item, &old).await?;
	refused("the old claim", fresh.claim_work_item(id, &item.id, &claim(), &first_key).await, E::StaleFence)?;
	fresh.submit_run(&Held::from(&briefing), &submit("Finished by the new executor"), &key()).await?;

	let past = WorkItemQuery { involves_id: Some(agent.to_string()), ..Default::default() };
	let found = fresh.list_work_items(id, &past).await?.items;
	ensure!(found.len() == 1 && found[0].id == item.id, "the agent cannot find its closed work");
	let runs = fresh.list_runs(id, &item.id, &first_page()).await?.items;
	ensure!(runs.len() == 2, "the agent sees {} of its 2 runs", runs.len());
	ensure!(runs.iter().all(|r| r.holder == Party::Agent(agent.clone())), "the runs name different agents");

	let colleague = desk.hire("colleague", &kit.person.0).await?;
	let colleague = desk.client.as_agent(&colleague.id);
	refused("another agent reading", colleague.get_work_item(id, item.id.as_str()).await, E::NotFound)?;
	refused("another agent's runs", colleague.list_runs(id, &item.id, &first_page()).await, E::NotFound)?;
	ensure!(colleague.list_work_items(id, &past).await?.items.is_empty(), "another agent can list this past");
	let elsewhere = kit.desk(&office.workspace, &kit.other_runtime, 0).await?;
	let stolen = elsewhere.client.as_agent(agent).get_work_item(id, item.id.as_str()).await;
	refused("another runtime using the agent's id", stolen, E::NotFound)
}

async fn children(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, worker) = (&office.desk, &office.workspace.id, office.worker());
	let helper = desk.hire("helper", &kit.person.0).await?;
	let (parent, held) = office.start(&office.task()).await?;
	let mut wanted = task(Some(Assignee::Agent(helper.id.clone())));
	wanted.parent_id = Some(parent.id.clone());
	let bare = worker.create_work_item(id, &wanted, &key()).await;
	refused("a child without `Acting-Run`", bare, E::PreconditionRequired)?;
	let holding = worker.during(&held);
	refused("a root with `Acting-Run`", holding.create_work_item(id, &office.task(), &key()).await, E::InvalidRequest)?;

	let child = holding.create_work_item(id, &wanted, &key()).await?;
	ensure!(child.root_id == parent.id && child.depth == 1, "the child is not below its parent");
	desk.offer(&child, 1, 15).await?;
	refused("a result before the child", worker.submit_run(&held, &submit("Early"), &key()).await, E::OpenChildren)?;
	let to = Assign { assignee: Some(Assignee::Agent(office.agent.id.clone())), note: String::new() };
	let first = key();
	let moved_child = holding.assign_work_item_at(id, &child.id, child.revision, &to, &first).await?;
	let replay = holding.assign_work_item_at(id, &child.id, child.revision, &to, &first).await?;
	ensure!(replay == moved_child, "the repeated assignment gave another answer");
	let late = Assign { assignee: child.assignee.clone(), note: String::new() };
	let answer = holding.assign_work_item_at(id, &child.id, child.revision, &late, &key()).await;
	refused("assigning an earlier revision", answer, E::RevisionMismatch)?;
	ensure!(moved_child.assignee == to.assignee, "the child did not move");
	let close = Close { outcome: CloseAs::Canceled, reason: "Not needed".into() };
	let closed = holding.close_work_item(id, &child.id, &close, &key()).await?;
	ensure!(closed.status == Status::Canceled, "the child is {:?}", closed.status);
	let done = worker.submit_run(&held, &submit("Done"), &key()).await?;
	ensure!(done.status == Status::Completed, "the parent is {:?}", done.status);
	Ok(())
}

/// A parent that ends in any way takes its open children along.
async fn a_closed_parent_closes_its_children(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let helper = office.desk.hire("helper", &kit.person.0).await?;
	let (parent, held) = office.start(&office.task()).await?;
	let mut wanted = task(Some(Assignee::Agent(helper.id.clone())));
	wanted.parent_id = Some(parent.id.clone());
	let child = worker.during(&held).create_work_item(id, &wanted, &key()).await?;
	let helper = office.desk.client.as_agent(&helper.id);
	let run = Held::from(&helper.claim_work_item(id, &child.id, &claim(), &key()).await?);
	let failure = Failure { code: "impossible".into(), message: "It cannot be done".into() };
	worker.fail_run(&held, &Fail { failure, retryable: false, usage: None }, &key()).await?;
	let child = office.person().get_work_item(id, child.id.as_str()).await?;
	ensure!(child.status == Status::Canceled, "the parent failed and its child is {:?}", child.status);
	refused("going on below it", helper.heartbeat_run(&run, &Heartbeat::default()).await, E::StaleFence)
}

async fn a_spent_root_holds_what_is_below_it(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let helper = office.desk.hire("helper", &kit.person.0).await?;
	let mut root = office.task();
	root.limits.max_spend_micros_per_root = Some(100);
	let (root, held) = office.start(&root).await?;
	let mut wanted = task(Some(Assignee::Agent(helper.id.clone())));
	wanted.parent_id = Some(root.id.clone());
	let child = worker.during(&held).create_work_item(id, &wanted, &key()).await?;
	let usage = Usage { spend_micros: 100, ..Default::default() };
	let run = worker.heartbeat_run(&held, &Heartbeat { usage: Some(usage), ..Default::default() }).await?;
	ensure!(run.state == RunState::Revoked, "the run is {:?} after it spent the limit", run.state);
	let queued = office.person().get_work_item(id, child.id.as_str()).await?;
	ensure!(queued.holds.contains(&Hold::Limit), "the child's holds are {:?}", queued.holds);
	let stopped = office.person().get_work_item(id, root.id.as_str()).await?;
	let Some(WaitFor::Decision { ask_id }) = stopped.waiting_for else { bail!("the root does not wait for a person") };
	let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	office.person().answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &key()).await?;
	let queued = office.person().get_work_item(id, child.id.as_str()).await?;
	ensure!(queued.holds.is_empty(), "a person raised the limit and the child's holds are {:?}", queued.holds);

	let helper = office.desk.client.as_agent(&helper.id);
	let held = Held::from(&helper.claim_work_item(id, &child.id, &claim(), &key()).await?);
	let sibling = office.person().create_work_item(id, &wanted, &key()).await?;
	let usage = Some(Usage { spend_micros: 100, ..Default::default() });
	helper.heartbeat_run(&held, &Heartbeat { usage, ..Default::default() }).await?;
	let stopped = office.person().get_work_item(id, child.id.as_str()).await?;
	let Some(WaitFor::Decision { ask_id }) = stopped.waiting_for else { bail!("the child does not wait for a person") };
	let answer = Answer::Decision { choice: Choice::Cancel, assignee: None, note: String::new() };
	office.person().answer_ask(id, &ask_id, &AnswerAsk { answer, usage: None }, &key()).await?;
	let sibling = office.person().get_work_item(id, sibling.id.as_str()).await?;
	ensure!(sibling.holds.contains(&Hold::Limit), "canceling raised the limit, and the holds are {:?}", sibling.holds);
	Ok(())
}

/// A run that ends because its runtime may no longer work counts as a return and waits.
async fn a_lost_scope_returns_the_work(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let id = &office.workspace.id;
	let (item, _) = office.start(&office.task()).await?;
	let scopes = PutConnection::new(vec![Scope::AgentsManage]);
	office.person().put_connection(id, &office.desk.runtime.id, &scopes).await?;
	let item = office.person().get_work_item(id, item.id.as_str()).await?;
	ensure!(item.status == Status::Queued && item.returns == 1, "{:?} after {} returns", item.status, item.returns);
	ensure!(item.holds.contains(&Hold::NotBefore), "it does not wait: {:?}", item.holds);

	let other = kit.desk(&office.workspace, &kit.other_runtime, 0).await?;
	let hidden = other.hire("other", &kit.person.0).await?;
	let runtime = office.desk.client.as_runtime(&office.desk.runtime.id);
	refused("a runtime that lists members", runtime.list_members(id, &first_page()).await, E::Forbidden)?;
	refused("a runtime that lists projects", runtime.list_projects(id, &first_page()).await, E::Forbidden)?;
	refused("an agent of another runtime", runtime.get_agent(id, &hidden.id, &Default::default()).await, E::NotFound)?;
	let agents = runtime.list_agents(id, &AgentQuery::default()).await?.items;
	ensure!(agents.iter().map(|agent| &agent.id).eq([&office.agent.id]), "it knows more than its own: {agents:?}");
	other.client.as_runtime(&other.runtime.id).list_members(id, &first_page()).await?;
	Ok(())
}

/// The runtime signs in as a person here. While its agent acts, that person has decided nothing.
async fn a_persons_token_does_not_let_an_agent_decide(kit: Arc<Kit>) -> Outcome {
	let person = &kit.person;
	let workspace = person.1.create_workspace(&kit.new_workspace(), &key()).await?;
	let id = &workspace.id;
	let desk = kit.desk(&workspace, person, 0).await?;
	let (boss, helper) = (desk.hire("boss", &person.0).await?, desk.hire("helper", &person.0).await?);
	let (as_boss, as_helper) = (desk.client.as_agent(&boss.id), desk.client.as_agent(&helper.id));
	let parent = person.1.create_work_item(id, &task(Some(Assignee::Agent(boss.id.clone()))), &key()).await?;
	let held = Held::from(&as_boss.claim_work_item(id, &parent.id, &claim(), &key()).await?);
	let mut wanted = task(Some(Assignee::Agent(helper.id.clone())));
	wanted.parent_id = Some(parent.id.clone());
	wanted.limits.max_attempts = Some(1);
	let child = as_boss.during(&held).create_work_item(id, &wanted, &key()).await?;
	let run = Held::from(&as_helper.claim_work_item(id, &child.id, &claim(), &key()).await?);
	let failure = Failure { code: "no_network".into(), message: "The network is down".into() };
	as_helper.fail_run(&run, &Fail { failure, retryable: true, usage: None }, &key()).await?;
	let to = Assign { assignee: Some(Assignee::Agent(boss.id.clone())), note: String::new() };
	let assigned = as_boss.during(&held).assign_work_item(id, &child.id, &to, &key()).await;
	refused("an agent that reassigns stopped work", assigned, E::PersonRequired)?;
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	let closed = as_boss.during(&held).close_work_item(id, &child.id, &close, &key()).await;
	refused("an agent that closes stopped work", closed, E::PersonRequired)
}

async fn an_agent_cannot_name_hidden_work(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let hidden = office.assign(&task(None)).await?;
	let (parent, held) = office.start(&office.task()).await?;
	let child = CreateWorkItem { parent_id: Some(parent.id), blocked_by: vec![hidden.id.clone()], ..office.task() };
	let made = office.worker().during(&held).create_work_item(&office.workspace.id, &child, &key()).await;
	refused("a blocker that the agent cannot see", made, E::InvalidRequest)
}

async fn blockers(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let (first, held) = office.start(&office.task()).await?;
	let second = office.assign(&CreateWorkItem { blocked_by: vec![first.id.clone()], ..office.task() }).await?;
	ensure!(second.holds.contains(&Hold::Blocked), "the holds are {:?}", second.holds);
	refused("claiming blocked work", worker.claim_work_item(id, &second.id, &claim(), &key()).await, E::NotClaimable)?;
	let own = CreateWorkItem { parent_id: Some(first.id.clone()), blocked_by: vec![first.id.clone()], ..office.task() };
	let own = worker.during(&held).create_work_item(id, &own, &key()).await;
	refused("a child that waits for its parent", own, E::DependencyCycle)?;
	// The parent cannot complete before its child, so these two could never end.
	let third = office.assign(&office.task()).await?;
	let below =
		CreateWorkItem { parent_id: Some(third.id.clone()), blocked_by: vec![second.id.clone()], ..office.task() };
	office.assign(&below).await?;
	for blocker in [&second, &third] {
		let child =
			CreateWorkItem { parent_id: Some(first.id.clone()), blocked_by: vec![blocker.id.clone()], ..office.task() };
		let child = worker.during(&held).create_work_item(id, &child, &key()).await;
		refused("a child whose blocker waits for its parent", child, E::DependencyCycle)?;
	}
	worker.submit_run(&held, &submit("Done"), &key()).await?;
	office.desk.offer(&second, 1, 15).await
}

async fn a_limit_asks_a_person(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, worker) = (&office.desk, &office.workspace.id, office.worker());
	let mut wanted = office.task();
	wanted.limits.max_attempts = Some(1);
	let (item, held) = office.start(&wanted).await?;
	let failure = Failure { code: "no_network".into(), message: "The network is down".into() };
	worker.fail_run(&held, &Fail { failure, retryable: true, usage: None }, &key()).await?;
	let event = desk.event("the stop", item.id.as_str(), 15, moved(Status::Waiting)).await?;
	ensure!(!event.work_item.closed, "work that waits for a decision counts as over");
	ensure!(event.waiting_for == Some(WaitKind::Decision), "it waits for {:?}", event.waiting_for);
	ensure!(event.cause == Cause::LimitReached, "the cause is {:?}", event.cause);

	let stopped = worker.get_work_item(id, item.id.as_str()).await?;
	let Some(WaitFor::Decision { ask_id }) = stopped.waiting_for else {
		bail!("`waiting_for` is {:?}", stopped.waiting_for);
	};
	let ask = worker.get_ask(id, &ask_id).await?;
	ensure!(matches!(&ask.body, AskBody::Decision { reason: StopReason::Attempts, .. }), "the ask is {:?}", ask.body);
	let answer = Answer::Decision { choice: Choice::Continue, assignee: None, note: String::new() };
	let answer = AnswerAsk { answer, usage: None };
	refused("the agent deciding for itself", worker.answer_ask(id, &ask_id, &answer, &key()).await, E::Forbidden)?;
	office.person().answer_ask(id, &ask_id, &answer, &key()).await?;
	let again = office.person().answer_ask(id, &ask_id, &answer, &key()).await;
	let accepted = conflict("a second answer", again, E::AlreadyAnswered)?.answer;
	ensure!(accepted == Some(answer.answer), "the refusal names the answer {accepted:?}");
	desk.offer(&item, 2, 15).await
}

async fn a_limit_on_children_ends_the_run(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let mut wanted = office.task();
	wanted.limits.max_children = Some(1);
	let (parent, held) = office.start(&wanted).await?;
	let child = CreateWorkItem { parent_id: Some(parent.id.clone()), ..office.task() };
	let holding = worker.during(&held);
	holding.create_work_item(id, &child, &key()).await?;
	let person = office.person().create_work_item(id, &child, &key()).await;
	ensure!(person.as_ref().is_err_and(|e| !e.ends_run()), "a person's child too many ended a run");
	refused("a person's child too many", person, E::LimitReached)?;
	let over = holding.create_work_item(id, &child, &key()).await;
	ensure!(over.as_ref().is_err_and(guild_client::Error::ends_run), "`run_ended` is missing");
	refused("one child too many", over, E::LimitReached)?;
	let late = worker.heartbeat_run(&held, &Heartbeat::default()).await;
	ensure!(late.as_ref().is_err_and(guild_client::Error::ends_run), "`run_ended` is missing");
	refused("going on", late, E::StaleFence)?;
	let stopped = office.person().get_work_item(id, parent.id.as_str()).await?;
	ensure!(stopped.status == Status::Waiting, "the parent is {:?}", stopped.status);
	Ok(())
}

/// Something that exists elsewhere must look exactly like something that does not exist.
async fn another_tenant_learns_nothing(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (item, held) = office.start(&office.task()).await?;
	let real = &office.workspace.id;
	let flip = |id: &str| {
		let end = if id.ends_with('0') { '1' } else { '0' };
		format!("{}{end}", &id[..id.len() - 1])
	};
	let missing = WorkspaceId::try_from(flip(real.as_str()))?;
	let agent: &AgentId = &office.agent.id;
	let runtime = &office.desk.runtime.id;
	let mut described = agent_named("worker", &kit.person.0);
	described.description = "Taken over".into();
	for (who, stranger) in [("a person", &kit.other_person.1), ("a runtime", &kit.other_runtime.1)] {
		for id in [real, &missing] {
			let held = Held { workspace_id: id.clone(), ..held.clone() };
			let page = &first_page();
			let work = &WorkItemQuery::default();
			let not_found = |what: &str, outcome| refused(&format!("{who}, {what}"), outcome, E::NotFound);
			not_found("getWorkspace", stranger.get_workspace(id).await.map(drop))?;
			not_found("listMembers", stranger.list_members(id, page).await.map(drop))?;
			not_found("listAgents", stranger.list_agents(id, &AgentQuery::default()).await.map(drop))?;
			not_found("getAgent", stranger.get_agent(id, agent, &Default::default()).await.map(drop))?;
			not_found("listWorkItems", stranger.list_work_items(id, work).await.map(drop))?;
			not_found("getWorkItem", stranger.get_work_item(id, item.id.as_str()).await.map(drop))?;
			let events = &EventQuery::default();
			not_found("listEvents", stranger.list_events(id, events).await.map(drop))?;
			not_found("streamEvents", stranger.stream_events(id, &StreamQuery::default()).await.map(drop))?;
			not_found("listRuns", stranger.list_runs(id, &item.id, page).await.map(drop))?;
			not_found("listArtifacts", stranger.list_artifacts(id, &item.id, page).await.map(drop))?;
			not_found("getRun", stranger.get_run(id, &held.run_id).await.map(drop))?;
			not_found("createWorkItem", stranger.create_work_item(id, &task(None), &key()).await.map(drop))?;
			not_found("claimWorkItem", stranger.claim_work_item(id, &item.id, &claim(), &key()).await.map(drop))?;
			not_found("heartbeatRun", stranger.heartbeat_run(&held, &Heartbeat::default()).await.map(drop))?;
			not_found("submitRun", stranger.submit_run(&held, &submit("Stolen"), &key()).await.map(drop))?;
			not_found("putAgent", stranger.put_agent(id, runtime, "worker", &described).await.map(drop))?;
			not_found("archiveAgent", stranger.archive_agent(id, runtime, "worker").await)?;
			not_found("as the agent", stranger.as_agent(agent).get_workspace(id).await.map(drop))?;
		}
	}
	let member = PutMember::new("Me", Role::Owner);
	let (subject, stranger) = (&kit.other_person.0.subject, &kit.other_person.1);
	refused("adding oneself", stranger.put_member(real, subject, &member).await, E::NotFound)?;
	let scopes = PutConnection::new(vec![Scope::WorkspaceRead]);
	refused("connecting a runtime", stranger.put_connection(real, runtime, &scopes).await, E::NotFound)?;
	refused("disconnecting it", stranger.remove_connection(real, runtime).await, E::NotFound)?;
	let back = SeekConnection { acknowledged: Sequence::default() };
	refused("replaying", stranger.seek_connection(real, runtime, &back, &key()).await, E::NotFound)?;
	refused("a stream of another's runtime", stranger.stream_runtime_events(runtime).await, E::NotFound)?;
	let after = office.person().get_run(real, &held.run_id).await?;
	ensure!(after.state == RunState::Active, "a stranger changed the run to {:?}", after.state);
	Ok(())
}

async fn disconnecting(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id) = (&office.desk, &office.workspace.id);
	let (item, held) = office.start(&office.task()).await?;
	office.person().remove_connection(id, &desk.runtime.id).await?;
	let stopped = desk.event("the end of the run", item.id.as_str(), 15, |body| match body {
		EventBody::WorkItemMoved(moved) => moved.run.clone().filter(|run| run.state == RunState::Revoked),
		_ => None,
	});
	ensure!(stopped.await?.id == held.run_id, "another run was revoked");
	let gone = |body: &EventBody| match body {
		EventBody::ConnectionUpdated(change) => (!change.connected).then_some(()),
		_ => None,
	};
	desk.event("the disconnection", desk.runtime.id.as_str(), 15, gone).await?;
	let late = office.worker().heartbeat_run(&held, &Heartbeat::default()).await;
	refused("a call after the disconnection", late, E::NotFound)?;

	// The agent was part of this work item, so it would see this if it were still connected.
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	office.person().close_work_item(id, &item.id, &close, &key()).await?;
	tokio::time::sleep(Duration::from_secs(2)).await;
	let events = desk.events()?;
	let last = events.last().context("no event arrived")?;
	ensure!(gone(&last.body).is_some(), "`{}` arrived after the disconnection", last.subject);
	Ok(())
}

/// The next event. None when Guild has closed the stream.
async fn next(stream: &mut Events) -> anyhow::Result<Option<Event>> {
	loop {
		// An open stream says something every 15 seconds.
		let heard = tokio::time::timeout(Duration::from_secs(20), stream.next()).await;
		match heard.context("the stream was silent for 20 seconds")?? {
			Some(Heard::Event(Received::Known(event))) => return Ok(Some(*event)),
			Some(_) => {}
			None => return Ok(None),
		}
	}
}

async fn read_to_offer(stream: &mut Events, item: &WorkItem) -> anyhow::Result<Vec<Event>> {
	let mut events: Vec<Event> = vec![];
	loop {
		let event = next(stream).await?.context("the stream closed")?;
		if let Some(before) = events.last() {
			ensure!(before.sequence < event.sequence, "the stream brought {event:?} after {before:?}");
		}
		let found = matches!(&event.body, EventBody::WorkItemOffered(offer) if offer.work_item.id == item.id);
		events.push(event);
		if found {
			return Ok(events);
		}
	}
}

async fn events_over_a_stream(kit: Arc<Kit>) -> Outcome {
	let (person, client) = (&kit.person.1, &kit.runtime.1);
	let id = &person.create_workspace(&kit.new_workspace(), &key()).await?.id;
	let wanted = CreateRuntime {
		name: "Conformance check".into(),
		principal: Some(kit.runtime.0.subject.clone()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let made = person.create_runtime(&wanted, &key()).await?;
	ensure!(made.signing_secret.is_none(), "`stream` delivery came with a signing secret");
	let runtime = &made.runtime.id;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
	person.put_connection(id, runtime, &PutConnection::new(scopes)).await?;
	let agent = client.put_agent(id, runtime, "worker", &agent_named("worker", &kit.person.0)).await?;
	let task = task(Some(Assignee::Agent(agent.id)));

	let mut first = client.stream_runtime_events(runtime).await?;
	let item = person.create_work_item(id, &task, &key()).await?;
	let events = read_to_offer(&mut first, &item).await?;
	let through = events.last().context("no event")?.sequence;
	let done = |stream: &Events| {
		let stream_id = stream.stream_id().context("the answer has no `Stream-Id`")?.clone();
		anyhow::Ok(Acknowledge { stream_id, workspace_id: id.clone(), through })
	};

	let mut second = client.stream_runtime_events(runtime).await?;
	while let Some(event) = next(&mut first).await? {
		ensure!(event.sequence > through, "the older stream repeats {event:?}");
	}
	let late = client.acknowledge_events(runtime, &done(&first)?).await;
	is("an acknowledgement from the older stream", late, E::InvalidState, "replaced")?;
	let confirm =
		async |stream: &Events| client.confirm_stream(runtime, stream.stream_id().expect("it was just sent")).await;
	is("a confirmation of the older stream", confirm(&first).await, E::InvalidState, "replaced")?;
	confirm(&second).await?;
	ensure!(read_to_offer(&mut second, &item).await? == events, "the new stream differs from the first");
	let connection = client.acknowledge_events(runtime, &done(&second)?).await?;
	ensure!(connection.acknowledged == through, "the position is {:?}", connection.acknowledged);

	let mut third = client.stream_runtime_events(runtime).await?;
	let item = person.create_work_item(id, &task, &key()).await?;
	let news = read_to_offer(&mut third, &item).await?;
	ensure!(news.iter().all(|event| event.sequence > through), "an acknowledged event came again");

	let back = SeekConnection { acknowledged: Sequence::default() };
	client.seek_connection(id, runtime, &back, &key()).await?;
	let late = client.acknowledge_events(runtime, &done(&third)?).await;
	is("an acknowledgement after a replay began", late, E::InvalidState, "closed")?;
	let mut replay = client.stream_runtime_events(runtime).await?;
	let again = read_to_offer(&mut replay, &item).await?;
	ensure!(again.ends_with(&[events, news].concat()), "the replay differs from what came before");
	Ok(())
}

async fn an_agent_is_seen_once_its_runtime_listens(kit: Arc<Kit>) -> Outcome {
	let (person, client) = (&kit.person.1, &kit.runtime.1);
	let id = &person.create_workspace(&kit.new_workspace(), &key()).await?.id;
	let wanted = CreateRuntime {
		name: "Conformance check".into(),
		principal: Some(kit.runtime.0.subject.clone()),
		visibility: None,
		delivery: Delivery::Stream,
		external_id: None,
	};
	let runtime = &person.create_runtime(&wanted, &key()).await?.runtime.id;
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
	person.put_connection(id, runtime, &PutConnection::new(scopes)).await?;
	client.put_agent(id, runtime, "worker", &agent_named("worker", &kit.person.0)).await?;
	let look = async || {
		let new = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
		let agent = person.get_team(id, &new).await?.agents.pop().context("the team has no agent")?;
		let may = agent.may_start.context("`may_start` is missing")?;
		ensure!(agent.connected && may.allowed && may.obstacles.is_empty(), "it says {may:?} about a new agent");
		let listed = person.list_agents(id, &new).await?.items.pop().context("the list has no agent")?;
		anyhow::Ok((agent.last_seen_at, listed.last_seen_at))
	};
	let before = look().await?;
	ensure!(before == (None, None), "nobody has listened yet, and it was seen at {before:?}");
	let stream = client.stream_runtime_events(runtime).await?;
	let seen = async {
		while !matches!(look().await?, (Some(team), Some(list)) if team == list) {
			tokio::time::sleep(Duration::from_millis(500)).await;
		}
		Ok(())
	};
	let seen = tokio::time::timeout(Duration::from_secs(20), seen).await;
	drop(stream);
	seen.context("the stream was open for 20 seconds, and `last_seen_at` does not say so")?
}

async fn a_person_follows_a_workspace(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (person, id) = (office.person(), &office.workspace.id);
	let start = StreamQuery { after: Some(Sequence::default()), ..Default::default() };
	let mut stream = person.stream_events(id, &start).await?;
	let item = office.assign(&office.task()).await?;
	let streamed = read_to_offer(&mut stream, &item).await?;
	let mut query = EventQuery { limit: Some(2), ..Default::default() };
	let mut listed = vec![];
	while listed.len() < streamed.len() {
		let slice = person.list_events(id, &query).await?;
		ensure!(slice.items.len() <= 2, "a slice of 2 has {} events", slice.items.len());
		listed.extend(slice.items);
		query.after = Some(slice.through);
		ensure!(slice.more || listed.len() >= streamed.len(), "the list ends before the stream");
	}
	ensure!(listed.starts_with(&streamed), "the list and the stream differ");
	let after = Some(streamed[1].sequence);
	let mut resumed = person.stream_events(id, &StreamQuery { after, ..Default::default() }).await?;
	ensure!(read_to_offer(&mut resumed, &item).await? == streamed[2..], "`after` does not go on where it says");

	let other = office.assign(&office.task()).await?;
	let order = Some(EventOrder::Newest);
	let mut query = EventQuery { order, root_id: Some(item.id.clone()), limit: Some(1), ..Default::default() };
	let mut past = vec![];
	loop {
		let slice = person.list_events(id, &query).await?;
		ensure!(slice.work_items.iter().all(|named| named.id == item.id), "the page names {:?}", slice.work_items);
		past.extend(slice.items);
		if !slice.more {
			break;
		}
		query.before = Some(slice.through);
	}
	past.reverse();
	let of = |item: &WorkItem| streamed.iter().filter(|e| e.subject == item.id.as_str()).cloned().collect::<Vec<_>>();
	ensure!(!past.is_empty() && past.starts_with(&of(&item)), "the past of one root is {past:?}");
	ensure!(!past.iter().any(|event| event.subject == other.id.as_str()), "the past of one root has another");
	Ok(())
}

/// An office whose agent may create roots, and a second agent for the work.
async fn creating_office(kit: &Arc<Kit>) -> anyhow::Result<(Office, CreateWorkItem)> {
	let office = kit.office().await?;
	let scopes = PutConnection::new(vec![Scope::AgentsManage, Scope::WorkPerform, Scope::WorkCreate]);
	office.person().put_connection(&office.workspace.id, &office.desk.runtime.id, &scopes).await?;
	let second = office.desk.hire("second", &kit.person.0).await?;
	Ok((office, task(Some(Assignee::Agent(second.id)))))
}

async fn a_creator_hears_of_its_work(kit: Arc<Kit>) -> Outcome {
	let (office, mut task) = creating_office(&kit).await?;
	let id = &office.workspace.id;
	let Some(Assignee::Agent(second)) = task.assignee.clone() else { bail!("the work has no agent") };
	refused("a place that a person names", person_with_place(&office, &task).await, E::InvalidRequest)?;
	task.creator_ref = Some("chat-1".into());
	let creator = office.worker();
	let item = creator.create_work_item(id, &task, &key()).await?;
	ensure!(item.creator_ref == task.creator_ref, "the creator's answer has {:?}", item.creator_ref);

	let worker = office.desk.client.as_agent(&second);
	office.desk.offer(&item, 1, 15).await?;
	let briefing = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(briefing.work_item.creator_ref.is_none(), "the worker sees the creator's place");
	worker.submit_run(&Held::from(&briefing), &submit("done"), &key()).await?;
	let end = office.desk.event("the end", item.id.as_str(), 15, moved(Status::Completed)).await?;
	ensure!(end.work_item.creator_ref == task.creator_ref, "the event has {:?}", end.work_item.creator_ref);

	let own = WorkItemQuery { involves_id: Some(office.agent.id.to_string()), ..Default::default() };
	let listed = creator.list_work_items(id, &own).await?.items;
	ensure!(listed.len() == 1 && listed[0].creator_ref == task.creator_ref, "the creator lists {listed:?}");
	let seen = office.person().get_work_item(id, item.id.as_str()).await?;
	ensure!(seen.creator_ref.is_none(), "a person sees the creator's place");
	let events = office.person().list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
	ensure!(!serde_json::to_string(&events)?.contains("chat-1"), "a person's events have the creator's place");
	Ok(())
}

async fn person_with_place(office: &Office, task: &CreateWorkItem) -> Result<WorkItem, guild_client::Error> {
	let task = CreateWorkItem { creator_ref: Some("chat-1".into()), ..task.clone() };
	office.person().create_work_item(&office.workspace.id, &task, &key()).await
}

async fn follow_ups_end(kit: Arc<Kit>) -> Outcome {
	let (office, mut task) = creating_office(&kit).await?;
	let id = &office.workspace.id;
	let creator = office.worker();
	task.limits.max_follow_ups = Some(2);
	let first = creator.create_work_item(id, &task, &key()).await?;
	task.limits = Limits::default();
	task.follows_id = Some(first.id.clone());
	refused(
		"a line that someone else began",
		office.person().create_work_item(id, &task, &key()).await,
		E::InvalidRequest,
	)?;
	for _ in 0..2 {
		let next = creator.create_work_item(id, &task, &key()).await?;
		ensure!(next.follows_id == task.follows_id, "the answer has {:?}", next.follows_id);
		task.follows_id = Some(next.id);
	}
	for _ in 0..2 {
		refused("one root too many", creator.create_work_item(id, &task, &key()).await, E::LimitReached)?;
	}
	let events = office.person().list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
	let told = events.items.iter().filter(|event| match &event.body {
		EventBody::LimitReached(limit) => {
			limit.reason == StopReason::FollowUps && limit.root_id.as_ref() == Some(&first.id)
		}
		_ => false,
	});
	ensure!(told.count() == 1, "people must be told once that the line is at its limit");
	task.follows_id = None;
	creator.create_work_item(id, &task, &key()).await?;
	Ok(())
}

async fn messages_while_working(kit: Arc<Kit>) -> Outcome {
	let (office, mut task) = creating_office(&kit).await?;
	let id = &office.workspace.id;
	let Some(Assignee::Agent(second)) = task.assignee.clone() else { bail!("the work has no agent") };
	task.creator_ref = Some("chat-1".into());
	task.limits.max_messages = Some(2);
	let creator = office.worker();
	let item = creator.create_work_item(id, &task, &key()).await?;
	office.desk.offer(&item, 1, 15).await?;
	let worker = office.desk.client.as_agent(&second);
	let listening = Claim { accepts_guidance: true, ..claim() };
	let briefing = worker.claim_work_item(id, &item.id, &listening, &key()).await?;
	let held = Held::from(&briefing);
	let worker = worker.during(&held);
	let sent_as = |wanted: GuidanceId| {
		move |body: &EventBody| match body {
			EventBody::GuidanceSent(message) if message.id == wanted => Some(message.clone()),
			_ => None,
		}
	};

	let down = SendGuidance { text: "Mind the gap".into(), to: Recipient::Worker, restart: false };
	let up = SendGuidance { text: "Which gap?".into(), to: Recipient::Requester, restart: false };
	let sent = creator.send_guidance(id, &item.id, &down, &key()).await?.guidance;
	let event = office.desk.event("the message", item.id.as_str(), 15, sent_as(sent.id.clone())).await?;
	ensure!(event.run_id.as_ref() == Some(&held.run_id), "the event names the run {:?}", event.run_id);
	ensure!(event.creator_ref.is_none(), "a message to the worker names the creator's place");
	ensure!(event.recipient.is_none() && sent.recipient.is_none(), "a message to whoever works is put to {event:?}");
	refused("someone else's message", creator.take_guidance(id, &item.id, &sent.id).await, E::Forbidden)?;
	let taken = worker.take_guidance(id, &item.id, &sent.id).await?;
	ensure!(taken.taken_by.as_ref() == Some(&held.run_id), "the message was taken by {:?}", taken.taken_by);

	let answer = worker.send_guidance(id, &item.id, &up, &key()).await?.guidance;
	let event = office.desk.event("the answer", item.id.as_str(), 15, sent_as(answer.id.clone())).await?;
	ensure!(event.to == Some(office.agent.id.clone()), "the answer is put to {:?}", event.to);
	let creator_is = Some(Party::Agent(office.agent.id.clone()));
	ensure!(
		event.recipient == creator_is && answer.recipient == creator_is,
		"`recipient` differs from `to`: {event:?}"
	);
	ensure!(event.creator_ref == task.creator_ref, "the answer names the place {:?}", event.creator_ref);
	let waiting = GuidanceQuery { state: Some(GuidanceState::Pending), ..Default::default() };
	let listed = creator.list_guidance(id, &item.id, &waiting).await?.items;
	ensure!(listed == std::slice::from_ref(&answer), "the creator reads {listed:?}");
	creator.take_guidance(id, &item.id, &answer.id).await?;

	let over = worker.send_guidance(id, &item.id, &up, &key()).await;
	ensure!(over.as_ref().is_err_and(|e| !e.ends_run()), "one message too many ended the run");
	refused("one message too many", over, E::LimitReached)?;
	let colleague = office.desk.hire("colleague", &kit.person.0).await?;
	let stranger = office.desk.client.as_agent(&colleague.id);
	refused("a stranger's message", stranger.send_guidance(id, &item.id, &down, &key()).await, E::NotFound)?;
	office.person().send_guidance(id, &item.id, &down, &key()).await?;
	let run = worker.heartbeat_run(&held, &Heartbeat::default()).await?;
	ensure!(run.state == RunState::Active, "the run is {:?} after the messages", run.state);
	Ok(())
}

async fn a_restart_message_ends_a_time_pause(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker, person) = (&office.workspace.id, office.worker(), office.person());
	let (item, held) = office.start(&office.task()).await?;
	let until = Timestamp(jiff::Timestamp::now() + jiff::SignedDuration::from_hours(1));
	let pause = Pause { until: WaitFor::Time { until }, continuation: None, usage: None };
	let paused = worker.pause_run(&held, &pause, &key()).await?;
	ensure!(paused.status == Status::Waiting, "after a time pause it is {:?}", paused.status);
	let restart = SendGuidance { text: "Start now".into(), to: Recipient::Worker, restart: true };
	let sent = person.send_guidance(id, &item.id, &restart, &key()).await?;
	ensure!(sent.effect == Some(GuidanceEffect::Woken), "the restart reported {:?}", sent.effect);
	let back = person.get_work_item(id, item.id.as_str()).await?;
	ensure!(back.status == Status::Queued && back.waiting_for.is_none(), "after restart it is {:?}", back.status);
	let next = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(next.guidance == [sent.guidance], "the next briefing did not carry the restart message");
	Ok(())
}

async fn questions(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let id = &office.workspace.id;
	let expert = office.desk.hire("expert", &kit.person.0).await?;
	let (item, held) = office.start(&office.task()).await?;
	let (worker, helper) = (office.worker(), office.desk.client.as_agent(&expert.id));
	let holding = worker.during(&held);
	let mine = Extensions([("example.com/question".to_owned(), json!(key()))].into());
	let mut wanted = CreateAsk {
		to: Party::Agent(expert.id.clone()),
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: Some(600),
		extensions: mine.clone(),
	};
	let bare = worker.create_ask(id, &item.id, &wanted, &key()).await;
	refused("a question without `Acting-Run`", bare, E::PreconditionRequired)?;
	let ask = holding.create_ask(id, &item.id, &wanted, &key()).await?;
	ensure!(ask.escalates_at.is_some(), "a question to an agent has no `escalates_at`");
	ensure!(ask.extensions == mine, "the question has the `extensions` {:?}", ask.extensions);
	let about = |wanted: AskId, state: AskState| {
		move |body: &EventBody| match body {
			EventBody::AskCreated(ask) | EventBody::AskAnswered(ask) if ask.id == wanted && ask.state == state => {
				Some(ask.clone())
			}
			_ => None,
		}
	};
	office.desk.event("the question", item.id.as_str(), 15, about(ask.id.clone(), AskState::Open)).await?;
	let seen = helper.get_ask(id, &ask.id).await?;
	ensure!(seen == ask, "the agent that is asked reads {seen:?}");
	let answer = AnswerAsk { answer: Answer::Question { text: "Blue".into(), note: None }, usage: None };
	refused("its own answer", worker.answer_ask(id, &ask.id, &answer, &key()).await, E::Forbidden)?;
	let answered = helper.answer_ask(id, &ask.id, &answer, &key()).await?;
	office.desk.event("the answer", item.id.as_str(), 15, about(ask.id.clone(), AskState::Answered)).await?;
	refused("a second answer", helper.answer_ask(id, &ask.id, &answer, &key()).await, E::AlreadyAnswered)?;
	let query = AskQuery { work_item_id: Some(item.id.clone()), ..Default::default() };
	let listed = worker.list_asks(id, &query).await?.items;
	ensure!(listed == [answered], "the list of asks is {listed:?}");

	let me = office.person().get_me().await?;
	let member = me.memberships.iter().find(|m| m.workspace_id == *id).context("the person is no member")?;
	wanted.to = Party::Member(member.member_id.clone());
	let timed = holding.create_ask(id, &item.id, &wanted, &key()).await;
	refused("a time limit for a person", timed, E::InvalidRequest)?;
	wanted.escalate_after_seconds = None;
	let ask = holding.create_ask(id, &item.id, &wanted, &key()).await?;
	refused("an agent's answer for its person", worker.answer_ask(id, &ask.id, &answer, &key()).await, E::Forbidden)?;
	office.person().answer_ask(id, &ask.id, &answer, &key()).await?;
	let ask = holding.create_ask(id, &item.id, &wanted, &key()).await?;
	let withdrawn = holding.cancel_ask(id, &ask.id, &key()).await?;
	ensure!(withdrawn.state == AskState::Canceled, "a withdrawn question is {:?}", withdrawn.state);
	Ok(())
}

async fn questions_end(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let expert = office.desk.hire("expert", &kit.person.0).await?;
	let mut task = office.task();
	task.limits.max_asks = Some(21);
	let (item, held) = office.start(&task).await?;
	let holding = worker.during(&held);
	let wanted = CreateAsk {
		to: Party::Agent(expert.id.clone()),
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let mut last = None;
	for _ in 0..20 {
		last = Some(holding.create_ask(id, &item.id, &wanted, &key()).await?);
	}
	for _ in 0..2 {
		let over = holding.create_ask(id, &item.id, &wanted, &key()).await;
		ensure!(over.as_ref().is_err_and(|e| !e.ends_run()), "open question 21 ended the run");
		refused("open question 21", over, E::LimitReached)?;
	}
	for _ in 0..2 {
		let ask = last.take().context("no question is open")?;
		holding.cancel_ask(id, &ask.id, &key()).await?;
		if let Ok(ask) = holding.create_ask(id, &item.id, &wanted, &key()).await {
			last = Some(ask);
		}
	}
	ensure!(last.is_none(), "agents asked more questions than `max_asks`");
	office.person().create_ask(id, &item.id, &wanted, &key()).await?;
	worker.heartbeat_run(&held, &Heartbeat::default()).await?;
	let events = office.person().list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?;
	let told: Vec<_> = events
		.items
		.iter()
		.filter_map(|event| match &event.body {
			EventBody::LimitReached(limit) => Some(limit.reason),
			_ => None,
		})
		.collect();
	ensure!(told == [StopReason::OpenAsks, StopReason::Asks], "people were told of {told:?}");
	Ok(())
}

async fn a_person_answers_elsewhere(kit: Arc<Kit>) -> Outcome {
	let person = &kit.person.0;
	if !person.token().starts_with("dev-person-") {
		return Err(Skipped("only NyxID signs a token for one answer, and the kit cannot ask it for one").into());
	}
	let confirmed = |entry: &ConfirmedAnswer| {
		let entry = BASE64_URL_SAFE_NO_PAD.encode(serde_json::to_vec(entry)?);
		anyhow::Ok(kit.anonymous.with(Credential::Bearer(format!("dev-answer-{entry}.{}", person.subject))))
	};
	let office = kit.office().await?;
	let id = &office.workspace.id;
	let (item, held) = office.start(&office.task()).await?;
	let to = Party::Member(office.workspace.escalation_contact.clone());
	let wanted = CreateAsk {
		to,
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = office.worker().during(&held).create_ask(id, &item.id, &wanted, &key()).await?;

	let answer = AnswerToConfirm::new(id, &ask, Answer::Question { text: "Blue".into(), note: None });
	let entry = answer.confirmed(ConfirmedBy::PrivateChat, key());
	let own = confirmed(&entry)?;
	refused("a token for one answer that reads", own.get_ask(id, &ask.id).await, E::Forbidden)?;
	refused(
		"the same as an agent",
		own.as_agent(&office.agent.id).send_confirmed(&answer, &key()).await,
		E::PersonRequired,
	)?;
	let changed = AnswerToConfirm { body: answer.body.replace("Blue", "Red"), ..answer.clone() };
	refused("a changed answer", own.send_confirmed(&changed, &key()).await, E::PersonRequired)?;
	let later = ConfirmedAnswer { ask_revision: Revision(ask.revision.0 + 1), ..entry.clone() };
	let later = confirmed(&later)?.send_confirmed(&answer, &key()).await;
	refused("an answer to another revision", later, E::RevisionMismatch)?;

	let first = own.send_confirmed(&answer, &entry.confirmation_id).await?;
	ensure!(first.answered_by.as_ref() == Some(&wanted.to), "it was answered by {:?}", first.answered_by);
	let again = own.send_confirmed(&answer, &entry.confirmation_id).await?;
	ensure!(again == first, "sent again, the answer is {again:?}");
	let records = office.person().list_audit(id, &first_page()).await?.items;
	let told = records.iter().find(|one| one.operation == "answerAsk" && one.outcome == AuditOutcome::Allowed);
	let told = told.and_then(|one| one.confirmation.clone());
	let meant = Confirmation { by: ConfirmedBy::PrivateChat, id: entry.confirmation_id.clone() };
	ensure!(told.as_ref() == Some(&meant), "the audit has the confirmation {told:?}");
	Ok(())
}

async fn a_person_approves_one_request(kit: Arc<Kit>) -> Outcome {
	let person = &kit.person.0;
	if !person.token().starts_with("dev-person-") {
		return Err(Skipped("only the mock lets the kit issue an approval").into());
	}
	let approved = |entry: &ConfirmedRequest| {
		let entry = BASE64_URL_SAFE_NO_PAD.encode(serde_json::to_vec(entry)?);
		anyhow::Ok(kit.anonymous.with(Credential::Bearer(format!("dev-request-{entry}.{}", person.subject))))
	};
	let office = kit.office().await?;
	let id = &office.workspace.id;
	let request = RequestToConfirm::create_runtime(&CreateRuntime {
		name: "Shared".into(),
		visibility: Some(RuntimeVisibility::Public),
		principal: Some(kit.runtime.0.subject.clone()),
		delivery: Delivery::Stream,
		external_id: None,
	});
	let entry = request.confirmed(key());
	let sender = approved(&entry)?;
	refused("reading with an approval", sender.get_workspace(id).await, E::Forbidden)?;
	refused("another key", sender.send_approved(&request, &key()).await, E::PersonRequired)?;
	let made = sender.send_approved(&request, &entry.confirmation_id).await?;
	let again = approved(&entry)?.send_approved(&request, &entry.confirmation_id).await?;
	ensure!(made == again, "registration did not repeat");
	let runtime = &made.runtime;
	let connect = RequestToConfirm::put_connection(id, &runtime.id, &PutConnection::new(vec![Scope::WorkPerform]));
	let entry = connect.confirmed(key());
	approved(&entry)?.send_approved(&connect, &entry.confirmation_id).await?;

	let team = RequestToConfirm::create_department(
		id,
		&serde_json::from_value(json!({
			"name":"Support","leader":Leader::Agent(office.agent.id.clone()),"routing":"open","max_concurrent_runs":3,
		}))?,
	);
	let entry = team.confirmed(key());
	let made = approved(&entry)?.send_approved(&team, &entry.confirmation_id).await?;
	let change = |n| {
		RequestToConfirm::update_department(
			id,
			&made.id,
			made.revision,
			&UpdateDepartment { max_concurrent_runs: Some(n), ..Default::default() },
		)
	};
	let entry = change(4).confirmed(key());
	let raised = approved(&entry)?.send_approved(&change(4), &entry.confirmation_id).await;
	refused("a higher department limit", raised, E::PersonRequired)?;
	let entry = change(2).confirmed(key());
	let new = approved(&entry)?.send_approved(&change(2), &entry.confirmation_id).await?;
	ensure!(new.max_concurrent_runs == 2, "the department limit did not change");
	let records = office.person().list_audit(id, &first_page()).await?.items;
	let meant = Confirmation { by: ConfirmedBy::Page, id: entry.confirmation_id };
	ensure!(
		records.iter().any(|r| r.confirmation.as_ref() == Some(&meant) && r.outcome == AuditOutcome::Allowed),
		"the audit lacks the approval"
	);
	let rotate = RequestToConfirm::rotate_runtime_secret(&office.desk.runtime.id, &RotateSecret::default());
	let entry = rotate.confirmed(key());
	let issued = approved(&entry)?.send_approved(&rotate, &entry.confirmation_id).await?;
	let repeat = approved(&entry)?.send_approved(&rotate, &entry.confirmation_id).await?;
	ensure!(issued == repeat, "a repeat changed the signing secret");
	office.person().remove_connection(id, &runtime.id).await?;
	let archive = UpdateRuntime { state: Some(Lifecycle::Archived), ..Default::default() };
	office.person().update_runtime(&runtime.id, runtime.revision, &archive, &key()).await?;
	Ok(())
}

async fn pauses(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let (item, held) = office.start(&office.task()).await?;
	let runtime = office.desk.client.as_runtime(&office.desk.runtime.id);
	let pause = |until| Pause { until, continuation: None, usage: None };
	let resume = |run: Option<&Held>| Resume { run_id: run.map(|run| run.run_id.clone()), note: String::new() };
	let sign_in = || WaitFor::Authorization { reason: "Sign in".into(), url: None };
	let on_offer = |what: &str, item: WorkItem| {
		ensure!(item.status == Status::Queued && item.holds.is_empty(), "{what}, it is {item:?}");
		ensure!(item.paused_run_id.is_none(), "{what}, it names the paused run {:?}", item.paused_run_id);
		anyhow::Ok(())
	};

	let url = Some("http://example.com/sign-in".into());
	let open = WaitFor::Authorization { reason: "Sign in".into(), url };
	refused("a sign-in without TLS", worker.pause_run(&held, &pause(open), &key()).await, E::InvalidRequest)?;
	let paused = worker.pause_run(&held, &pause(sign_in()), &key()).await?;
	ensure!(paused.status == Status::Waiting, "after a pause it is {:?}", paused.status);
	ensure!(paused.waiting_for == Some(sign_in()), "it waits for {:?}", paused.waiting_for);
	let named = runtime.get_work_item(id, item.id.as_str()).await?.paused_run_id;
	ensure!(named.as_ref() == Some(&held.run_id), "it names the paused run {named:?}");
	refused("a heartbeat after the pause", worker.heartbeat_run(&held, &Heartbeat::default()).await, E::StaleFence)?;
	let nameless = runtime.resume_work_item(id, &item.id, &resume(None), &key()).await;
	refused("a runtime that names no run", nameless, E::InvalidRequest)?;
	on_offer("resumed by a person", office.person().resume_work_item(id, &item.id, &resume(None), &key()).await?)?;

	// The approval can arrive before the pause.
	let next = Held::from(&worker.claim_work_item(id, &item.id, &claim(), &key()).await?);
	let late = runtime.resume_work_item(id, &item.id, &resume(Some(&held)), &key()).await;
	refused("an approval for an old run", late, E::StaleFence)?;
	office.person().resume_work_item(id, &item.id, &resume(Some(&next)), &key()).await?;
	on_offer("approved before the pause", worker.pause_run(&next, &pause(sign_in()), &key()).await?)?;

	let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(), &key()).await?);
	let mut wanted = office.task();
	wanted.parent_id = Some(item.id.clone());
	let child = worker.during(&held).create_work_item(id, &wanted, &key()).await?;
	worker.pause_run(&held, &pause(WaitFor::Children { or_failed: false }), &key()).await?;
	let run = Held::from(&worker.claim_work_item(id, &child.id, &claim(), &key()).await?);
	worker.submit_run(&run, &submit("Done"), &key()).await?;
	let back = office.person().get_work_item(id, item.id.as_str()).await?;
	ensure!(back.status == Status::Queued, "its last child closed and it is {:?}", back.status);
	ensure!(back.returns == 0, "it counted {} returns", back.returns);

	// It also ends when one child fails for good, and the others go on.
	let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(), &key()).await?);
	let [fails, goes_on] = [
		worker.during(&held).create_work_item(id, &wanted, &key()).await?,
		worker.during(&held).create_work_item(id, &wanted, &key()).await?,
	];
	let or_failed = pause(WaitFor::Children { or_failed: true });
	let waits = worker.pause_run(&held, &or_failed, &key()).await?;
	ensure!(waits.status == Status::Waiting, "both children are open and it is {:?}", waits.status);
	ensure!(waits.waiting_for == Some(or_failed.until), "it waits for {:?}", waits.waiting_for);
	let run = Held::from(&worker.claim_work_item(id, &fails.id, &claim(), &key()).await?);
	let failure = Failure { code: "agent_gave_up".into(), message: "No way in".into() };
	worker.fail_run(&run, &Fail { failure, retryable: false, usage: None }, &key()).await?;
	let back = office.person().get_work_item(id, item.id.as_str()).await?;
	ensure!(back.status == Status::Queued, "a child failed and it is {:?}", back.status);
	ensure!(back.returns == 0, "it counted {} returns", back.returns);
	let other = office.person().get_work_item(id, goes_on.id.as_str()).await?;
	ensure!(other.status == Status::Queued, "the other child is {:?}", other.status);
	let briefing = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	let told = briefing.related.iter().find(|one| one.work_item_id == fails.id);
	ensure!(told.is_some_and(|one| one.failure.is_some()), "the next run is told {told:?}");
	Ok(())
}

async fn comments_and_artifacts(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker, person) = (&office.workspace.id, office.worker(), office.person());
	let item = office.assign(&office.task()).await?;
	let say = |text: &str, reply_to| CreateComment {
		text: text.into(),
		reply_to,
		mentions: vec![],
		mentioned_agents: vec![],
	};
	let first = person.create_comment(id, &item.id, &say("Look at page 2", None), &key()).await?;
	office.desk.offer(&item, 1, 15).await?;
	let briefing = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(briefing.comments == [first.clone()], "the briefing has the comments {:?}", briefing.comments);
	let held = Held::from(&briefing);
	let holding = worker.during(&held);
	let bare = worker.create_comment(id, &item.id, &say("Done", None), &key()).await;
	refused("an agent's comment without `Acting-Run`", bare, E::PreconditionRequired)?;
	let reply = holding.create_comment(id, &item.id, &say("Done", Some(first.id.clone())), &key()).await?;
	let listed = person.list_comments(id, &item.id, &CommentQuery::default()).await?.items;
	ensure!(listed == [first.clone(), reply.clone()], "the list of comments is {listed:?}");
	let mut back = CommentQuery { order: Some(EventOrder::Newest), limit: Some(1), ..Default::default() };
	for expected in [reply, first] {
		let page = person.list_comments(id, &item.id, &back).await?;
		ensure!(page.items == [expected], "from the newest on, a page has {:?}", page.items);
		back.cursor = page.next_cursor;
	}
	ensure!(back.cursor.is_none(), "there is one more page after all comments");
	let read = worker.get_comment(id, &item.id, &listed[1].id).await?;
	ensure!(read == listed[1], "one comment by its id is {read:?}");
	let astray = office.assign(&office.task()).await?.id;
	refused("a comment on other work", person.get_comment(id, &astray, &read.id).await, E::NotFound)?;
	for (q, expected) in [("PAGE look", &listed[..1]), ("done", &listed[1..]), ("done page", &[])] {
		let (mut found, mut query) = (vec![], CommentQuery { q: Some(q.into()), ..Default::default() });
		loop {
			let page = worker.list_comments(id, &item.id, &query).await?;
			found.extend(page.items);
			query.cursor = page.next_cursor;
			if query.cursor.is_none() {
				break;
			}
		}
		ensure!(found == expected, "the comments with {q:?} are {found:?}");
	}
	let from = |n: usize, order| CommentQuery {
		from_comment_id: Some(listed[n].id.clone()),
		order: Some(order),
		..Default::default()
	};
	for (n, order, expected) in [
		(0, EventOrder::Oldest, vec![0, 1]),
		(1, EventOrder::Oldest, vec![1]),
		(1, EventOrder::Newest, vec![1, 0]),
		(0, EventOrder::Newest, vec![0]),
	] {
		let page = person.list_comments(id, &item.id, &from(n, order)).await?.items;
		let expected: Vec<Comment> = expected.into_iter().map(|n: usize| listed[n].clone()).collect();
		ensure!(page == expected, "the list that begins with comment {n}, {order:?}, is {page:?}");
	}
	let elsewhere = person.list_comments(id, &astray, &from(0, EventOrder::Oldest)).await;
	refused("a list that begins with a comment on other work", elsewhere, E::NotFound)?;
	for (item, expected) in [(&item.id, 2), (&astray, 0)] {
		let count = person.get_work_item(id, item.as_str()).await?.comment_count;
		ensure!(count == Some(expected), "it has {expected} comments and says {count:?}");
	}

	let artifact = |uri: &str| NewArtifact {
		name: "Report".into(),
		uri: uri.into(),
		media_type: None,
		size_bytes: None,
		sha256: None,
		extensions: Default::default(),
	};
	let good = artifact("https://example.com/report");
	let added = holding.create_artifact(id, &item.id, &good, &key()).await?;
	ensure!(added.run_id.as_ref() == Some(&held.run_id), "the artifact is from the run {:?}", added.run_id);
	let password = artifact("https://user:password@example.com/report");
	refused("a password", holding.create_artifact(id, &item.id, &password, &key()).await, E::InvalidRequest)?;
	refused("no run", worker.create_artifact(id, &item.id, &good, &key()).await, E::PreconditionRequired)?;
	worker.submit_run(&held, &submit("Done"), &key()).await?;
	is("after the end", person.create_artifact(id, &item.id, &good, &key()).await, E::InvalidState, "completed")?;
	person.create_comment(id, &item.id, &say("Thanks", None), &key()).await?;
	Ok(())
}

async fn agents_talk_about_work_of_others(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person, desk) = (&office.workspace.id, office.person(), &office.desk);
	let guest = desk.hire("guest", &kit.person.0).await?;
	let as_guest = desk.client.as_agent(&guest.id);
	let item = office.assign(&office.task()).await?;
	let note =
		|text: &str| CreateComment { text: text.into(), reply_to: None, mentions: vec![], mentioned_agents: vec![] };
	let say = async |text: &str| as_guest.create_comment(id, &item.id, &note(text), &key()).await;
	refused("a comment of an agent with no part in it", say("Hello").await, E::NotFound)?;
	refused("naming itself", as_guest.put_participant(id, &item.id, guest.id.as_str()).await, E::NotFound)?;
	let to_guest = CreateComment { mentioned_agents: vec![guest.id.clone()], ..note("For you") };
	let to_guest = async || person.create_comment(id, &item.id, &to_guest, &key()).await;
	refused("naming an agent that cannot read the work", to_guest().await, E::InvalidRequest)?;

	let named = person.put_participant(id, &item.id, guest.id.as_str()).await?;
	ensure!(named.participants == [Participant::Agent(guest.id.clone())], "it has {:?}", named.participants);
	let again = person.put_participant(id, &item.id, guest.id.as_str()).await?;
	ensure!(again.revision == named.revision, "the same call again changed {again:?}");
	let said = say("Hello").await?;
	ensure!(said.author == Actor::Agent(guest.id.clone()), "the comment is from {:?}", said.author);
	let read = as_guest.get_work_item(id, item.id.as_str()).await?;
	ensure!(read.status == item.status && read.run_id.is_none(), "the comment changed {read:?}");
	let person_said = person.create_comment(id, &item.id, &note("Hello you"), &key()).await?;
	let comments = as_guest.list_comments(id, &item.id, &CommentQuery::default()).await?.items;
	ensure!(comments == [said.clone(), person_said], "it reads {comments:?}");

	let named = to_guest().await?;
	ensure!(named.mentioned_agents == [guest.id.clone()], "the comment names {:?}", named.mentioned_agents);
	let agent_id = Some(guest.id.clone());
	let query = EventQuery { agent_id, kind: Some("comment.created".into()), ..Default::default() };
	let found = as_guest.list_events(id, &query).await?.items.into_iter().filter_map(|event| match event.body {
		EventBody::CommentCreated(comment) => Some(comment.id),
		_ => None,
	});
	let found: Vec<_> = found.collect();
	ensure!(found == [said.id, named.id], "it finds the comments {found:?}");
	let read = as_guest.get_work_item(id, item.id.as_str()).await?;
	ensure!(read.status == item.status && read.run_id.is_none(), "the comment that names it changed {read:?}");

	let out = person.remove_participant(id, &item.id, guest.id.as_str()).await?;
	ensure!(out.participants.is_empty(), "it still has {:?}", out.participants);
	refused("a comment after that", say("Bye").await, E::NotFound)?;
	person.put_participant(id, &item.id, guest.id.as_str()).await?;
	let close = Close { outcome: CloseAs::Canceled, reason: String::new() };
	person.close_work_item(id, &item.id, &close, &key()).await?;
	let status = conflict("a comment on closed work", say("Bye").await, E::InvalidState)?.status;
	ensure!(status.as_deref() == Some("canceled"), "the refusal has the status {status:?}");
	Ok(())
}

async fn plans_change(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker, person) = (&office.workspace.id, office.worker(), office.person());
	let item = office.assign(&CreateWorkItem { start: false, ..office.task() }).await?;
	let title = UpdateWorkItem { title: Some("Another title".into()), ..Default::default() };
	let changed = person.update_work_item(id, &item.id, item.revision, &title, &key()).await?;
	ensure!(changed.title == "Another title" && changed.revision > item.revision, "the change gave {changed:?}");
	let late = person.update_work_item(id, &item.id, item.revision, &title, &key()).await;
	refused("a change to an old revision", late, E::RevisionMismatch)?;
	refused(
		"a change without the parent",
		worker.start_work_item(id, &item.id, &key()).await,
		E::PreconditionRequired,
	)?;
	ensure!(person.start_work_item(id, &item.id, &key()).await?.status == Status::Queued, "it did not start");
	ensure!(person.shelve_work_item(id, &item.id, &key()).await?.status == Status::Backlog, "it was not shelved");

	let other = office.assign(&office.task()).await?;
	let blocked = person.put_blocker(id, &item.id, &other.id).await?;
	ensure!(blocked.blocked_by == [other.id.clone()], "the blockers are {:?}", blocked.blocked_by);
	refused("a loop", person.put_blocker(id, &other.id, &item.id).await, E::DependencyCycle)?;
	ensure!(person.remove_blocker(id, &item.id, &other.id).await?.blocked_by.is_empty(), "the blocker is still there");

	let no = Decline { reason: "I cannot read the archive".into() };
	refused("someone else's refusal", person.decline_work_item(id, &other.id, &no, &key()).await, E::Forbidden)?;
	let declined = worker.decline_work_item(id, &other.id, &no, &key()).await?;
	ensure!(matches!(declined.waiting_for, Some(WaitFor::Decision { .. })), "it waits for {:?}", declined.waiting_for);

	let (third, held) = office.start(&office.task()).await?;
	let failure = Failure { code: "no_disk".into(), message: "The disk is full".into() };
	let failed = worker.fail_run(&held, &Fail { failure, retryable: false, usage: None }, &key()).await?;
	ensure!(failed.status == Status::Failed, "after the failure it is {:?}", failed.status);
	refused(
		"an agent that starts it again",
		worker.start_work_item(id, &third.id, &key()).await,
		E::PreconditionRequired,
	)?;
	let again = person.start_work_item(id, &third.id, &key()).await?;
	ensure!(again.status == Status::Queued && again.closed_at.is_none(), "started again, it is {again:?}");
	office.desk.offer(&third, 2, 15).await?;

	let history = person.list_work_item_history(id, &item.id, &first_page()).await?.items;
	let edits = history.iter().filter(|e| matches!(&e.change, HistoryChange::Edited { .. })).count();
	let moves = history.iter().filter(|e| matches!(&e.change, HistoryChange::Moved { .. })).count();
	ensure!((edits, moves) == (3, 2), "the history has {edits} edits and {moves} moves");
	Ok(())
}

async fn hand_offs(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let second = office.desk.hire("second", &kit.person.0).await?;
	let mut task = office.task();
	task.limits.max_handoffs = Some(1);
	let (item, held) = office.start(&task).await?;
	let to = |agent: &AgentId| HandOff { to: Assignee::Agent(agent.clone()), note: "Half is done".into(), usage: None };
	let given = worker.hand_off_run(&held, &to(&second.id), &key()).await?;
	ensure!(given.status == Status::Queued && given.handoffs == 1, "after the hand-off it is {given:?}");
	refused("going on", worker.heartbeat_run(&held, &Heartbeat::default()).await, E::StaleFence)?;
	office.desk.offer(&item, 2, 15).await?;
	let next = office.desk.client.as_agent(&second.id);
	let briefing = next.claim_work_item(id, &item.id, &claim(), &key()).await?;
	let note = briefing.earlier_runs.first().and_then(|run| run.note.as_deref());
	ensure!(note == Some("Half is done"), "the next briefing has the note {note:?}");
	let run = Held::from(&briefing);
	let over = next.hand_off_run(&run, &to(&office.agent.id), &key()).await;
	ensure!(over.as_ref().is_err_and(guild_client::Error::ends_run), "`run_ended` is missing");
	refused("one too many", over, E::LimitReached)?;
	let stopped = office.person().get_work_item(id, item.id.as_str()).await?;
	ensure!(matches!(stopped.waiting_for, Some(WaitFor::Decision { .. })), "it waits for {:?}", stopped.waiting_for);
	Ok(())
}

/// Work that requires an amount and would like to know a risk.
fn with_values(task: CreateWorkItem) -> anyhow::Result<CreateWorkItem> {
	let list = json!([
		{ "name": "amount", "type": "number", "required": true, "description": "In euros" },
		{ "name": "risk", "type": "choice", "choices": ["low", "high"] },
	]);
	Ok(CreateWorkItem { expected_values: serde_json::from_value(list)?, ..task })
}

/// Registers an agent whose runtime says that it returns values, or says nothing about it.
async fn hire(office: &Office, name: &str, returns_values: bool) -> anyhow::Result<Agent> {
	let desk = &office.desk;
	let supports = if returns_values { vec![EXPECTED_VALUES.to_owned()] } else { vec![] };
	let wanted = PutAgent { supports, ..agent_named(name, &office.kit.person.0) };
	Ok(desk.client.put_agent(&desk.workspace, &desk.runtime.id, name, &wanted).await?)
}

async fn a_result_has_the_values_that_work_requires(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let agent = hire(&office, "worker", true).await?;
	ensure!(agent.id == office.agent.id && agent.supports == [EXPECTED_VALUES], "it is {agent:?}");
	let worker = office.worker();
	let task = with_values(office.task())?;
	let (item, held) = office.start(&task).await?;
	ensure!(item.expected_values == task.expected_values, "it expects {:?}", item.expected_values);
	let with = |output: Option<Value>| {
		let result = Submission { summary: "Counted".into(), output };
		Submit { result, ..submit("Counted") }
	};
	let cases = [
		(None, vec!["amount"]),
		(Some(json!({ "values": { "amount": null } })), vec!["amount"]),
		(Some(json!({ "values": { "amount": "12", "risk": "none" } })), vec!["amount", "risk"]),
	];
	for (output, fields) in cases {
		let outcome = worker.submit_run(&held, &with(output.clone()), &key()).await;
		let Err(guild_client::Error::Refused(refusal)) = outcome else { bail!("{output:?} was not refused") };
		let named: Vec<_> = refusal.problem.errors.iter().map(|error| error.field.clone()).collect();
		let expected: Vec<_> = fields.iter().map(|name| format!("/result/output/values/{name}")).collect();
		ensure!(
			refusal.problem.code == E::InvalidRequest && named == expected,
			"{output:?} gives {:?}",
			refusal.problem
		);
		ensure!(!refusal.problem.run_ended, "{output:?} ended the run");
	}
	let beat = worker.heartbeat_run(&held, &Heartbeat::default()).await?;
	ensure!(beat.state == RunState::Active, "after the refusals the run is {:?}", beat.state);
	let output = json!({ "values": { "amount": 12.5 }, "more": true });
	let done = worker.submit_run(&held, &with(Some(output.clone())), &key()).await?;
	ensure!(done.status == Status::Completed, "the work item is {:?}", done.status);
	let kept = done.result.and_then(|result| result.output);
	ensure!(kept == Some(output), "the result has {kept:?}");
	Ok(())
}

async fn who_returns_text_only_gets_no_such_work(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let second = hire(&office, "second", true).await?;
	let to = |agent: &AgentId| Some(Assignee::Agent(agent.clone()));
	ensure!(office.agent.supports.is_empty(), "nobody said that it supports {:?}", office.agent.supports);
	let task = with_values(office.task())?;
	refused("work that requires a value", person.create_work_item(id, &task, &key()).await, E::InvalidRequest)?;
	let item = office.assign(&CreateWorkItem { assignee: to(&second.id), ..task.clone() }).await?;
	let given = Assign { assignee: to(&office.agent.id), note: String::new() };
	refused("giving it away", person.assign_work_item(id, &item.id, &given, &key()).await, E::InvalidRequest)?;
	let query = AgentQuery { may_start_for: Some(StartFor::WorkItem(item.id.clone())), ..Default::default() };
	for agent in person.list_agents(id, &query).await?.items {
		let may = agent.may_start.context("`may_start` is missing")?;
		let because_of_values = may.obstacles.contains(&StartObstacle::Values);
		ensure!(because_of_values == (agent.id == office.agent.id), "for {} it says {may:?}", agent.name);
		ensure!(!(because_of_values && may.allowed), "an agent without values may start: {may:?}");
	}

	// In an open department it is not a candidate.
	let wanted = CreateDepartment {
		name: "Accounts".into(),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(office.agent.id.clone()),
		members: vec![Party::Agent(second.id.clone())],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let department = Some(Assignee::from(person.create_department(id, &wanted, &key()).await?.id));
	let shared = office.assign(&CreateWorkItem { assignee: department, ..task.clone() }).await?;
	let candidates = |body: &EventBody| match body {
		EventBody::WorkItemOffered(offer) => Some(offer.candidates.clone()),
		_ => None,
	};
	let named = office.desk.event("the offer", shared.id.as_str(), 15, candidates).await?;
	ensure!(named == [Party::Agent(second.id.clone())], "the offer names {named:?}");
	let outcome = office.worker().claim_work_item(id, &shared.id, &claim(), &key()).await;
	refused("a claim by an agent without values", outcome, E::NotClaimable)?;

	// Without a required value everyone may do it, and a text is enough.
	let mut optional = CreateWorkItem { assignee: to(&office.agent.id), ..task };
	optional.expected_values.iter_mut().for_each(|value| value.required = false);
	let (_, held) = office.start(&optional).await?;
	let done = office.worker().submit_run(&held, &submit("Only a text"), &key()).await?;
	ensure!(done.status == Status::Completed, "the work item is {:?}", done.status);

	// A runtime that no longer says it does not keep work that waits.
	hire(&office, "second", false).await?;
	let back = person.get_work_item(id, item.id.as_str()).await?;
	ensure!(back.assignee.is_none(), "it still waits for {:?}", back.assignee);
	Ok(())
}

async fn who_only_gives_work_cannot_be_chosen(kit: Arc<Kit>) -> Outcome {
	let (office, _) = creating_office(&kit).await?;
	let (id, person, desk) = (&office.workspace.id, office.person(), &office.desk);
	let register = async |takes_work| {
		let wanted = PutAgent { takes_work, ..agent_named("giver", &kit.person.0) };
		desk.client.put_agent(id, &desk.runtime.id, "giver", &wanted).await
	};
	let giver = register(Some(false)).await?;
	ensure!(!giver.takes_work, "the agent is {giver:?}");
	let to_giver = CreateWorkItem { assignee: Some(Assignee::Agent(giver.id.clone())), ..office.task() };
	refused("work for it", person.create_work_item(id, &to_giver, &key()).await, E::InvalidRequest)?;
	let query = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
	let may = person.get_agent(id, &giver.id, &query).await?.may_start.context("`may_start` is missing")?;
	ensure!(!may.allowed && may.obstacles == [StartObstacle::TakesNoWork], "it says {may:?}");

	// It gives work and learns how that ends.
	let as_giver = desk.client.as_agent(&giver.id);
	let item = as_giver.create_work_item(id, &office.task(), &key()).await?;
	ensure!(item.created_by == Actor::Agent(giver.id.clone()), "it was created by {:?}", item.created_by);
	let question = CreateAsk {
		to: Party::Agent(giver.id.clone()),
		text: "Which one?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	refused("a question to it", person.create_ask(id, &item.id, &question, &key()).await, E::InvalidRequest)?;
	let worker = office.worker();
	let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(), &key()).await?);
	worker.submit_run(&held, &submit("Done"), &key()).await?;
	let status = as_giver.get_work_item(id, item.id.as_str()).await?.status;
	ensure!(status == Status::Completed, "for the one who gave it, the work is {status:?}");

	ensure!(register(None).await?.takes_work, "it does not take work again");
	office.assign(&to_giver).await?;
	Ok(())
}

async fn inbox_and_audit(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker, person) = (&office.workspace.id, office.worker(), office.person());
	let (item, held) = office.start(&office.task()).await?;
	// The person can be in many workspaces.
	let entries = async || {
		let mut query = InboxQuery { limit: Some(200), ..Default::default() };
		let mut here = vec![];
		loop {
			let page = person.list_inbox(&query).await?;
			here.extend(page.items.into_iter().filter(|entry| entry.workspace_id == *id));
			query.cursor = page.next_cursor;
			if query.cursor.is_none() {
				return anyhow::Ok(here);
			}
		}
	};
	let me = person.get_me().await?.memberships.into_iter().find(|there| there.workspace_id == *id);
	let me = me.context("the person is not a member")?.member_id;
	let wanted = CreateAsk {
		to: Party::Member(me.clone()),
		text: "Red or blue?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = worker.during(&held).create_ask(id, &item.id, &wanted, &key()).await?;
	let [entry] = &entries().await?[..] else { bail!("the question is not once in the inbox") };
	ensure!(
		(entry.reason, entry.state, entry.ask_id.as_ref()) == (InboxReason::Ask, InboxState::Unread, Some(&ask.id)),
		"the entry is {entry:?}"
	);
	let read = person.update_inbox_entry(&entry.id, InboxState::Read).await?;
	ensure!(read.state == InboxState::Read, "the entry is {read:?}");
	let theirs = kit.other_person.1.update_inbox_entry(&entry.id, InboxState::Archived).await;
	refused("another person's entry", theirs, E::NotFound)?;
	let answer = AnswerAsk { answer: Answer::Question { text: "Red".into(), note: None }, usage: None };
	person.answer_ask(id, &ask.id, &answer, &key()).await?;
	let note = CreateComment { text: "Red it is".into(), reply_to: None, mentions: vec![me], mentioned_agents: vec![] };
	let note = worker.during(&held).create_comment(id, &item.id, &note, &key()).await?;
	let [entry, _] = &entries().await?[..] else { bail!("the comment is not once in the inbox") };
	ensure!(
		(entry.reason, entry.comment_id.as_ref()) == (InboxReason::Mentioned, Some(&note.id)),
		"the entry for the comment {} is {entry:?}",
		note.id
	);
	person.watch_work_item(id, &item.id).await?;
	refused("an agent that watches", worker.watch_work_item(id, &item.id).await, E::Forbidden)?;
	worker.submit_run(&held, &submit("Done"), &key()).await?;
	let now: Vec<_> = entries().await?.into_iter().map(|entry| (entry.reason, entry.state)).collect();
	let expected = [
		(InboxReason::Finished, InboxState::Unread),
		(InboxReason::Mentioned, InboxState::Unread),
		(InboxReason::Ask, InboxState::Archived),
	];
	ensure!(now == expected, "the inbox is {now:?}");

	refused("an agent that reads the audit", worker.list_audit(id, &first_page()).await, E::Forbidden)?;
	let records = person.list_audit(id, &first_page()).await?.items;
	ensure!(!records.is_empty(), "there is no audit record");
	ensure!(records.is_sorted_by(|a, b| a.at >= b.at), "the newest record is not first");
	Ok(())
}

async fn reviews(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker) = (&office.workspace.id, office.worker());
	let second = office.desk.hire("second", &kit.person.0).await?;
	let by = |agent: &AgentId| ReviewPolicy::Reviewer { reviewer: Party::Agent(agent.clone()) };
	let own = CreateWorkItem { review: by(&office.agent.id), ..office.task() };
	let own = office.person().create_work_item(id, &own, &key()).await;
	refused("work for its own reviewer", own, E::NotIndependent)?;
	let (item, held) = office.start(&CreateWorkItem { review: by(&second.id), ..office.task() }).await?;
	let reviewer = office.desk.client.as_agent(&second.id);
	let open = async |round: u32| {
		let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
		let ask = office.person().list_asks(id, &query).await?.items.pop().context("nobody was asked to review")?;
		let AskBody::Review { round: is, .. } = ask.body else { bail!("the ask is {:?}", ask.body) };
		ensure!(is == round && ask.to == Party::Agent(second.id.clone()), "the ask is {ask:?}");
		anyhow::Ok(ask.id)
	};
	let given = worker.submit_run(&held, &submit("Done"), &key()).await?;
	ensure!(given.status == Status::InReview, "after the submit it is {:?}", given.status);
	let answer = |verdict, feedback: &str| AnswerAsk {
		answer: Answer::Review { verdict, feedback: feedback.into() },
		usage: None,
	};
	let (first, approve) = (open(1).await?, answer(Verdict::Approve, ""));
	refused("a review of one's own work", worker.answer_ask(id, &first, &approve, &key()).await, E::Forbidden)?;
	let silent = reviewer.answer_ask(id, &first, &answer(Verdict::RequestChanges, ""), &key()).await;
	refused("changes without feedback", silent, E::InvalidRequest)?;
	let more = answer(Verdict::RequestChanges, "Add a table");
	reviewer.answer_ask(id, &first, &more, &key()).await?;
	office.desk.offer(&item, 2, 15).await?;
	let briefing = worker.claim_work_item(id, &item.id, &claim(), &key()).await?;
	ensure!(briefing.asks.iter().any(|ask| ask.answer.as_ref() == Some(&more.answer)), "the feedback is missing");
	worker.submit_run(&Held::from(&briefing), &submit("Done again"), &key()).await?;
	reviewer.answer_ask(id, &open(2).await?, &approve, &key()).await?;
	let end = office.person().get_work_item(id, item.id.as_str()).await?;
	ensure!(end.status == Status::Completed, "after the approval it is {:?}", end.status);
	Ok(())
}

async fn a_leader_routes(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person, leader) = (&office.workspace.id, office.person(), office.worker());
	let second = office.desk.hire("second", &kit.person.0).await?;
	let wanted = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(office.agent.id.clone()),
		members: vec![Party::Agent(second.id.clone())],
		roles: vec![],
		routing: Routing::Leader,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let by_other = CreateDepartment { leader: Leader::Unknown, ..wanted.clone() };
	refused("a leader of a new kind", person.create_department(id, &by_other, &key()).await, E::InvalidRequest)?;
	let department = person.create_department(id, &wanted, &key()).await?;
	ensure!(department.leader.as_ref() == Some(&wanted.leader), "the leader is {:?}", department.leader);
	let to_other = UpdateDepartment { leader: Some(Leader::Unknown), ..Default::default() };
	let changed = person.update_department(id, &department.id, department.revision, &to_other, &key()).await;
	refused("a new leader of a new kind", changed, E::InvalidRequest)?;
	let task = CreateWorkItem {
		assignee: Some(Assignee::from(department.id.clone())),
		review: ReviewPolicy::Leader { role: None },
		..office.task()
	};
	let item = person.create_work_item(id, &task, &key()).await?;
	ensure!(item.holds == [Hold::Unrouted], "nobody chose a worker, and the holds are {:?}", item.holds);
	let open = async || {
		let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
		let ask = person.list_asks(id, &query).await?.items.pop().context("the leader was not asked")?;
		ensure!(ask.to == Party::Agent(office.agent.id.clone()), "someone else was asked: {ask:?}");
		anyhow::Ok(ask)
	};
	let name = |note: &str| AnswerAsk {
		answer: Answer::Routing { assignee: Assignee::Agent(second.id.clone()), note: note.into() },
		usage: None,
	};
	leader.answer_ask(id, &open().await?.id, &name("First"), &key()).await?;
	let worker = office.desk.client.as_agent(&second.id);
	let no = Decline { reason: "Too long".into() };
	let back = worker.decline_work_item(id, &item.id, &no, &key()).await?;
	ensure!(back.status == Status::Queued && back.returns == 1, "it did not go back: {back:?}");
	let ask = open().await?;
	let AskBody::Routing { declined_reason, .. } = &ask.body else { bail!("the ask is {:?}", ask.body) };
	ensure!(declined_reason.as_deref() == Some("Too long"), "the leader does not see why");
	leader.answer_ask(id, &ask.id, &name("Again"), &key()).await?;
	let held = Held::from(&worker.claim_work_item(id, &item.id, &claim(), &key()).await?);
	worker.submit_run(&held, &submit("Done"), &key()).await?;
	let ask = open().await?;
	ensure!(matches!(ask.body, AskBody::Review { .. }), "the leader does not review: {:?}", ask.body);
	let good = Answer::Review { verdict: Verdict::Approve, feedback: String::new() };
	leader.answer_ask(id, &ask.id, &AnswerAsk { answer: good, usage: None }, &key()).await?;
	let done = person.get_work_item(id, item.id.as_str()).await?;
	ensure!(done.status == Status::Completed, "after the review it is {:?}", done.status);
	Ok(())
}

async fn work_for_a_role_goes_to_whoever_has_it(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let [below, tester] = [
		office.desk.hire("below", &kit.person.0).await?, //
		office.desk.hire("tester", &kit.person.0).await?,
	];
	let is = |agent: &Agent| Party::Agent(agent.id.clone());
	let create = async |name: &str, leader: &Agent, member: &Agent, roles: Vec<DepartmentRole>| {
		let wanted = CreateDepartment {
			name: name.into(),
			description: String::new(),
			instructions: String::new(),
			leader: Leader::Agent(leader.id.clone()),
			members: vec![is(member)],
			roles,
			routing: Routing::Leader,
			max_concurrent_runs: None,
			limits: Limits::default(),
			external_id: None,
			extensions: Default::default(),
		};
		person.create_department(id, &wanted, &key()).await
	};
	let role = |members| DepartmentRole { name: "Tester".into(), description: "Tries it".into(), members };
	let main = create("Product", &office.agent, &below, vec![]).await?;
	let foreign = create("Quality", &below, &tester, vec![role(vec![is(&office.agent)])]).await;
	refused("a role for somebody of another department", foreign, E::InvalidRequest)?;
	let quality = create("Quality", &below, &tester, vec![role(vec![is(&tester)])]).await?;
	ensure!(quality.roles == [role(vec![is(&tester)])], "the roles are {:?}", quality.roles);

	let give = async |role: &str| {
		let to = Assignee::Department { id: main.id.clone(), role: Some(role.into()) };
		person.create_work_item(id, &CreateWorkItem { assignee: Some(to), ..office.task() }, &key()).await
	};
	refused("work for a role that nobody can have", give("Writer").await, E::InvalidRequest)?;
	let item = give("Tester").await?;
	let to = Assignee::Department { id: main.id.clone(), role: Some("Tester".into()) };
	ensure!(item.assignee.as_ref() == Some(&to), "the work is for {:?}", item.assignee);
	let worker = |agent: &Agent| office.desk.client.as_agent(&agent.id);
	for (who, agent) in [("the leader", &office.agent), ("the leader below", &below)] {
		let claimed = worker(agent).claim_work_item(id, &item.id, &claim(), &key()).await;
		ensure!(claimed.is_err(), "{who} got work for a role of somebody else");
	}
	let held = Held::from(&worker(&tester).claim_work_item(id, &item.id, &claim(), &key()).await?);
	worker(&tester).submit_run(&held, &submit("Tried"), &key()).await?;

	let nobody = UpdateDepartment { roles: Some(vec![role(vec![])]), ..Default::default() };
	person.update_department(id, &quality.id, quality.revision, &nobody, &key()).await?;
	let item = give("Tester").await?;
	ensure!(item.holds == [Hold::Unrouted], "nobody has the role, and the holds are {:?}", item.holds);
	let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
	let asks = person.list_asks(id, &query).await?.items;
	ensure!(asks.len() == 1 && asks[0].to == is(&office.agent), "the leader was not asked: {asks:?}");
	Ok(())
}

async fn nobody_checks_what_they_did(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let second = office.desk.hire("second", &kit.person.0).await?;
	let (item, held) = office.start(&office.task()).await?;
	office.worker().submit_run(&held, &submit("Built"), &key()).await?;
	let check = |agent: &Agent| CreateWorkItem {
		assignee: Some(Assignee::Agent(agent.id.clone())),
		checks_id: Some(item.id.clone()),
		..office.task()
	};
	let own = person.create_work_item(id, &check(&office.agent), &key()).await;
	refused("a check of the agent's own work", own, E::NotIndependent)?;
	let made = office.assign(&check(&second)).await?;
	ensure!(made.checks_id.as_ref() == Some(&item.id), "it checks {:?}", made.checks_id);
	let back = Assign { assignee: Some(Assignee::Agent(office.agent.id.clone())), note: String::new() };
	let back = person.assign_work_item(id, &made.id, &back, &key()).await;
	refused("the check given to whoever did the work", back, E::NotIndependent)?;
	let may = AgentQuery { may_start_for: Some(StartFor::WorkItem(made.id.clone())), ..Default::default() };
	let may = person.get_agent(id, &office.agent.id, &may).await?.may_start.context("it does not say who may")?;
	ensure!(
		!may.allowed && may.obstacles == [StartObstacle::WorkedOnIt],
		"what is in the way of the agent is {:?}",
		may.obstacles
	);
	office.desk.client.as_agent(&second.id).claim_work_item(id, &made.id, &claim(), &key()).await?;
	Ok(())
}

async fn whoever_has_the_role_reviews(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let [leader, tester] = [
		office.desk.hire("leader", &kit.person.0).await?, //
		office.desk.hire("tester", &kit.person.0).await?,
	];
	let is = |agent: &Agent| Party::Agent(agent.id.clone());
	let role = |members| DepartmentRole { name: "Tester".into(), description: "Tries it".into(), members };
	let wanted = CreateDepartment {
		name: "Product".into(),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(leader.id.clone()),
		members: vec![is(&tester)],
		roles: vec![role(vec![is(&tester)])],
		routing: Routing::Leader,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let department = person.create_department(id, &wanted, &key()).await?;
	let by = |role: &str| ReviewPolicy::Leader { role: Some(role.into()) };
	let task = |review| CreateWorkItem { department_id: Some(department.id.clone()), review, ..office.task() };
	let unknown = person.create_work_item(id, &task(by("Writer")), &key()).await;
	refused("a review by a role that nobody can have", unknown, E::InvalidRequest)?;
	let asked = async || {
		let (item, held) = office.start(&task(by("Tester"))).await?;
		ensure!(item.review == by("Tester"), "the review is {:?}", item.review);
		office.worker().submit_run(&held, &submit("Built"), &key()).await?;
		let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
		person.list_asks(id, &query).await?.items.pop().context("nobody was asked for the review")
	};
	let ask = asked().await?;
	ensure!(ask.to == is(&tester), "somebody without the role was asked: {ask:?}");
	let good = Answer::Review { verdict: Verdict::Approve, feedback: String::new() };
	let tester = office.desk.client.as_agent(&tester.id);
	tester.answer_ask(id, &ask.id, &AnswerAsk { answer: good, usage: None }, &key()).await?;
	let item = ask.work_item_id.context("the ask names no work item")?;
	let done = person.get_work_item(id, item.as_str()).await?;
	ensure!(done.status == Status::Completed, "after the review it is {:?}", done.status);

	let nobody = UpdateDepartment { roles: Some(vec![role(vec![])]), ..Default::default() };
	person.update_department(id, &department.id, department.revision, &nobody, &key()).await?;
	let ask = asked().await?;
	ensure!(ask.to == is(&leader), "nobody has the role, and the leader was not asked: {ask:?}");
	Ok(())
}

async fn a_coordinator_routes_and_reads(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person, coordinator) = (&office.workspace.id, office.person(), office.worker());
	let second = office.desk.hire("second", &kit.person.0).await?;
	let task = CreateWorkItem { assignee: Some(Assignee::Agent(second.id.clone())), ..office.task() };
	let foreign = person.create_work_item(id, &task, &key()).await?;
	let appoint = |agent: Option<&Agent>, reads_all| UpdateWorkspace {
		coordinator: Some(agent.map(|agent| agent.id.clone())),
		coordinator_reads_all: reads_all,
		..Default::default()
	};
	let revision = office.workspace.revision;
	let silent = person.update_workspace(id, revision, &appoint(Some(&office.agent), false), &key()).await;
	refused("a coordinator without the acknowledgement", silent, E::InvalidRequest)?;
	let now = person.update_workspace(id, revision, &appoint(Some(&office.agent), true), &key()).await?;
	ensure!(now.coordinator.as_ref() == Some(&office.agent.id), "the coordinator is {:?}", now.coordinator);
	coordinator.get_work_item(id, foreign.id.as_str()).await.context("the coordinator cannot read all work")?;

	let wanted = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(second.id.clone()),
		members: vec![Party::Agent(second.id.clone())],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let department = person.create_department(id, &wanted, &key()).await?;
	let item = person.create_work_item(id, &CreateWorkItem { assignee: None, ..office.task() }, &key()).await?;
	let query = AskQuery { work_item_id: Some(item.id.clone()), state: Some(AskState::Open), ..Default::default() };
	let ask = person.list_asks(id, &query).await?.items.pop().context("the coordinator was not asked")?;
	ensure!(ask.to == Party::Agent(office.agent.id.clone()), "someone else was asked: {ask:?}");
	let to = Answer::Routing { assignee: Assignee::from(department.id.clone()), note: String::new() };
	coordinator.answer_ask(id, &ask.id, &AnswerAsk { answer: to, usage: None }, &key()).await?;
	let item = person.get_work_item(id, item.id.as_str()).await?;
	ensure!(item.department_id == Some(department.id), "the work is in {:?}", item.department_id);
	office.desk.client.as_agent(&second.id).claim_work_item(id, &item.id, &claim(), &key()).await?;

	let mine = Extensions([("example.com/question".to_owned(), json!(key()))].into());
	let ask = person
		.ask_coordinator(id, &AskCoordinator { text: "How is it going?".into(), extensions: mine.clone() }, &key())
		.await?;
	ensure!(ask.to == Party::Agent(office.agent.id.clone()), "someone else was asked: {ask:?}");
	ensure!(ask.extensions == mine, "the question has the `extensions` {:?}", ask.extensions);
	ensure!(ask.work_item_id.is_none(), "a question about everything names a work item: {ask:?}");
	let old = AskQuery { state: Some(AskState::Open), ..Default::default() };
	let listed = person.list_asks(id, &old).await?.items;
	ensure!(listed.iter().all(|found| found.id != ask.id), "a list without `to_coordinator` has the question");
	let listed = coordinator.list_asks(id, &AskQuery { to_coordinator: true, ..old }).await?.items;
	ensure!(listed.iter().any(|found| found.id == ask.id), "the coordinator cannot find the question");
	let answer = AnswerAsk { answer: Answer::Question { text: "All is well".into(), note: None }, usage: None };
	let done = coordinator.answer_ask(id, &ask.id, &answer, &key()).await?;
	ensure!(done.state == AskState::Answered, "after the answer it is {:?}", done.state);

	person.update_workspace(id, now.revision, &appoint(None, false), &key()).await?;
	let after = coordinator.get_work_item(id, foreign.id.as_str()).await;
	refused("a read by a former coordinator", after, E::NotFound)
}

async fn an_agent_passes_an_ask_on(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let expert = office.desk.hire("expert", &kit.person.0).await?;
	let (item, held) = office.start(&office.task()).await?;
	let (worker, helper) = (office.worker(), office.desk.client.as_agent(&expert.id));
	let wanted = CreateAsk {
		to: Party::Agent(expert.id.clone()),
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = worker.during(&held).create_ask(id, &item.id, &wanted, &key()).await?;
	let usage = Usage { input_tokens: 5, ..Default::default() };
	let note = "Only a person knows the colour of the brand.".to_owned();
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: Some(note.clone()), usage: Some(usage) };
	let stale = helper.pass_ask(id, &ask.id, Revision(ask.revision.0 + 1), &pass, &key()).await;
	refused("a pass for another revision", stale, E::RevisionMismatch)?;
	let foreign = worker.pass_ask(id, &ask.id, ask.revision, &pass, &key()).await;
	refused("a pass by whoever asked", foreign, E::Forbidden)?;
	let once = key();
	let passed = helper.pass_ask(id, &ask.id, ask.revision, &pass, &once).await?;
	ensure!(passed.to == Party::Member(office.workspace.escalation_contact.clone()), "it went to {:?}", passed.to);
	ensure!(passed.escalated_from == Some(ask.to), "it came from {:?}", passed.escalated_from);
	ensure!(passed.state == AskState::Open, "an ask that a person has now is {:?}", passed.state);
	ensure!(passed.pass_reason == Some(PassReason::NeedsPerson), "the reason is {:?}", passed.pass_reason);
	ensure!(passed.pass_note == Some(note), "the note is {:?}", passed.pass_note);
	let again = helper.pass_ask(id, &ask.id, ask.revision, &pass, &once).await?;
	ensure!(again == passed, "a repeat gets another answer: {again:?}");
	let seen = worker.get_ask(id, &ask.id).await?;
	ensure!(seen == passed, "whoever asked reads {seen:?}");
	let used = person.get_work_item(id, item.id.as_str()).await?.usage.input_tokens;
	ensure!(used == 5, "the work item has {used} input tokens after one pass with 5");
	let told = |body: &EventBody| match body {
		EventBody::AskEscalated(told) if told.id == ask.id => Some(told.pass_reason),
		_ => None,
	};
	let reason = office.desk.event("the pass", item.id.as_str(), 15, told).await?;
	ensure!(reason == Some(PassReason::NeedsPerson), "the event says {reason:?}");
	let answer = AnswerAsk { answer: Answer::Question { text: "Blue".into(), note: None }, usage: None };
	refused("an answer after the pass", helper.answer_ask(id, &ask.id, &answer, &key()).await, E::Forbidden)?;
	person.answer_ask(id, &ask.id, &answer, &key()).await?;
	Ok(())
}

async fn a_lead_hears_a_question_to_a_person_first(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let (subject, second) = (&kit.other_person.0.subject, &kit.other_person.1);
	let member = person.put_member(id, subject, &PutMember::new("Second", Role::Member)).await?.id;
	let them = Party::Member(member.clone());
	let lead = office.desk.hire("lead", &kit.person.0).await?;
	let now = person.get_workspace(id).await?;
	ensure!(now.questions_to_people == QuestionsToPeople::Direct, "it begins with {:?}", now.questions_to_people);
	let wanted = UpdateWorkspace {
		coordinator: Some(Some(lead.id.clone())),
		coordinator_reads_all: true,
		questions_to_people: Some(QuestionsToPeople::ThroughLead),
		..Default::default()
	};
	let set = person.update_workspace(id, now.revision, &wanted, &key()).await?;
	ensure!(set.questions_to_people == QuestionsToPeople::ThroughLead, "it has {:?} now", set.questions_to_people);

	let (item, held) = office.start(&office.task()).await?;
	let holding = office.worker().during(&held);
	let question = |to: &Party| CreateAsk {
		to: to.clone(),
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let giver = Party::Member(office.workspace.escalation_contact.clone());
	let straight = holding.create_ask(id, &item.id, &question(&giver), &key()).await?;
	ensure!(straight.to == giver, "a question to whoever gave the agent this work went to {:?}", straight.to);
	ensure!(straight.meant_for.is_none(), "it is meant for {:?} too", straight.meant_for);

	let ask = holding.create_ask(id, &item.id, &question(&them), &key()).await?;
	ensure!(ask.to == Party::Agent(lead.id.clone()), "a question to somebody else went to {:?}", ask.to);
	ensure!(ask.meant_for.as_ref() == Some(&member), "it is meant for {:?}", ask.meant_for);
	ensure!(ask.escalates_at.is_some(), "the lead has it without an end");
	let answer = AnswerAsk { answer: Answer::Question { text: "Blue".into(), note: None }, usage: None };
	refused("an answer before it came", second.answer_ask(id, &ask.id, &answer, &key()).await, E::Forbidden)?;
	let pass = PassAsk { reason: PassReason::NeedsPerson, note: Some("I would take blue.".into()), usage: None };
	let leading = office.desk.client.as_agent(&lead.id);
	let passed = leading.pass_ask(id, &ask.id, ask.revision, &pass, &key()).await?;
	ensure!(passed.to == them, "the lead passed it on to {:?}", passed.to);
	ensure!(passed.meant_for == Some(member), "it is then meant for {:?}", passed.meant_for);
	ensure!(passed.escalated_from == Some(ask.to), "it came from {:?}", passed.escalated_from);
	let done = second.answer_ask(id, &ask.id, &answer, &key()).await?;
	ensure!(done.state == AskState::Answered, "after the answer it is {:?}", done.state);
	Ok(())
}

async fn an_agent_that_is_off_is_asked_nothing(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let expert = office.desk.hire("expert", &kit.person.0).await?;
	let (item, held) = office.start(&office.task()).await?;
	let (holding, helper) = (office.worker().during(&held), office.desk.client.as_agent(&expert.id));
	let wanted = CreateAsk {
		to: Party::Agent(expert.id.clone()),
		text: "Which colour?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let ask = holding.create_ask(id, &item.id, &wanted, &key()).await?;
	let unread = holding.create_ask(id, &item.id, &wanted, &key()).await?;
	let off = person.update_agent(id, &expert.id, expert.revision, &UpdateAgent { enabled: false }, &key()).await?;

	// Work waits for it, and a question does not.
	let new = holding.create_ask(id, &item.id, &wanted, &key()).await;
	let state = match &new {
		Err(guild_client::Error::Refused(refusal)) => refusal.problem.conflict.clone().and_then(|c| c.status),
		_ => None,
	};
	ensure!(state.as_deref() == Some("paused"), "the refusal says {state:?}");
	refused("a question to an agent that is switched off", new, E::InvalidState)?;
	let task = CreateWorkItem { assignee: Some(Assignee::Agent(expert.id.clone())), ..office.task() };
	let waits = person.create_work_item(id, &task, &key()).await?;
	ensure!(waits.holds == [Hold::Capacity], "work for it has the holds {:?}", waits.holds);

	let contact = Party::Member(office.workspace.escalation_contact.clone());
	for open in [&ask, &unread] {
		let moved = helper.get_ask(id, &open.id).await?;
		ensure!(moved.to == contact && moved.escalated_from == Some(open.to.clone()), "it is put to {:?}", moved.to);
		ensure!(moved.pass_reason == Some(PassReason::AgentStopped), "the reason is {:?}", moved.pass_reason);
	}
	let told = |body: &EventBody| match body {
		EventBody::AskEscalated(told) if told.id == ask.id => Some(told.pass_reason),
		_ => None,
	};
	let reason = office.desk.event("the move of the question", item.id.as_str(), 15, told).await?;
	ensure!(reason == Some(PassReason::AgentStopped), "the event says {reason:?}");

	// It finishes what it had begun, and begins nothing.
	let answer = AnswerAsk { answer: Answer::Question { text: "Blue".into(), note: None }, usage: None };
	refused("an answer without a revision", helper.answer_ask(id, &ask.id, &answer, &key()).await, E::Forbidden)?;
	let now = Revision(unread.revision.0 + 1);
	let late = helper.answer_ask_at(id, &unread.id, now, &answer, &key()).await;
	refused("an answer that it began while it was off", late, E::Forbidden)?;
	let answered = helper.answer_ask_at(id, &ask.id, ask.revision, &answer, &key()).await?;
	ensure!(answered.state == AskState::Answered, "the ask is {:?}", answered.state);
	ensure!(answered.answered_by == Some(ask.to.clone()), "it was answered by {:?}", answered.answered_by);

	person.update_agent(id, &expert.id, off.revision, &UpdateAgent { enabled: true }, &key()).await?;
	let still = person.get_ask(id, &unread.id).await?;
	ensure!(still.to == contact, "the question went back to {:?}", still.to);
	let open = holding.create_ask(id, &item.id, &wanted, &key()).await?;
	office.desk.client.archive_agent(id, &expert.runtime_id, &expert.external_id).await?;
	let moved = person.get_ask(id, &open.id).await?;
	ensure!(moved.pass_reason == Some(PassReason::Gone), "the reason is {:?} for an archived agent", moved.pass_reason);
	Ok(())
}

async fn an_old_answer_does_not_count(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person, first) = (&office.workspace.id, office.person(), office.worker());
	let second = office.desk.hire("second", &kit.person.0).await?;
	let appoint = async |agent: &Agent| {
		let revision = person.get_workspace(id).await?.revision;
		let wanted = UpdateWorkspace {
			coordinator: Some(Some(agent.id.clone())),
			coordinator_reads_all: true,
			..Default::default()
		};
		person.update_workspace(id, revision, &wanted, &key()).await
	};
	appoint(&office.agent).await?;
	let ask = person
		.ask_coordinator(
			id,
			&AskCoordinator { text: "How is it going?".into(), extensions: Default::default() },
			&key(),
		)
		.await?;
	appoint(&second).await?;
	appoint(&office.agent).await?;
	let now = first.get_ask(id, &ask.id).await?;
	ensure!(now.to == ask.to && now.revision > ask.revision, "it did not go away and come back: {now:?}");
	let answer = |text: &str| AnswerAsk { answer: Answer::Question { text: text.into(), note: None }, usage: None };
	let old = first.answer_ask_at(id, &ask.id, ask.revision, &answer("Old"), &key()).await;
	refused("an answer to an earlier revision", old, E::RevisionMismatch)?;
	let done = first.answer_ask_at(id, &ask.id, now.revision, &answer("New"), &key()).await?;
	ensure!(done.answer == Some(answer("New").answer), "the answer is {:?}", done.answer);
	Ok(())
}

async fn a_map_can_be_drawn(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let second = office.desk.hire("second", &kit.person.0).await?;
	let wanted = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: String::new(),
		leader: Leader::Agent(office.agent.id.clone()),
		members: vec![Party::Agent(second.id.clone())],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: None,
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let department = person.create_department(id, &wanted, &key()).await?;
	let root = person.create_work_item(id, &office.task(), &key()).await?;
	let held = Held::from(&office.worker().claim_work_item(id, &root.id, &claim(), &key()).await?);
	let part = CreateWorkItem {
		parent_id: Some(root.id.clone()),
		assignee: Some(Assignee::Agent(second.id.clone())),
		..office.task()
	};
	let part = office.worker().during(&held).create_work_item(id, &part, &key()).await?;

	let (mut departments, mut agents, mut cursor) = (vec![], vec![], None);
	loop {
		let page = person.get_team(id, &AgentQuery { limit: Some(1), cursor, ..Default::default() }).await?;
		ensure!(page.departments.is_empty() || agents.is_empty(), "a department comes after an agent");
		departments.extend(page.departments);
		agents.extend(page.agents);
		cursor = page.next_cursor;
		if cursor.is_none() {
			break;
		}
	}
	let found = departments.iter().find(|found| found.id == department.id).context("the department is missing")?;
	ensure!(found.leader.as_ref() == Some(&office.agent.id) && !found.person, "the department is {found:?}");
	ensure!(found.led_by == department.leader, "`led_by` differs from `getDepartment`: {found:?}");
	let worker = agents.iter().find(|found| found.id == office.agent.id).context("the agent is missing")?;
	let chat = (&worker.runtime_id, &worker.external_id);
	ensure!(chat == (&office.agent.runtime_id, &office.agent.external_id), "nobody could open a chat: {worker:?}");
	let works = worker.works_on.iter().flatten().any(|work| work.work_item_id == root.id);
	ensure!(works, "it does not say what the agent works on: {worker:?}");

	let tree = person.get_work_tree(id, &part.key, &PageQuery::default()).await?;
	let ids: Vec<_> = tree.items.iter().map(|item| &item.id).collect();
	ensure!(tree.root_id == root.id && ids == [&root.id, &part.id], "the tree has {ids:?}");
	let run = tree.items[0].last_run.as_ref().context("the holder is missing")?;
	ensure!(run.holder == Party::Agent(office.agent.id.clone()), "the holder is {:?}", run.holder);
	ensure!(tree.agents.iter().any(|agent| agent.id == second.id), "the assignee of the part is not in `agents`");

	let after = CreateWorkItem { blocked_by: vec![part.id.clone()], ..office.task() };
	let after = person.create_work_item(id, &after, &key()).await?;
	let other = office.desk.client.as_agent(&second.id);
	for over in [false, true] {
		if over {
			let run = Held::from(&other.claim_work_item(id, &part.id, &claim(), &key()).await?);
			other.submit_run(&run, &submit("Done"), &key()).await?;
		}
		let tree = person.get_work_tree(id, &root.key, &PageQuery::default()).await?;
		let closed: Vec<_> = tree.items.iter().map(|item| item.closed).collect();
		ensure!(closed == [false, over], "over is {over}, and `closed` of the root and its part is {closed:?}");
		let tree = person.get_work_tree(id, &after.key, &PageQuery::default()).await?;
		let blocker = tree.outside.first().context("the blocker is missing")?;
		ensure!(blocker.id == part.id && blocker.closed == over, "over is {over}, and the blocker is {blocker:?}");
	}
	office.worker().submit_run(&held, &submit("Done"), &key()).await?;
	let briefing = office.worker().claim_work_item(id, &after.id, &claim(), &key()).await?;
	let closed: Vec<_> = briefing.related.iter().map(|other| (&other.work_item_id, other.closed)).collect();
	ensure!(closed == [(&part.id, true)], "the briefing does not say that the blocker is over: {closed:?}");
	Ok(())
}

async fn a_workspace_changes(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let one = Limits { max_runs_per_period: Some(1), ..Default::default() };
	let change = |ceilings| {
		let limits = UpdateWorkspaceLimits { ceilings, ..Default::default() };
		UpdateWorkspace { limits: Some(limits), ..Default::default() }
	};
	let one = change(UpdateLimits::from(one));
	let by_agent = office.worker().update_workspace(id, office.workspace.revision, &one, &key()).await;
	refused("a change of limits by an agent", by_agent, E::PersonRequired)?;
	let changed = person.update_workspace(id, office.workspace.revision, &one, &key()).await?;
	ensure!(changed.revision > office.workspace.revision, "the revision stays");
	let stale = person.update_workspace(id, office.workspace.revision, &one, &key()).await;
	refused("a change to an old revision", stale, E::RevisionMismatch)?;
	let first = person.create_work_item(id, &office.task(), &key()).await?;
	let second = person.create_work_item(id, &office.task(), &key()).await?;
	let briefing = office.worker().claim_work_item(id, &first.id, &claim(), &key()).await?;
	office.worker().release_run(&Held::from(&briefing), &release(None), &key()).await?;
	let over = office.worker().claim_work_item(id, &second.id, &claim(), &key()).await;
	let conflict = conflict("a claim over the limit", over, E::NotClaimable)?;
	ensure!(conflict.holds == [Hold::Limit], "a claim over the limit is refused with {conflict:?}");
	let use_now = person.get_period_use(id, &PeriodUseQuery::default()).await?;
	let runs = use_now.limits.iter().find(|limit| limit.reason == StopReason::RunsPerPeriod);
	let runs = runs.context("the limit on runs is missing")?;
	ensure!((runs.limit, runs.used, runs.used_up) == (1, Some(1), true), "the limit on runs says {runs:?}");
	ensure!(use_now.used_up && use_now.resets_at.is_some(), "nobody knows how long it takes: {use_now:?}");
	// A day more on each side, for a check that runs at midnight.
	let day = jiff::tz::TimeZone::UTC.to_datetime(first.created_at.0).date();
	let (from, to) = (Date(day.yesterday()?), Date(day.tomorrow()?));
	let by_agent = UsageQuery { by: UsageBy::Agent, from, to, id: None, limit: None, cursor: None };
	let rows = person.get_usage(id, &by_agent).await?.items;
	ensure!(rows.len() == 1 && rows[0].id == office.agent.id.as_str(), "the agents that used something are {rows:?}");
	ensure!((rows[0].runs, rows[0].runs_of_unknown_cost) == (1, 1), "one run that said nothing is {:?}", rows[0]);
	for (item, unknown) in [(&first, 1), (&second, 0)] {
		let usage = person.get_work_item(id, item.id.as_str()).await?.usage;
		ensure!(usage.runs_of_unknown_cost == Some(unknown), "{unknown} runs that said nothing are {usage:?}");
	}
	let more = change(UpdateLimits { max_runs_per_period: Some(None), ..Default::default() });
	person.update_workspace(id, changed.revision, &more, &key()).await?;
	for _ in 0..60 {
		if person.get_work_item(id, second.id.as_str()).await?.holds.is_empty() {
			break;
		}
		tokio::time::sleep(Duration::from_millis(500)).await;
	}
	let held = person.get_work_item(id, second.id.as_str()).await?.holds;
	ensure!(held.is_empty(), "the holds are {held:?} 30 seconds after the limit rose");
	office.worker().claim_work_item(id, &second.id, &claim(), &key()).await?;
	Ok(())
}

async fn a_patch_changes_the_keys_it_names(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let sent = |body: Value| serde_json::from_value::<UpdateWorkspace>(body);
	let both = sent(json!({
		"limits": { "max_depth": 2, "max_children": 3 },
		"extensions": { "a.example.com/x": { "n": 1 }, "b.example.com/x": 2 },
	}))?;
	let first = person.update_workspace(id, office.workspace.revision, &both, &key()).await?;
	let other = sent(json!({
		"limits": { "max_children": null, "period_seconds": 3600 },
		"extensions": { "a.example.com/x": null, "c.example.com/x": 3 },
	}))?;
	let now = person.update_workspace(id, first.revision, &other, &key()).await?;
	let limits = json!({ "max_depth": 2, "period_seconds": 3600 });
	ensure!(json!(now.limits) == limits, "the limits of the workspace are {}", json!(now.limits));
	let extensions = json!({ "b.example.com/x": 2, "c.example.com/x": 3 });
	ensure!(json!(now.extensions) == extensions, "the extensions of the workspace are {}", json!(now.extensions));

	let item = person.create_work_item(id, &office.task(), &key()).await?;
	let sent = |body: Value| serde_json::from_value::<UpdateWorkItem>(body);
	let both =
		sent(json!({ "limits": { "max_depth": 1, "max_attempts": 2 }, "extensions": { "a.example.com/x": 1 } }))?;
	let item = person.update_work_item(id, &item.id, item.revision, &both, &key()).await?;
	let other = sent(json!({ "limits": { "max_attempts": null }, "extensions": { "b.example.com/x": 2 } }))?;
	let now = person.update_work_item(id, &item.id, item.revision, &other, &key()).await?;
	ensure!(json!(now.limits) == json!({ "max_depth": 1 }), "the limits of the work are {}", json!(now.limits));
	let extensions = json!({ "a.example.com/x": 1, "b.example.com/x": 2 });
	ensure!(json!(now.extensions) == extensions, "the extensions of the work are {}", json!(now.extensions));
	Ok(())
}

async fn who_stops_watching_hears_no_more(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, worker, bob) = (&office.workspace.id, office.worker(), &kit.other_person);
	let viewer = PutMember::new("Second", Role::Viewer);
	office.person().put_member(id, &bob.0.subject, &viewer).await?;
	let mut items = vec![];
	for _ in 0..2 {
		let (item, held) = office.start(&office.task()).await?;
		bob.1.watch_work_item(id, &item.id).await?;
		if items.is_empty() {
			for _ in 0..2 {
				bob.1.unwatch_work_item(id, &item.id).await?;
			}
		}
		worker.submit_run(&held, &submit("Done"), &key()).await?;
		items.push(item);
	}
	let mut query = InboxQuery { limit: Some(200), ..Default::default() };
	let mut here = vec![];
	loop {
		let page = bob.1.list_inbox(&query).await?;
		here.extend(page.items.into_iter().filter(|entry| entry.workspace_id == *id));
		query.cursor = page.next_cursor;
		if query.cursor.is_none() {
			break;
		}
	}
	let [entry] = &here[..] else { bail!("there must be one entry, for the item that is still watched: {here:?}") };
	ensure!(
		entry.reason == InboxReason::Finished && entry.work_item_id.as_ref() == Some(&items[1].id),
		"it is {entry:?}"
	);
	Ok(())
}

async fn departments_and_projects(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let second = office.desk.hire("second", &kit.person.0).await?;
	let shared = ResourceRef {
		kind: "document".into(),
		uri: "https://example.com/shared".into(),
		name: "Shared".into(),
		version: None,
	};
	let wanted = CreateProject {
		name: "Launch".into(),
		description: String::new(),
		lead: None,
		resources: vec![shared.clone()],
		extensions: Default::default(),
	};
	let project = person.create_project(id, &wanted, &key()).await?;
	refused("a second project of that name", person.create_project(id, &wanted, &key()).await, E::AlreadyExists)?;
	let wanted = CreateDepartment {
		name: "Research".into(),
		description: String::new(),
		instructions: "Cite every source".into(),
		leader: Leader::Agent(office.agent.id.clone()),
		members: vec![Party::Agent(second.id.clone())],
		roles: vec![],
		routing: Routing::Open,
		max_concurrent_runs: Some(1),
		limits: Limits::default(),
		external_id: None,
		extensions: Default::default(),
	};
	let by_agent = office.worker().create_department(id, &wanted, &key()).await;
	refused("a department by an agent", by_agent, E::PersonRequired)?;
	let department = person.create_department(id, &wanted, &key()).await?;
	ensure!(department.members.len() == 2, "the leader is not a member: {department:?}");
	ensure!(person.get_department(id, &department.id).await? == department, "it reads differently");
	let all = person.list_departments(id, &ExternalIdQuery::default()).await?.items;
	ensure!(all == [department.clone()], "the departments are {all:?}");
	let task = CreateWorkItem {
		assignee: Some(Assignee::from(department.id.clone())),
		project_id: Some(project.id.clone()),
		..office.task()
	};
	let item = person.create_work_item(id, &task, &key()).await?;
	let waiting = person.create_work_item(id, &task, &key()).await?;
	ensure!(item.department_id.as_ref() == Some(&department.id), "it is not in its department");
	let other = office.desk.client.as_agent(&second.id);
	let briefing = other.claim_work_item(id, &item.id, &claim(), &key()).await?;
	refused("a second claim", office.worker().claim_work_item(id, &item.id, &claim(), &key()).await, E::NotClaimable)?;
	ensure!(briefing.department.is_some_and(|d| d.instructions == "Cite every source"), "no instructions");
	ensure!(briefing.inherited_resources == [shared], "the resources of the project are missing");
	let held = person.get_work_item(id, waiting.id.as_str()).await?;
	ensure!(held.holds == [Hold::Capacity], "a full department offers more work: {:?}", held.holds);
	let archive = UpdateDepartment { state: Some(Lifecycle::Archived), ..Default::default() };
	let stale = person.update_department(id, &department.id, Revision(99), &archive, &key()).await;
	refused("a change to an old revision", stale, E::RevisionMismatch)?;
	person.update_department(id, &department.id, department.revision, &archive, &key()).await?;
	refused("work for an archived department", person.create_work_item(id, &task, &key()).await, E::InvalidRequest)?;
	let stopped = person.get_work_item(id, waiting.id.as_str()).await?;
	ensure!(
		matches!(stopped.waiting_for, Some(WaitFor::Decision { .. })),
		"nobody is asked: {:?}",
		stopped.waiting_for
	);
	Ok(())
}

async fn a_link_lets_a_person_join(kit: Arc<Kit>) -> Outcome {
	let (alice, bob) = (&kit.person.1, &kit.other_person.1);
	let id = &alice.create_workspace(&kit.new_workspace(), &key()).await?.id;
	let wanted = CreateInvitation { role: Role::Member };
	let link = alice.create_invitation(id, &wanted, &key()).await?;
	let token = InvitationToken { token: link.token.clone() };
	let open = alice.list_invitations(id, &first_page()).await?.items;
	ensure!(open == [link.invitation.clone()], "the open invitations are {open:?}");
	let seen = bob.preview_invitation(id, &link.invitation.id, &token).await?;
	ensure!((seen.role, seen.current_role) == (Role::Member, None), "the preview says {seen:?}");
	refused("a look before joining", bob.get_workspace(id).await, E::NotFound)?;
	let member = bob.accept_invitation(id, &link.invitation.id, &token, &key()).await?;
	ensure!(member.subject == kit.other_person.0.subject && member.active, "the new member is {member:?}");
	bob.get_workspace(id).await?;
	let again = bob.accept_invitation(id, &link.invitation.id, &token, &key()).await;
	refused("a used link", again, E::NotFound)?;

	let link = alice.create_invitation(id, &wanted, &key()).await?;
	alice.revoke_invitation(id, &link.invitation.id).await?;
	let token = InvitationToken { token: link.token };
	refused("a link that was withdrawn", bob.preview_invitation(id, &link.invitation.id, &token).await, E::NotFound)?;
	refused("a link from a member", bob.create_invitation(id, &wanted, &key()).await, E::Forbidden)?;
	Ok(())
}

async fn a_new_owner_agrees_to_pay(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let desk = kit.public_desk(&office.workspace, &kit.other_runtime).await?;
	let outcome = the_workspace_goes_on(&office, &desk).await;
	// One of them can do it, however far that came.
	for (_, person) in [&kit.person, &kit.other_person] {
		person.remove_connection(&office.workspace.id, &desk.runtime.id).await.ok();
	}
	let end = UpdateRuntime { state: Some(Lifecycle::Archived), ..Default::default() };
	kit.administrator()?.update_runtime(&desk.runtime.id, desk.runtime.revision, &end, &key()).await?;
	outcome
}

async fn the_workspace_goes_on(office: &Office, desk: &Desk) -> Outcome {
	let (kit, id) = (&office.kit, &office.workspace.id);
	let (alice, bob) = (&kit.person, &kit.other_person);
	alice.1.put_member(id, &bob.0.subject, &PutMember::new("Second", Role::Owner)).await?;
	let of_all = PutAgent { owner: NewAgentOwner::Workspace, ..agent_named("house", &alice.0) };
	let house = desk.client.put_agent(id, &desk.runtime.id, "house", &of_all).await?;
	let as_house = desk.client.as_agent(&house.id);
	let item = office.assign(&task(Some(Assignee::Agent(house.id.clone())))).await?;
	desk.offer(&item, 1, 15).await?;
	let held = Held::from(&as_house.claim_work_item(id, &item.id, &claim(), &key()).await?);

	let nobody = alice.1.replace_owner(id, &alice.0.subject, "nobody").await;
	refused("a new owner who is not there", nobody, E::InvalidRequest)?;
	alice.1.put_member(id, &alice.0.subject, &PutMember::new("First", Role::Member)).await?;
	let owner = alice.1.get_workspace(id).await?.owner;
	ensure!(owner == Owner::Person(bob.0.subject.clone()), "it belongs to {owner:?}");
	let off = |body: &EventBody| match body {
		EventBody::AgentUpdated(it) => it.change.fields.iter().any(|field| field == "switched_off").then_some(()),
		_ => None,
	};
	desk.event("the agent of the workspace is switched off", house.id.as_str(), 15, off).await?;
	let now = alice.1.get_agent(id, &house.id, &Default::default()).await?;
	let reason = now.switched_off.as_ref().map(|off| off.reason);
	ensure!(!now.enabled && reason == Some(OffReason::NewOwner), "the agent of the workspace is {now:?}");
	let own = alice.1.get_agent(id, &office.agent.id, &Default::default()).await?;
	ensure!(own.enabled && own.switched_off.is_none(), "the agent of a person is {own:?}");
	refused("a run from before", as_house.heartbeat_run(&held, &Heartbeat::default()).await, E::StaleFence)?;
	let waits = bob.1.get_work_item(id, item.id.as_str()).await?;
	let counted = (waits.status, waits.attempts, waits.holds.contains(&Hold::Capacity));
	ensure!(counted == (Status::Queued, 0, true), "its work is {waits:?}");

	let now = desk.client.put_agent(id, &desk.runtime.id, "house", &of_all).await?;
	ensure!(!now.enabled, "its runtime switched it on");
	let on = UpdateAgent { enabled: true };
	refused("the earlier owner", alice.1.update_agent(id, &house.id, now.revision, &on, &key()).await, E::Forbidden)?;
	let now = bob.1.update_agent(id, &house.id, now.revision, &on, &key()).await?;
	ensure!(now.enabled && now.switched_off.is_none(), "the new owner agreed, and it is {now:?}");
	desk.offer(&item, 2, NEXT_ATTEMPT).await
}

async fn an_admin_has_the_last_word(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (desk, id, agent) = (&office.desk, &office.workspace.id, &office.agent.id);
	let (alice, bob) = (&kit.person, &kit.other_person);
	alice.1.put_member(id, &bob.0.subject, &PutMember::new("Second", Role::Owner)).await?;
	alice.1.put_member(id, &alice.0.subject, &PutMember::new("First", Role::Member)).await?;
	let set = async |who: &Client, enabled: bool| {
		let now = who.get_agent(id, agent, &Default::default()).await?.revision;
		who.update_agent(id, agent, now, &UpdateAgent { enabled }, &key()).await
	};
	let reason = |off: &Option<SwitchedOff>| off.as_ref().map(|off| off.reason);
	let now = set(&alice.1, false).await?;
	ensure!(!now.enabled && reason(&now.switched_off) == Some(OffReason::Owner), "its owner did it, and it is {now:?}");
	refused("an admin after its owner", set(&bob.1, true).await, E::Forbidden)?;
	ensure!(set(&alice.1, true).await?.switched_off.is_none(), "its owner cannot switch it on again");
	let now = set(&bob.1, false).await?;
	ensure!(!now.enabled && reason(&now.switched_off) == Some(OffReason::Admin), "an admin did it, and it is {now:?}");
	refused("its owner after an admin", set(&alice.1, true).await, E::Forbidden)?;
	let again = desk.hire("worker", &alice.0).await?;
	ensure!(!again.enabled && again.switched_off == now.switched_off, "registered again, it is {again:?}");
	ensure!(set(&bob.1, true).await?.enabled, "an admin cannot switch it on");

	// Both switch it off, and both have to take it back.
	set(&alice.1, false).await?;
	set(&bob.1, false).await?;
	let now = set(&bob.1, true).await?;
	ensure!(
		!now.enabled && reason(&now.switched_off) == Some(OffReason::Owner),
		"its owner is left, and it is {now:?}"
	);
	ensure!(set(&alice.1, true).await?.enabled, "it is on after both took it back");

	let wanted = CreateTrigger {
		name: "Trigger".into(),
		source: TriggerSource::Webhook,
		template: serde_json::from_value(json!({ "title": "From a trigger", "goal": "Show that it fired" }))?,
	};
	let trigger = alice.1.create_trigger(id, &wanted, &key()).await?.trigger;
	let change = |enabled| UpdateTrigger { enabled: Some(enabled), ..Default::default() };
	let off = bob.1.update_trigger(id, &trigger.id, trigger.revision, &change(false), &key()).await?;
	ensure!(!off.enabled && reason(&off.switched_off) == Some(OffReason::Admin), "an admin did it, and it is {off:?}");
	let on = alice.1.update_trigger(id, &trigger.id, off.revision, &change(true), &key()).await;
	refused("its originator after an admin", on, E::Forbidden)?;

	// An admin manages everyone below, and no other admin.
	bob.1.put_member(id, &alice.0.subject, &PutMember::new("First", Role::Admin)).await?;
	let made = alice.1.put_member(id, &key(), &PutMember::new("Third", Role::Admin)).await;
	refused("an admin who makes someone an admin", made, E::Forbidden)
}

async fn a_viewer_can_read_work_they_created_as_a_member(kit: Arc<Kit>) -> Outcome {
	let (owner, (login, author)) = (&kit.person.1, &kit.other_person);
	let id = &owner.create_workspace(&kit.new_workspace(), &key()).await?.id;
	let set = async |role| owner.put_member(id, &login.subject, &PutMember::new("Author", role)).await;
	set(Role::Member).await?;
	let plan = CreateWorkItem { start: false, ..task(None) };
	let created = author.create_work_item(id, &plan, &key()).await?;
	set(Role::Viewer).await?;
	let item = author.get_work_item(id, created.id.as_str()).await?;

	let title = UpdateWorkItem { title: Some("New title".into()), ..Default::default() };
	let note = SendGuidance { text: "Check the size".into(), to: Recipient::Worker, restart: false };
	let cancel = Close { outcome: CloseAs::Canceled, reason: "No longer needed".into() };
	let update = author.update_work_item(id, &item.id, item.revision, &title, &key()).await;
	refused("a viewer changing the title", update, E::Forbidden)?;
	refused("a viewer sending guidance", author.send_guidance(id, &item.id, &note, &key()).await, E::Forbidden)?;
	refused("a viewer canceling work", author.close_work_item(id, &item.id, &cancel, &key()).await, E::Forbidden)?;
	ensure!(author.get_work_item(id, item.id.as_str()).await? == item, "the work item changed");
	let notes = owner.list_guidance(id, &item.id, &GuidanceQuery::default()).await?;
	ensure!(notes.items.is_empty(), "the worker received guidance");

	owner.update_work_item(id, &item.id, item.revision, &title, &key()).await?;
	owner.send_guidance(id, &item.id, &note, &key()).await?;
	let closed = owner.close_work_item(id, &item.id, &cancel, &key()).await?;
	ensure!(closed.status == Status::Canceled, "the work item is still open");
	Ok(())
}

async fn the_agent_of_a_viewer_does_nothing(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, agent, worker) = (&office.workspace.id, &office.agent.id, office.worker());
	let (alice, bob) = (&kit.person, &kit.other_person);
	let second = alice.1.put_member(id, &bob.0.subject, &PutMember::new("Second", Role::Owner)).await?;
	let open = PutAgent { access: Some(AgentAccess::Workspace), ..agent_named("worker", &alice.0) };
	office.desk.client.put_agent(id, &office.desk.runtime.id, "worker", &open).await?;
	let (item, held) = office.start(&office.task()).await?;
	let becomes = async |role| bob.1.put_member(id, &alice.0.subject, &PutMember::new("First", role)).await;
	becomes(Role::Viewer).await?;

	refused("a run from before", worker.heartbeat_run(&held, &Heartbeat::default()).await, E::StaleFence)?;
	let waits = bob.1.get_work_item(id, item.id.as_str()).await?;
	let counted = (waits.status, waits.attempts, waits.holds.contains(&Hold::Capacity));
	ensure!(counted == (Status::Queued, 0, true), "its work is {waits:?}");
	refused("a claim", worker.claim_work_item(id, &item.id, &claim(), &key()).await, E::Forbidden)?;
	let new = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
	let now = bob.1.get_agent(id, agent, &new).await?;
	ensure!(now.enabled && now.switched_off.is_none(), "nobody switched it off, and it is {now:?}");
	let may = now.may_start.context("`may_start` is missing")?;
	ensure!(!may.allowed && may.obstacles == [StartObstacle::Owner], "in the way of it is {may:?}");
	refused("work for it", bob.1.create_work_item(id, &office.task(), &key()).await, E::InvalidRequest)?;
	let contact = bob.1.get_workspace(id).await?.escalation_contact;
	ensure!(contact == second.id, "the escalation contact is {contact}");

	becomes(Role::Member).await?;
	office.desk.offer(&item, 2, NEXT_ATTEMPT).await?;
	let run = Held::from(&worker.claim_work_item(id, &item.id, &claim(), &key()).await?);
	worker.heartbeat_run(&run, &Heartbeat::default()).await?;
	Ok(())
}

async fn labels_find_work(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let labeled = |labels: &[&str]| CreateWorkItem {
		labels: labels.iter().map(|&label| label.to_owned()).collect(),
		..office.task()
	};
	let wanted = office.assign(&labeled(&["example.com/news", "urgent"])).await?;
	office.assign(&labeled(&["example.com/new"])).await?;
	let query = WorkItemQuery { label: Some("example.com/news".into()), ..Default::default() };
	let found: Vec<_> = person.list_work_items(id, &query).await?.items.into_iter().map(|item| item.id).collect();
	ensure!(found == [wanted.id], "the label finds {found:?}");
	let query = WorkItemQuery { status: Some(Status::Completed), ..query };
	let found = person.list_work_items(id, &query).await?.items;
	ensure!(found.is_empty(), "the filters do not combine: {found:?}");
	Ok(())
}

async fn a_list_begins_at_either_end(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let me = Party::Member(office.workspace.escalation_contact.clone());
	let question = CreateAsk {
		to: me,
		text: "Which one?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	let (mut made, mut asked) = (vec![], vec![]);
	for _ in 0..3 {
		let item = office.assign(&office.task()).await?;
		asked.push(person.create_ask(id, &item.id, &question, &key()).await?.id);
		made.push(item.id);
	}
	let status = Some(Status::Queued);
	for (order, forward) in [(None, true), (Some(EventOrder::Oldest), true), (Some(EventOrder::Newest), false)] {
		let mut expected = (made.clone(), asked.clone());
		if !forward {
			expected.0.reverse();
			expected.1.reverse();
		}
		let mut found = (vec![], vec![]);
		let mut query = WorkItemQuery { status, order, limit: Some(2), ..Default::default() };
		loop {
			let page = person.list_work_items(id, &query).await?;
			found.0.extend(page.items.into_iter().map(|item| item.id));
			query.cursor = page.next_cursor;
			if query.cursor.is_none() {
				break;
			}
		}
		let mut query = AskQuery { state: Some(AskState::Open), order, limit: Some(2), ..Default::default() };
		loop {
			let page = person.list_asks(id, &query).await?;
			found.1.extend(page.items.into_iter().map(|ask| ask.id));
			query.cursor = page.next_cursor;
			if query.cursor.is_none() {
				break;
			}
		}
		ensure!(found == expected, "with `order` as {order:?}, the lists are {found:?} and not {expected:?}");
	}
	Ok(())
}

async fn a_limit_on_a_period(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person, worker) = (&office.workspace.id, office.person(), office.worker());
	let limits = Limits { max_runs_per_period: Some(2), ..Default::default() };
	let whole = office.assign(&CreateWorkItem { limits, ..office.task() }).await?;
	let part = CreateWorkItem { parent_id: Some(whole.id.clone()), ..office.task() };
	let parts = [office.assign(&part).await?, office.assign(&part).await?];
	// The agent holds one run at a time, so it gives each one back.
	for item in [&whole, &parts[0]] {
		let run = Held::from(&worker.claim_work_item(id, &item.id, &claim(), &key()).await?);
		worker.release_run(&run, &release(None), &key()).await?;
	}
	let over = worker.claim_work_item(id, &parts[1].id, &claim(), &key()).await;
	let over = conflict("one run too many", over, E::NotClaimable)?;
	let held = person.get_work_item(id, parts[1].id.as_str()).await?;
	ensure!(held.holds == [Hold::Limit], "the holds are {:?}", held.holds);
	let limit = held.used_up_limit.context("nobody says which limit holds the work")?;
	let whose = (limit.reason, limit.department_id.as_ref(), limit.work_item_id.as_ref());
	ensure!(whose == (StopReason::RunsPerPeriod, None, Some(&whole.id)), "the limit is {limit:?}");
	ensure!((limit.limit, limit.used) == (2, Some(2)), "the numbers of the limit are {limit:?}");
	ensure!(limit.resets_at.is_some() && limit.resets_at == over.resets_at, "it has room at another time: {limit:?}");
	let query = WorkItemQuery { parent_id: Some(whole.id.clone()), ..Default::default() };
	let listed = person.list_work_items(id, &query).await?.items.into_iter().find(|item| item.id == parts[1].id);
	let listed = listed.context("the list misses it")?.used_up_limit;
	ensure!(listed.as_ref() == Some(&limit), "in a list, the limit is {listed:?}");
	// This runtime may not read the workspace.
	let seen = worker.get_work_item(id, parts[1].id.as_str()).await?;
	ensure!(seen.holds == [Hold::Limit], "its agent reads the holds {:?}", seen.holds);
	ensure!(seen.used_up_limit.is_none() && over.used_up_limit.is_none(), "its agent reads {:?}", seen.used_up_limit);
	let question = CreateAsk {
		to: Party::Agent(office.agent.id.clone()),
		text: "Why?".into(),
		choices: vec![],
		escalate_after_seconds: None,
		extensions: Default::default(),
	};
	refused("an agent to ask", person.create_ask(id, &parts[0].id, &question, &key()).await, E::LimitReached)?;
	let events = person.list_events(id, &EventQuery { limit: Some(200), ..Default::default() }).await?.items;
	let told: Vec<_> = events
		.iter()
		.filter_map(|event| match &event.body {
			EventBody::LimitReached(limit) => Some(limit),
			_ => None,
		})
		.collect();
	ensure!(told.len() == 1, "people must be told once: {told:?}");
	ensure!(told[0].reason == StopReason::RunsPerPeriod, "the reason is {:?}", told[0].reason);
	ensure!(told[0].root_id.as_ref() == Some(&whole.id), "the event names {:?}", told[0].root_id);
	ensure!(told[0].resets_at.is_some(), "nobody knows when there is room again");
	// Work outside it is not affected.
	let other = office.assign(&office.task()).await?;
	worker.claim_work_item(id, &other.id, &claim(), &key()).await?;
	Ok(())
}

async fn the_log_of_a_run(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person, worker) = (&office.workspace.id, office.person(), office.worker());
	let (_, held) = office.start(&office.task()).await?;
	let entries = |numbers: std::ops::RangeInclusive<u64>| AppendLog {
		entries: numbers
			.map(|number| LogEntry {
				number,
				at: Timestamp(jiff::Timestamp::now()),
				kind: LogKind::Message,
				text: format!("step {number}"),
				tool: None,
			})
			.collect(),
	};
	let mut stream = person.stream_run_log(id, &held.run_id, 0).await?;
	for (numbers, stored) in [(1..=2, 2), (1..=3, 3), (5..=5, 3), (4..=4, 4)] {
		let answer = worker.append_run_log(&held, &entries(numbers.clone())).await?;
		ensure!(answer.stored_through == stored, "after {numbers:?} it has {}", answer.stored_through);
	}
	let part = person.list_run_log(id, &held.run_id, &LogQuery { after: Some(1), limit: Some(2) }).await?;
	let numbers: Vec<u64> = part.items.iter().map(|entry| entry.number).collect();
	ensure!((numbers.as_slice(), part.through, part.more) == (&[2, 3], 3, true), "a part of the log is {part:?}");
	worker.submit_run(&held, &submit("Done"), &key()).await?;
	let mut heard = vec![];
	loop {
		let next = tokio::time::timeout(Duration::from_secs(20), stream.next()).await;
		match next.context("the log was silent for 20 seconds")?? {
			Some(entry) => heard.extend(entry.map(|entry| entry.number)),
			None => break,
		}
	}
	ensure!(heard == [1, 2, 3, 4], "the stream brought {heard:?}");
	let old = Held { fence: Fence(held.fence.0 + 1), ..held.clone() };
	let forged = worker.append_run_log(&old, &entries(5..=5)).await;
	refused("a log entry with another fence", forged, E::StaleFence)
}

async fn a_schedule_and_a_webhook(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let template = WorkTemplate {
		title: "From a trigger".into(),
		goal: "Show that it fired".into(),
		acceptance_criteria: vec![],
		expected_values: vec![],
		priority: Priority::default(),
		labels: vec![],
		department_id: None,
		project_id: None,
		assignee: Some(Assignee::Agent(office.agent.id.clone())),
		blocker_failed: None,
		on_failure: None,
		review: ReviewPolicy::default(),
		resources: vec![],
		limits: Limits::default(),
	};
	let schedule = |cron: &str| CreateTrigger {
		name: "Trigger".into(),
		source: TriggerSource::Schedule {
			cron: cron.into(),
			time_zone: "Asia/Singapore".into(),
			missed: Missed::Skip,
			overlap: Overlap::Skip,
		},
		template: template.clone(),
	};
	let often = person.create_trigger(id, &schedule("* * * * *"), &key()).await;
	refused("a schedule that fires every minute", often, E::InvalidRequest)?;
	let daily = person.create_trigger(id, &schedule("30 9 * * *"), &key()).await?.trigger;
	let next = daily.next_fire_at.context("a schedule has no next time")?.0.to_string();
	ensure!(next.ends_with("T01:30:00Z"), "9:30 in Singapore is {next}");
	let off = UpdateTrigger { enabled: Some(false), ..Default::default() };
	let off = person.update_trigger(id, &daily.id, daily.revision, &off, &key()).await?;
	ensure!(!off.enabled && off.next_fire_at.is_none(), "a disabled schedule is {off:?}");

	let wanted = CreateTrigger { source: TriggerSource::Webhook, ..schedule("") };
	let itself = office.desk.client.create_trigger(id, &wanted, &key()).await;
	refused("a trigger that a service creates", itself, E::PersonRequired)?;
	let made = person.create_trigger(id, &wanted, &key()).await?;
	let trigger = &made.trigger.id;
	let itself = office.desk.client.delete_trigger(id, &daily.id).await;
	refused("a trigger that a service deletes", itself, E::PersonRequired)?;
	let url = format!("{}/v1/hooks/{trigger}", kit.url.trim_end_matches('/'));
	let send = async |secret: &str, message: &str| {
		let (at, body) = (jiff::Timestamp::now().as_second(), r#"{"news":true}"#);
		let request = reqwest::Client::new().post(&url).header("content-type", "application/json");
		let request = request.header(ID_HEADER, message).header(TIMESTAMP_HEADER, at);
		let signature = Secret::parse(secret)?.sign(message, at, body.as_bytes());
		let answer = request.header(SIGNATURE_HEADER, signature).body(body).send().await?;
		anyhow::Ok((answer.status().as_u16(), answer.bytes().await?))
	};
	let secret = made.signing_secret.context("a webhook has no secret")?.secret;
	let message = key();
	let (status, first) = send(&secret, &message).await?;
	ensure!(status == 200, "a signed message got {status}");
	let firing: Firing = serde_json::from_slice(&first)?;
	let created = firing.work_item_id.context("a message created no work")?;
	let item = person.get_work_item(id, created.as_str()).await?;
	ensure!(item.input == Some(json!({ "news": true })), "its input is {:?}", item.input);
	ensure!(item.created_by == Actor::Trigger(trigger.clone()), "it was created by {:?}", item.created_by);
	office.desk.offer(&item, 1, 15).await?;
	ensure!(send(&secret, &message).await? == (200, first), "a repeat got another answer");
	let rotated = person.rotate_trigger_secret(id, trigger, &RotateSecret { overlap_seconds: Some(0) }, &key()).await?;
	let old = send(&secret, &key()).await?.0;
	let new = send(&rotated.secret, &key()).await?.0;
	ensure!((old, new) == (401, 200), "the old secret got {old} and the new one {new}");
	let all = person.list_triggers(id, &first_page()).await?.items;
	ensure!(all.len() == 2 && person.get_trigger(id, trigger).await?.enabled, "the triggers are {all:?}");

	person.delete_trigger(id, trigger).await?;
	person.delete_trigger(id, trigger).await.context("deleting it again")?;
	refused("a deleted trigger", person.get_trigger(id, trigger).await, E::NotFound)?;
	let late = send(&rotated.secret, &key()).await?.0;
	ensure!(late == 404, "a message to a deleted trigger got {late}");
	let left = person.list_triggers(id, &first_page()).await?.items;
	ensure!(left.iter().map(|left| &left.id).eq([&daily.id]), "after one is deleted, the triggers are {left:?}");
	let kept = person.get_work_item(id, item.key.as_str()).await?;
	ensure!(kept.created_by == item.created_by, "the work of a deleted trigger is {kept:?}");
	Ok(())
}

async fn the_issues_of_a_repository(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let wanted: CreateTrigger = serde_json::from_value(json!({
		"name": "Issues",
		"source": {
			"type": "github", "repository": "acme/website", "label": "agent",
			"events": ["issue_opened", "issue_reopened", "issue_labeled"],
		},
		"template": {
			"title": "Fix an issue", "goal": "Fix what `input` describes",
			"assignee": { "type": "agent", "id": office.agent.id },
		},
	}))?;
	let made = person.create_trigger(id, &wanted, &key()).await?;
	let trigger = &made.trigger.id;
	let url = format!("{}/v1/hooks/{trigger}", kit.url.trim_end_matches('/'));
	let post = async |secret: &str, event: &str, message: &Value| {
		let body = message.to_string();
		let request = reqwest::Client::new().post(&url).header("content-type", "application/json");
		let request = request.header("x-github-event", event).header("x-github-delivery", key());
		let signature = sign_for_github(secret, body.as_bytes());
		let answer = request.header(GITHUB_HEADER, signature).body(body).send().await?;
		anyhow::Ok((answer.status().as_u16(), answer.bytes().await?))
	};
	let secret = made.signing_secret.context("the trigger has no secret")?.secret;
	let send = async |event: &str, message: &Value| {
		let (status, body) = post(&secret, event, message).await?;
		ensure!(status == 200, "`{event}` got {status}");
		Ok(serde_json::from_slice::<Firing>(&body)?)
	};
	let issue = |number: u64, action: &str, association: &str, sender: u64| {
		json!({
			"action": action, "label": { "name": "agent" }, "repository": { "full_name": "acme/website" },
			"sender": { "id": sender, "login": "someone", "type": "User" },
			"issue": {
				"number": number, "title": "It is slow", "body": "Since today", "author_association": association,
				"state": if action == "closed" { "closed" } else { "open" },
				"user": { "id": 1, "login": "ann", "type": "User" }, "labels": [{ "name": "agent" }],
				"updated_at": jiff::Timestamp::now(),
			},
		})
	};
	let work = async |firing: Firing| {
		let created = firing.work_item_id.with_context(|| format!("{:?} names no work", firing.outcome))?;
		anyhow::Ok((firing.outcome, person.get_work_item(id, created.as_str()).await?))
	};

	let ping = json!({ "zen": "Keep it simple", "repository": { "full_name": "acme/website" } });
	let ping = send("ping", &ping).await?;
	let left_out = (FiringOutcome::LeftOut, None, Some(LeftOut::Ping));
	ensure!((ping.outcome, ping.work_item_id.clone(), ping.reason) == left_out, "a ping gets {ping:?}");
	let opened = issue(7, "opened", "MEMBER", 1);
	let forged = post("another", "issues", &opened).await?.0;
	ensure!(forged == 401, "a message with another signature got {forged}");

	let first = send("issues", &opened).await?;
	let (outcome, item) = work(first.clone()).await?;
	ensure!((outcome, item.status) == (FiringOutcome::Created, Status::Queued), "{outcome:?} made {item:?}");
	ensure!(item.created_by == Actor::Trigger(trigger.clone()), "it was created by {:?}", item.created_by);
	let input: GithubIssue = serde_json::from_value(item.input.clone().context("it has no `input`")?)?;
	ensure!((input.number, &*input.body) == (7, "Since today"), "its `input` is {input:?}");
	office.desk.offer(&item, 1, 15).await?;
	ensure!(send("issues", &opened).await? == first, "a repeat got another answer");
	let (outcome, same) = work(send("issues", &issue(7, "labeled", "MEMBER", 1)).await?).await?;
	ensure!((outcome, &same.id) == (FiringOutcome::AlreadyOpen, &item.id), "an open issue got {outcome:?}");
	let query = |number: u64| WorkItemQuery { involves_id: Some(format!("{trigger}/{number}")), ..Default::default() };
	let found = person.list_work_items(id, &query(7)).await?.items;
	ensure!(found.iter().map(|found| &found.id).eq([&item.id]), "issue 7 has {found:?}");
	ensure!(person.list_work_items(id, &query(8)).await?.items.is_empty(), "issue 8 has work");

	let (outcome, listed) = work(send("issues", &issue(8, "opened", "NONE", 1)).await?).await?;
	let now = (outcome, listed.status);
	ensure!(now == (FiringOutcome::Created, Status::Backlog), "the issue of a stranger is {now:?}");
	let (outcome, started) = work(send("issues", &issue(8, "labeled", "NONE", 2)).await?).await?;
	let now = (outcome, started.status, &started.id);
	ensure!(now == (FiringOutcome::Started, Status::Queued, &listed.id), "with the label it is {now:?}");
	let (_, listed) = work(send("issues", &issue(9, "opened", "NONE", 1)).await?).await?;
	let (outcome, ended) = work(send("issues", &issue(9, "closed", "NONE", 1)).await?).await?;
	let now = (outcome, ended.status, &ended.id);
	ensure!(now == (FiringOutcome::Withdrawn, Status::Canceled, &listed.id), "once it is closed, it is {now:?}");
	Ok(())
}

async fn a_project_changes(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let wanted = |name: &str| CreateProject {
		name: name.into(),
		description: String::new(),
		lead: None,
		resources: vec![],
		extensions: Default::default(),
	};
	let first = person.create_project(id, &wanted("First"), &key()).await?;
	let second = person.create_project(id, &wanted("Second"), &key()).await?;
	ensure!(matches!(first.created_by, Some(Actor::Member(_))), "it was created by {:?}", first.created_by);
	ensure!(person.get_project(id, &first.id).await? == first, "it reads differently");
	ensure!(office.worker().get_project(id, &first.id).await? == first, "an agent reads something else");
	refused("a stranger", kit.other_person.1.get_project(id, &first.id).await, E::NotFound)?;
	let page = person.list_projects(id, &PageQuery { limit: Some(1), cursor: None }).await?;
	let next =
		PageQuery { cursor: Some(page.next_cursor.context("the first page has no `next_cursor`")?), limit: None };
	let all = [page.items, person.list_projects(id, &next).await?.items].concat();
	ensure!(all.len() == 2 && all.contains(&first) && all.contains(&second), "the projects are {all:?}");

	let lead = Party::Agent(office.agent.id.clone());
	let change = UpdateProject { name: Some("Launch".into()), lead: Some(Some(lead.clone())), ..Default::default() };
	let changed = person.update_project(id, &first.id, first.revision, &change, &key()).await?;
	ensure!(changed.revision > first.revision, "the revision stays");
	ensure!((&*changed.name, &changed.lead) == ("Launch", &Some(lead)), "it is {changed:?}");
	let words = UpdateProject { description: Some("How it goes".into()), ..Default::default() };
	let changed = office.worker().update_project(id, &first.id, changed.revision, &words, &key()).await?;
	ensure!(changed.description == "How it goes", "its lead changed the description, and it is {changed:?}");
	let more = UpdateProject { name: Some("Mine".into()), ..Default::default() };
	let renamed = office.worker().update_project(id, &first.id, changed.revision, &more, &key()).await;
	refused("an agent that leads it and changes its name", renamed, E::Forbidden)?;
	let (login, other) = &kit.other_person;
	person.put_member(id, &login.subject, &PutMember::new("Second", Role::Member)).await?;
	let theirs = other.update_project(id, &first.id, changed.revision, &more, &key()).await;
	refused("a member who has nothing to do with it", theirs, E::Forbidden)?;
	let own = other.create_project(id, &wanted("Third"), &key()).await?;
	let own = other.update_project(id, &own.id, own.revision, &more, &key()).await?;
	ensure!(own.name == "Mine", "who created it changed the name, and it is {own:?}");
	let stale = person.update_project(id, &first.id, first.revision, &change, &key()).await;
	refused("a change to an old revision", stale, E::RevisionMismatch)?;
	let same = UpdateProject { name: Some("Second".into()), ..Default::default() };
	let same = person.update_project(id, &first.id, changed.revision, &same, &key()).await;
	refused("the name of another project", same, E::AlreadyExists)?;

	let end = UpdateProject { lead: Some(None), state: Some(Lifecycle::Archived), ..Default::default() };
	let ended = person.update_project(id, &first.id, changed.revision, &end, &key()).await?;
	let now = (&*ended.name, &ended.lead, ended.state);
	ensure!(now == ("Launch", &None, Lifecycle::Archived), "a change touches only what it names: {ended:?}");
	let task = CreateWorkItem { project_id: Some(first.id.clone()), ..office.task() };
	refused("work for an archived project", person.create_work_item(id, &task, &key()).await, E::InvalidRequest)
}

async fn a_key_belongs_to_one_agent(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, agent, alice) = (&office.workspace.id, &office.agent.id, &kit.person);
	let second = office.desk.hire("second", &alice.0).await?;
	let key_id = key();
	let by_runtime = office.desk.client.put_agent_key(id, agent, &key_id).await;
	refused("a key from a runtime", by_runtime, E::PersonRequired)?;
	refused("a key from a stranger", kit.other_person.1.put_agent_key(id, agent, &key_id).await, E::NotFound)?;
	for _ in 0..2 {
		let tied = alice.1.put_agent_key(id, agent, &key_id).await?;
		ensure!(tied.key_ids == [key_id.clone()], "the keys are {:?}", tied.key_ids);
	}
	refused("the key of another agent", alice.1.put_agent_key(id, &second.id, &key_id).await, E::AlreadyExists)?;

	// The development sign-in takes any key. Elsewhere only NyxID makes them.
	let made = alice.0.token().starts_with("dev-person-");
	let own = made.then(|| format!("dev-agent-key-{key_id}.{}", alice.0.subject));
	let own = own.map(|token| kit.anonymous.with(Credential::Bearer(token)));
	let item = office.assign(&office.task()).await?;
	if let Some(own) = &own {
		let run = own.claim_work_item(id, &item.id, &claim(), &key()).await?.run;
		ensure!(run.holder == Party::Agent(agent.clone()), "the key works as {:?}", run.holder);
		let other = own.as_agent(&second.id).get_work_item(id, item.id.as_str()).await;
		refused("the key as another agent", other, E::Forbidden)?;
	}
	for _ in 0..2 {
		alice.1.remove_agent_key(id, agent, &key_id).await?;
	}
	let left = alice.1.get_agent(id, agent, &Default::default()).await?.key_ids;
	ensure!(left.is_empty(), "the keys are {left:?}");
	if let Some(own) = &own {
		refused("a key that was removed", own.get_work_item(id, item.id.as_str()).await, E::Unauthenticated)?;
	}
	Ok(())
}

async fn an_agent_calls_by_itself(kit: Arc<Kit>) -> Outcome {
	let office = kit.office().await?;
	let (id, (login, alice)) = (&office.workspace.id, &kit.person);
	let wanted = |key_id: &str| CreateAgent { agent: agent_named("own", login), key_id: key_id.into() };
	let (key_id, once) = (key(), key());
	let by_runtime = office.desk.client.create_agent(id, &wanted(&key_id), &key()).await;
	refused("an agent from a runtime", by_runtime, E::PersonRequired)?;
	let agent = alice.create_agent(id, &wanted(&key_id), &once).await?;
	ensure!(alice.create_agent(id, &wanted(&key_id), &once).await?.id == agent.id, "a repeat made another agent");
	ensure!(agent.calls_by_itself && agent.external_id == agent.id.as_str(), "the agent is {agent:?}");
	ensure!(agent.scopes == [Scope::WorkPerform], "it may do {:?}", agent.scopes);
	let unused = |status: &KeyStatus| status.id == key_id && status.state == KeyState::Unused;
	ensure!(agent.keys.len() == 1 && unused(&agent.keys[0]), "its keys are {:?}", agent.keys);
	let second = alice.create_agent(id, &wanted(&key_id), &key()).await;
	refused("the key of another agent", second, E::AlreadyExists)?;
	let connected = alice.list_connections(id, &PageQuery::default()).await?.items;
	ensure!(connected.iter().all(|one| one.runtime_id != agent.runtime_id), "it is connected: {connected:?}");

	// Nothing came from it yet, so nobody would take the work.
	let task = CreateWorkItem { assignee: Some(Assignee::Agent(agent.id.clone())), ..office.task() };
	refused("work for nobody", alice.create_work_item(id, &task, &key()).await, E::InvalidState)?;
	let query = AgentQuery { may_start_for: Some(StartFor::New), ..Default::default() };
	let may = alice.get_agent(id, &agent.id, &query).await?.may_start.context("it has no `may_start`")?;
	ensure!(!may.allowed && may.obstacles == [StartObstacle::NotListening], "it says {may:?}");

	// The development sign-in takes any key. Elsewhere only NyxID makes them.
	if login.token().starts_with("dev-person-") {
		let token = format!("dev-agent-key-{key_id}.{}", login.subject);
		let own = kit.anonymous.with(Credential::Bearer(token));
		own.get_workspace(id).await?;
		// It can take a moment until every replica knows it.
		for left in (0..20).rev() {
			let now = alice.get_agent(id, &agent.id, &query).await?;
			let works = now.keys.iter().any(|status| status.state == KeyState::Works);
			if works && now.may_start.as_ref().is_some_and(|may| may.allowed) {
				break;
			}
			ensure!(left > 0, "it called, and Guild says {now:?}");
			tokio::time::sleep(Duration::from_millis(500)).await;
		}
		let item = alice.create_work_item(id, &task, &key()).await?;
		let run = own.claim_work_item(id, &item.id, &claim(), &key()).await?.run;
		ensure!(run.holder == Party::Agent(agent.id.clone()), "it is held by {:?}", run.holder);
	}

	// Its owner registers it again and withdraws it, with the ids that it has.
	let more = PutAgent { scopes: Some(vec![Scope::WorkCreate]), ..agent_named("renamed", login) };
	let by_runtime = office.desk.client.put_agent(id, &agent.runtime_id, &agent.external_id, &more).await;
	ensure!(by_runtime.is_err(), "a runtime changed it");
	let changed = alice.put_agent(id, &agent.runtime_id, &agent.external_id, &more).await?;
	ensure!(changed.id == agent.id && changed.name == "renamed", "it is {changed:?}");
	ensure!(changed.scopes == [Scope::WorkPerform, Scope::WorkCreate], "it may do {:?}", changed.scopes);
	alice.archive_agent(id, &agent.runtime_id, &agent.external_id).await?;
	let ended = alice.get_agent(id, &agent.id, &Default::default()).await?;
	ensure!(ended.state == AgentState::Archived, "it is {:?}", ended.state);
	Ok(())
}

async fn a_service_reports_the_spend(kit: Arc<Kit>) -> Outcome {
	let (login, costs) = kit.spend_reporter()?;
	let office = kit.office().await?;
	let (id, worker, person) = (&office.workspace.id, office.worker(), office.person());
	let scopes = vec![Scope::AgentsManage, Scope::WorkPerform];
	let named = PutConnection { spend_reporter: Some(Some(login.subject.clone())), ..PutConnection::new(scopes) };
	person.put_connection(id, &office.desk.runtime.id, &named).await?;
	let (_, held) = office.start(&office.task()).await?;
	let run = person.get_run(id, &held.run_id).await?;
	let now = (run.spend_reporter.as_ref(), run.spend_source);
	ensure!(now == (Some(&login.subject), SpendSource::Unknown), "the run says {now:?}");
	let used = Usage { input_tokens: 1, output_tokens: 1, spend_micros: 9 };
	let own = Submit { usage: Some(used), ..submit("Done") };
	refused("spend from the agent itself", worker.submit_run(&held, &own, &key()).await, E::InvalidRequest)?;
	worker.submit_run(&held, &submit("Done"), &key()).await?;

	let bill = |payer: &str, spend_micros| ReportSpend {
		on: SpendOn::Run(held.run_id.clone()),
		payer: payer.into(),
		spend_micros,
	};
	let payer = &kit.person.0.subject;
	// It comes late, twice and in the wrong order.
	for (total, expected) in [(30, 30), (50, 50), (50, 50), (20, 50)] {
		let heard = costs.report_spend(id, &bill(payer, total)).await?.spend_micros;
		ensure!(heard == expected, "after a report of {total}, Guild has {heard} and not {expected}");
	}
	refused("a wrong payer", costs.report_spend(id, &bill("nobody", 60)).await, E::NotFound)?;
	let by_runtime = office.desk.client.report_spend(id, &bill(payer, 60)).await;
	refused("a report from a service that nobody named", by_runtime, E::NotFound)?;
	let run = person.get_run(id, &held.run_id).await?;
	let now = (run.usage.spend_micros, run.spend_source);
	ensure!(now == (Some(50), SpendSource::Reporter), "the run says {now:?}");
	Ok(())
}

async fn a_stopped_workspace_stands_still(kit: Arc<Kit>) -> Outcome {
	let admin = kit.administrator()?;
	let office = kit.office().await?;
	let (id, person) = (&office.workspace.id, office.person());
	let (item, held) = office.start(&office.task()).await?;
	let second = office.desk.hire("second", &kit.person.0).await?.id;
	let given = person.create_work_item(id, &task(Some(Assignee::Agent(second.clone()))), &key()).await?;
	let second = office.desk.client.as_agent(&second);
	let to_give_back = Held::from(&second.claim_work_item(id, &given.id, &claim(), &key()).await?);
	let why = StopWorkspace { reason: "A check of the conformance kit".into() };
	refused("a stop by a runtime", office.desk.client.stop_workspace(id, &why).await, E::PersonRequired)?;
	let stopped = admin.stop_workspace(id, &why).await?;
	ensure!(stopped.workspace_id == *id && stopped.stopped.reason == why.reason, "the answer is {stopped:?}");
	ensure!(admin.stop_workspace(id, &why).await? == stopped, "the same reason again changed something");
	let listed = async || {
		let mut query = PageQuery { limit: Some(200), cursor: None };
		loop {
			let page = admin.list_stopped_workspaces(&query).await?;
			if let Some(found) = page.items.into_iter().find(|one| one.workspace_id == *id) {
				return anyhow::Ok(Some(found));
			}
			query.cursor = page.next_cursor;
			if query.cursor.is_none() {
				return Ok(None);
			}
		}
	};
	ensure!(listed().await?.as_ref() == Some(&stopped), "the list of stopped workspaces misses it");
	let seen = person.get_workspace(id).await?.stopped;
	ensure!(seen.as_ref() == Some(&stopped.stopped), "a member reads {seen:?}");
	let (new, same) = (office.task(), key());
	let late = conflict("new work during the stop", person.create_work_item(id, &new, &same).await, E::InvalidState)?;
	ensure!(late.stopped, "new work during the stop is refused with {late:?}");
	office.worker().submit_run(&held, &submit("Done"), &key()).await?;
	let status = person.get_work_item(id, item.id.as_str()).await?.status;
	ensure!(status == Status::Completed, "what a run submits during the stop counts, and the item is {status:?}");
	let back = second.release_run(&to_give_back, &release(None), &key()).await?;
	ensure!(back.holds == [Hold::Stopped], "what is given back during the stop has the holds {:?}", back.holds);
	let counted = (back.attempts, back.returns);
	ensure!(counted == (0, 0), "a release during the stop counts as {counted:?} attempts and returns");

	refused("an end by a runtime", office.desk.client.resume_workspace(id).await, E::PersonRequired)?;
	for _ in 0..2 {
		admin.resume_workspace(id).await?;
	}
	ensure!(listed().await?.is_none(), "it is still listed after the end of the stop");
	ensure!(person.get_workspace(id).await?.stopped.is_none(), "a member still sees the stop");
	person.create_work_item(id, &new, &same).await.context("the same request after the stop")?;
	office.start(&office.task()).await?;
	Ok(())
}

async fn a_person_is_erased_from_a_workspace(kit: Arc<Kit>) -> Outcome {
	let admin = kit.administrator()?;
	let (alice, bob) = (&kit.person, &kit.other_person);
	let member = PutMember::new("Second", Role::Member);
	// Whoever is active elsewhere loses nothing outside the workspace, such as runtimes.
	let elsewhere = alice.1.create_workspace(&kit.new_workspace(), &key()).await?;
	alice.1.put_member(&elsewhere.id, &bob.0.subject, &member).await?;

	let id = &alice.1.create_workspace(&kit.new_workspace(), &key()).await?.id;
	let was = alice.1.put_member(id, &bob.0.subject, &member).await?;
	let item = bob.1.create_work_item(id, &task(None), &key()).await?;
	let record = async || {
		let mut wanted = FindPersonRecords { subject: bob.0.subject.clone(), limit: Some(200), cursor: None };
		loop {
			let page = admin.find_person_records(&wanted).await?;
			if let Some(found) = page.items.into_iter().find(|one| one.workspace_id == *id) {
				return anyhow::Ok(Some(found));
			}
			wanted.cursor = page.next_cursor;
			if wanted.cursor.is_none() {
				return Ok(None);
			}
		}
	};
	let expected =
		|active, needs| Some(PersonRecord { workspace_id: id.clone(), member_id: was.id.clone(), active, needs });
	let found = record().await?;
	ensure!(found == expected(true, Some(ErasureNeed::Removal)), "of a member, the list says {found:?}");
	let wanted = CreateErasure {
		workspace_id: id.clone(),
		member: bob.0.subject.clone(),
		erase_text: false,
		erase_workspace: false,
		new_owner: None,
	};
	refused("the erasure of an active member", admin.create_erasure(&wanted, &key()).await, E::InvalidState)?;
	alice.1.remove_member(id, &bob.0.subject).await?;
	let found = record().await?;
	ensure!(found == expected(false, None), "of someone who was removed, the list says {found:?}");
	refused("a runtime that erases", kit.runtime.1.create_erasure(&wanted, &key()).await, E::PersonRequired)?;
	refused("a runtime that looks", kit.runtime.1.list_erasures(&first_page()).await, E::Forbidden)?;

	let begun = admin.create_erasure(&wanted, &key()).await?;
	ensure!(begun.member_id.as_ref() == Some(&was.id) && begun.workspace_id == *id, "the erasure is {begun:?}");
	refused("the erasure by who it was, once it began", admin.create_erasure(&wanted, &key()).await, E::NotFound)?;
	let wanted = CreateErasure { member: was.id.to_string(), ..wanted };
	let again = admin.create_erasure(&wanted, &key()).await?;
	ensure!(again.id == begun.id, "a repeat began another erasure, {again:?}");
	ensure!(record().await?.is_none(), "the workspace is still listed after the erasure began");
	let all = alice.1.list_members(id, &first_page()).await?.items;
	let now = all.iter().find(|one| one.id == was.id).context("the record of the member is gone")?;
	let known = now.active || now.subject == bob.0.subject || now.display_name == was.display_name;
	ensure!(!known, "the member still shows who it was: {now:?}");
	let kept = alice.1.get_work_item(id, item.id.as_str()).await?;
	ensure!(kept.goal == item.goal, "the text belongs to the workspace and stays, and it is {:?}", kept.goal);

	// A database lets a request that began before go on for a while, and Guild looks again after that.
	let until = Instant::now() + Duration::from_mins(5);
	let done = loop {
		let now = admin.get_erasure(&begun.id).await?;
		if now.state == ErasureState::Done {
			break now;
		}
		ensure!(Instant::now() < until, "the erasure is not done after 5 minutes");
		tokio::time::sleep(Duration::from_millis(500)).await;
	};
	ensure!(done.completed_at.is_some(), "it is done and does not say when: {done:?}");
	let listed = admin.list_erasures(&PageQuery { limit: Some(200), cursor: None }).await?.items;
	ensure!(listed.contains(&done), "the newest erasures miss it");
	let new = alice.1.put_member(id, &bob.0.subject, &member).await;
	let new = new.context("the person cannot come back")?;
	ensure!(new.id != was.id, "whoever comes back is known as the erased member");
	alice.1.remove_member(id, &bob.0.subject).await?;
	Ok(())
}

async fn an_administrator_clears_a_sign_in(kit: Arc<Kit>) -> Outcome {
	let admin = kit.administrator()?;
	let (office, bob) = (kit.office().await?, &kit.other_person);
	let viewer = PutMember::new("Second", Role::Viewer);
	office.person().put_member(&office.workspace.id, &bob.0.subject, &viewer).await?;
	let user = ClearIdentity::User(Subject(bob.0.subject.clone()));
	refused("a runtime that clears", kit.runtime.1.clear_identity(&user, &key()).await, E::PersonRequired)?;
	refused("a runtime that reads the audit", kit.runtime.1.list_operator_audit(&first_page()).await, E::Forbidden)?;
	let newest = PageQuery { limit: Some(200), cursor: None };
	let known: BTreeSet<_> = admin.list_operator_audit(&newest).await?.items.into_iter().map(|one| one.id).collect();
	let same = key();
	for _ in 0..2 {
		admin.clear_identity(&user, &same).await?;
	}
	ensure!(bob.1.get_me().await?.subject == bob.0.subject, "the person cannot sign in any more");
	let records = admin.list_operator_audit(&newest).await?.items;
	ensure!(records.is_sorted_by(|a, b| a.at >= b.at), "the newest record is not first");
	// Not only those above the last known one, because records of the same millisecond have no order.
	let new = records.iter().filter(|record| !known.contains(&record.id));
	let cleared = new.filter(|record| record.operation == "clearIdentity" && record.target == bob.0.subject);
	let count = cleared.count();
	ensure!(count == 1, "one clear that was sent twice left {count} audit records");
	Ok(())
}

async fn nyxid_events(kit: Arc<Kit>) -> Outcome {
	if kit.identity_secret.is_empty() {
		bail!(Skipped("there is no `--identity-secret`"));
	}
	let url = format!("{}/v1/identity/events", kit.url.trim_end_matches('/'));
	let now = jiff::Timestamp::now();
	let event_id = key();
	let body = json!({
		"event_id": event_id,
		"occurred_at": now.to_string(),
		"event_type": "oauth_consent.revoked",
		"data": { "user_id": "nobody", "client_id": "none" },
	})
	.to_string();
	let send = async |secret: &str, at: i64| {
		let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())?;
		mac.update(format!("{at}.{body}").as_bytes());
		let tag: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
		let request = reqwest::Client::new().post(&url).header("content-type", "application/json");
		let request = request.header("x-nyxid-delivery-id", &event_id).header("x-nyxid-timestamp", at);
		let response = request.header("x-nyxid-signature", format!("sha256={tag}")).body(body.clone()).send().await?;
		anyhow::Ok(response.status().as_u16())
	};
	let at = now.as_second();
	let good = &kit.identity_secret;
	for (what, secret, at, expected) in [
		("a signed event", good.as_str(), at, 204),
		("the same event again", good, at, 204),
		("another key", "not the key", at, 401),
		("an old event", good, at - 3600, 401),
	] {
		let status = send(secret, at).await?;
		ensure!(status == expected, "{what}: expected {expected}, got {status}");
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use guild_client::contract::operation::OPERATIONS;

	/// A webhook and an event from NyxID come from others, so the client has no method for them.
	const SENT_BY_HAND: [(&str, &str); 2] =
		[("receiveHook", "/v1/hooks/"), ("receiveIdentityEvent", "/v1/identity/events")];

	#[test]
	fn every_operation_is_checked() {
		let source = concat!(include_str!("kit.rs"), include_str!("checks.rs"));
		let source = source.split("#[cfg(test)]").next().unwrap();
		for id in OPERATIONS.iter().map(|operation| operation.id) {
			let by_hand = SENT_BY_HAND.iter().find(|(name, _)| *name == id);
			let call = by_hand.map_or_else(|| format!(".{}(", snake(id)), |(_, path)| (*path).into());
			assert!(source.contains(&call), "no check calls {id}");
		}
	}

	fn snake(id: &str) -> String {
		let mut name = String::new();
		for letter in id.chars() {
			if letter.is_ascii_uppercase() {
				name.push('_');
			}
			name.push(letter.to_ascii_lowercase());
		}
		name
	}
}
