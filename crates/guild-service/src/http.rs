//! The HTTP surface. Routes come from the contract's operation table.

use std::{
	collections::{BTreeMap, BTreeSet},
	net::IpAddr,
	sync::{LazyLock, atomic::Ordering},
	time::{Duration, Instant},
};

use axum::{
	Router,
	body::{Body, Bytes, to_bytes},
	extract::{ConnectInfo, RawPathParams, Request, State},
	http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
	middleware::{Next, from_fn_with_state, map_response_with_state},
	response::Response,
	routing::{MethodFilter, get, on, post},
};
use guild_contract::{
	CONTRACT_VERSION,
	common::{Actor, Timestamp},
	confirmation::RequestOperation,
	error::ErrorCode,
	ids::{RunId, WorkspaceId},
	inbox::{AuditOutcome, AuditRecord, Readiness, ReadinessStatus},
	operation::{Access, Method, OPERATIONS, Operation, Output, Repeat},
	org::Role,
	work::RunState,
};
use tokio::sync::{MutexGuard, RwLockWriteGuard};

use crate::{
	app::{App, Shared},
	asks,
	auth::{Approved, Called, Caller},
	bills, board,
	boxed::boxed,
	confirmed,
	connections::Peer,
	contracts,
	cx::{Call, Cx, Reply, Who},
	docs::*,
	erasure, events,
	fault::{Fault, no_database, refuse, unavailable},
	identity, inbox, invitations,
	limits::Counts,
	logs,
	memberships::{Missing, learn, learn_people, silent},
	messages, meters,
	nyxid::NyxId,
	org, outage, plan, questions, runtimes, stops,
	store::{Doc, Key},
	streams::{self, Opening, Place},
	talk, teams, totals, triggers,
	unread::Full,
	vault::{new_id, random, sha256},
	views, waits, work, work_stats,
};

pub use crate::contracts::RUN_CALLS as UNAVAILABLE;

/// The contract and the commit of this build.
pub static VERSION: LazyLock<String> = LazyLock::new(|| {
	let commit = option_env!("GUILD_COMMIT").unwrap_or("unknown");
	format!("{CONTRACT_VERSION} {commit}")
});
const MAX_BODY: usize = 1 << 20;
/// Of an id in the path that a caller chose.
const LONGEST_NAME: usize = 200;
/// MongoDB takes no document over 16 MiB, and sealing makes the text longer. The answer to a claim can be
/// larger than this, and is then made again for a repeat.
const LARGEST_KEPT: usize = 8 << 20;
/// Who stopped a workspace, in the audit records of that workspace.
const PLATFORM_ADMINISTRATOR: &str = "platform_administrator";
/// How long a caller may take to send a body.
const LONGEST_BODY: Duration = Duration::from_secs(30);
/// How long one request may wait for its turn and start again.
pub(crate) const LONGEST_TRY: Duration = Duration::from_secs(10);
/// How long it may take in all, also when the database is silent.
const LONGEST_REQUEST: Duration = Duration::from_secs(12);
/// Shorter than a platform waits for the answer.
const LONGEST_CHECK: Duration = Duration::from_secs(2);
const FIRST_WAIT: Duration = Duration::from_millis(2);
const LONGEST_WAIT: Duration = Duration::from_millis(50);

macro_rules! operations {
	($($id:literal => $handler:path,)*) => {
		/// The operations that this build serves.
		pub const SERVED: &[&str] = &[$($id,)*];

		fn handle<'a>(cx: &'a mut Cx<'_>) -> std::pin::Pin<Box<dyn Future<Output = Result<Reply, Fault>> + Send + 'a>> {
			match cx.call().operation.id {
				$($id => boxed(|| $handler(cx)),)*
				other => boxed(|| async move { Err(Fault::Internal(format!("{other} has no handler"))) }),
			}
		}
	};
}

operations! {
	"listTriggers" => triggers::list_triggers,
	"createTrigger" => triggers::create_trigger,
	"getTrigger" => triggers::get_trigger,
	"updateTrigger" => triggers::update_trigger,
	"deleteTrigger" => triggers::delete_trigger,
	"rotateTriggerSecret" => triggers::rotate_trigger_secret,
	"receiveHook" => triggers::receive_hook,
	"updateRuntime" => runtimes::update_runtime,
	"rotateRuntimeSecret" => runtimes::rotate_runtime_secret,
	"updateAgent" => runtimes::update_agent,
	"moveAgent" => runtimes::move_agent,
	"putAgentKey" => runtimes::put_agent_key,
	"removeAgentKey" => runtimes::remove_agent_key,
	"listInbox" => inbox::list_inbox,
	"updateInboxEntry" => inbox::update_inbox_entry,
	"watchWorkItem" => inbox::watch_work_item,
	"unwatchWorkItem" => inbox::unwatch_work_item,
	"listAudit" => inbox::list_audit,
	"listOperatorAudit" => inbox::list_operator_audit,
	"getMe" => org::get_me,
	"getMyWorkspaces" => org::get_my_workspaces,
	"findWorkspaces" => org::find_workspaces,
	"createWorkspace" => org::create_workspace,
	"getWorkspace" => org::get_workspace,
	"updateWorkspace" => org::update_workspace,
	"recoverWorkspace" => org::recover_workspace,
	"getPeriodUse" => meters::get_period_use,
	"reportSpend" => bills::report_spend,
	"getUsage" => totals::get_usage,
	"getWorkStats" => work_stats::get_work_stats,
	"getTeam" => views::get_team,
	"listMembers" => org::list_members,
	"putMember" => org::put_member,
	"removeMember" => org::remove_member,
	"listInvitations" => invitations::list_invitations,
	"createInvitation" => invitations::create_invitation,
	"revokeInvitation" => invitations::revoke_invitation,
	"previewInvitation" => invitations::preview_invitation,
	"acceptInvitation" => invitations::accept_invitation,
	"listDepartments" => teams::list_departments,
	"createDepartment" => teams::create_department,
	"getDepartment" => teams::get_department,
	"updateDepartment" => teams::update_department,
	"listProjects" => teams::list_projects,
	"createProject" => teams::create_project,
	"getProject" => teams::get_project,
	"updateProject" => teams::update_project,
	"listRuntimes" => org::list_runtimes,
	"createRuntime" => org::create_runtime,
	"getRuntime" => org::get_runtime,
	"listRuntimeConnections" => org::list_runtime_connections,
	"listConnections" => org::list_connections,
	"putConnection" => org::put_connection,
	"removeConnection" => org::remove_connection,
	"resumeConnection" => org::resume_connection,
	"seekConnection" => org::seek_connection,
	"listAgents" => org::list_agents,
	"getAgent" => org::get_agent,
	"putAgent" => org::put_agent,
	"createAgent" => org::create_agent,
	"archiveAgent" => org::archive_agent,
	"restoreAgent" => org::restore_agent,
	"listBuiltInContracts" => contracts::list_built_in_contracts,
	"listContracts" => contracts::list_contracts,
	"createContract" => contracts::create_contract,
	"getContract" => contracts::get_contract,
	"listContractVersions" => contracts::list_versions,
	"publishContractVersion" => contracts::publish,
	"getContractVersion" => contracts::get_version,
	"approveContract" => contracts::approve,
	"revokeContractApproval" => contracts::revoke,
	"listWorkItems" => work::list_work_items,
	"startContract" => contracts::runs::start,
	"getContractRun" => contracts::runs::get,
	"getContractGraph" => contracts::graph::get,
	"listContractHistory" => contracts::runs::list,
	"verifyContractRun" => contracts::verify::verify,
	"createWorkItem" => work::create_work_item,
	"getWorkItem" => work::get_work_item,
	"getWorkTree" => views::get_work_tree,
	"assignWorkItem" => work::assign_work_item,
	"updateWorkItem" => plan::update_work_item,
	"startWorkItem" => plan::start_work_item,
	"shelveWorkItem" => plan::shelve_work_item,
	"declineWorkItem" => plan::decline_work_item,
	"putBlocker" => plan::put_blocker,
	"putParticipant" => talk::put_participant,
	"removeParticipant" => talk::remove_participant,
	"removeBlocker" => plan::remove_blocker,
	"listWorkItemHistory" => plan::list_history,
	"handOffRun" => plan::hand_off_run,
	"closeWorkItem" => work::close_work_item,
	"claimWorkItem" => work::claim_work_item,
	"listRuns" => work::list_runs,
	"getRun" => work::get_run,
	"heartbeatRun" => work::heartbeat_run,
	"appendRunLog" => logs::append_run_log,
	"listRunLog" => logs::list_run_log,
	"streamRunLog" => logs::stream_run_log,
	"submitRun" => work::submit_run,
	"releaseRun" => work::release_run,
	"failRun" => work::fail_run,
	"pauseRun" => waits::pause_run,
	"resumeWorkItem" => waits::resume_work_item,
	"getAsk" => asks::get_ask,
	"createAsk" => asks::create_ask,
	"askCoordinator" => questions::ask_coordinator,
	"listAsks" => asks::list_asks,
	"cancelAsk" => asks::cancel_ask,
	"answerAsk" => work::answer_ask,
	"passAsk" => asks::pass_ask,
	"listComments" => talk::list_comments,
	"getComment" => talk::get_comment,
	"createComment" => talk::create_comment,
	"listArtifacts" => talk::list_artifacts,
	"createArtifact" => talk::create_artifact,
	"sendGuidance" => messages::send_guidance,
	"takeGuidance" => messages::take_guidance,
	"listGuidance" => messages::list_guidance,
	"listEvents" => events::list_events,
	"streamEvents" => events::stream_events,
	"streamRuntimeEvents" => events::stream_runtime_events,
	"acknowledgeEvents" => events::acknowledge_events,
	"confirmStream" => events::confirm_stream,
	"clearIdentity" => identity::clear_identity,
	"receiveIdentityEvent" => identity::receive_identity_event,
	"findPersonRecords" => erasure::find_person_records,
	"createErasure" => erasure::create_erasure,
	"listErasures" => erasure::list_erasures,
	"getErasure" => erasure::get_erasure,
	"stopWorkspace" => stops::stop_workspace,
	"resumeWorkspace" => stops::resume_workspace,
	"listStoppedWorkspaces" => stops::list_stopped_workspaces,
	"getHealth" => health,
	"getReadiness" => readiness,
}

async fn health(_: &mut Cx<'_>) -> Result<Reply, Fault> {
	Ok(Reply::empty())
}

async fn readiness(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	if cx.app.answers_by.borrow().is_some() {
		return Err(unavailable("This replica is stopping."));
	}
	// It reads like any request. A server that only greets is not enough.
	let Ok(Ok(outages)) = tokio::time::timeout(LONGEST_CHECK, outage::read(cx)).await else {
		tracing::warn!("the database does not answer");
		return Err(no_database());
	};
	if cx.app.keys.waits_for().is_some() {
		return Err(unavailable("The encryption keys are not loaded."));
	}
	if !cx.app.identity.client_counts() {
		return Err(unavailable("NyxID refuses Guild's own client, or has not answered this replica yet."));
	}
	let valkey = match &cx.app.valkey {
		Some(valkey) => valkey.answers().await,
		None => true,
	};
	let others = valkey && outages.others_take_over(cx.app.identity.nyxid().and_then(NyxId::contact));
	match (cx.app.left_to_others.swap(others, Ordering::Relaxed), others) {
		(false, true) => {
			tracing::warn!("another replica reaches NyxID and this one does not, so it takes no new calls");
		}
		(true, false) => tracing::info!("this replica takes new calls again"),
		_ => {}
	}
	if others {
		return Err(unavailable("This replica has not reached NyxID for a while, and another one does."));
	}
	let status = if valkey && cx.app.identity.answers() { ReadinessStatus::Ready } else { ReadinessStatus::Degraded };
	Reply::json(200, &Readiness { status, version: Some(CONTRACT_VERSION.to_owned()) })
}

pub fn router(app: Shared) -> Router {
	let served = OPERATIONS.iter().filter(|o| SERVED.contains(&o.id) || UNAVAILABLE.contains(&o.id));
	let router = served.fold(Router::new(), |router, operation| {
		let method = match operation.method {
			Method::Get => MethodFilter::GET,
			Method::Post => MethodFilter::POST,
			Method::Put => MethodFilter::PUT,
			Method::Patch => MethodFilter::PATCH,
			Method::Delete => MethodFilter::DELETE,
		};
		// A normal write can store even a refusal for replay or audit.
		if UNAVAILABLE.contains(&operation.id) || (!app.contracts && operation.tag == "Contracts") {
			return router.route(operation.path, on(method, contracts::unavailable));
		}
		let serve = move |State(app): State<Shared>, path: RawPathParams, request: Request| async move {
			let path = path.iter().map(|(name, value)| (name.to_owned(), value.to_owned())).collect();
			boxed(|| serve(app, operation, path, request)).await
		};
		router.route(operation.path, on(method, serve))
	});
	#[cfg(feature = "mock")]
	let router = match app.identity {
		crate::auth::Identity::Development(_) => {
			router.route("/mock/organization-memberships", axum::routing::put(pretend))
		}
		_ => router,
	};
	let router = if app.board.is_some() {
		let auth = Router::new()
			.route("/auth/sign-in", get(board::sign_in))
			.route("/auth/callback", get(board::callback))
			.route("/auth/session", get(board::session))
			.route("/auth/sign-out", post(board::sign_out))
			.layer(from_fn_with_state(app.clone(), serve_auth));
		router.merge(auth).fallback(board::page)
	} else {
		router.fallback(unknown)
	};
	let router = router.method_not_allowed_fallback(unknown);
	router.layer(map_response_with_state(app.clone(), send_elsewhere)).with_state(app)
}

/// A caller that keeps its connection could write a request at the moment when a stopping replica closes it. And as
/// long as it keeps one to a replica that alone does not reach NyxID, it never comes to another replica.
async fn send_elsewhere(State(app): State<Shared>, mut response: Response) -> Response {
	if app.answers_by.borrow().is_some() || app.left_to_others.load(Ordering::Relaxed) {
		response.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
	}
	response
}

/// Leave a commit the same time as after the last try of an ordinary request.
pub(crate) fn may_write(app: &App) -> Result<(), Fault> {
	if app.answers_by.borrow().is_some_and(|by| Instant::now() + (LONGEST_REQUEST - LONGEST_TRY) >= by) {
		return Err(unavailable("This replica is stopping."));
	}
	Ok(())
}

pub(crate) fn may_start(app: &App, operation: &Operation, writes: bool) -> Result<(), Fault> {
	if matches!(operation.output, Output::Stream(_)) && *app.draining.borrow() {
		return Err(unavailable("This replica is stopping."));
	}
	if writes {
		may_write(app)?;
	}
	Ok(())
}

async fn before_stop<T>(app: &App, work: impl Future<Output = Result<T, Fault>>) -> Result<T, Fault> {
	if app.answers_by.borrow().is_some_and(|by| Instant::now() >= by) {
		return Err(unavailable("This replica is stopping."));
	}
	let last_answer = async {
		let mut stopping = app.answers_by.subscribe();
		let Some(by) = stopping.wait_for(Option::is_some).await.ok().and_then(|by| *by) else { return };
		tokio::time::sleep_until(by.into()).await;
	};
	tokio::select! {
		biased;
		result = work => result,
		() = last_answer => Err(unavailable("The request did not finish before the replica stopped.")),
	}
}

async fn serve_auth(State(app): State<Shared>, request: Request, next: Next) -> Response {
	let started = Instant::now();
	let outcome = before_stop(&app, async {
		if matches!(request.uri().path(), "/auth/callback" | "/auth/sign-out") {
			may_write(&app)?;
		}
		Ok(next.run(request).await)
	});
	match outcome.await {
		Ok(response) => response,
		Err(fault) => {
			let id = new_request_id();
			let response = respond(Err(fault), &id);
			observe("board", &id, response.status(), started, None);
			response
		}
	}
}

/// Says what the stand-in for NyxID answers about one person.
#[cfg(feature = "mock")]
async fn pretend(State(app): State<Shared>, body: Bytes) -> StatusCode {
	#[derive(serde::Deserialize)]
	#[serde(deny_unknown_fields)]
	struct Said {
		organization_id: String,
		subject: String,
		role: Option<guild_contract::org::OrganizationRole>,
	}
	let (Some(memberships), Ok(said)) = (app.identity.memberships(), serde_json::from_slice::<Said>(&body)) else {
		return StatusCode::BAD_REQUEST;
	};
	let check = crate::memberships::Check { organization_id: said.organization_id, subject: said.subject };
	memberships.pretend(check, said.role);
	StatusCode::NO_CONTENT
}

pub(crate) async fn unknown() -> Response {
	answer(Err(refuse(ErrorCode::NotFound, "This build does not serve this operation.")))
}

/// The answer to a request that is no operation of the contract.
pub(crate) fn answer(outcome: Result<Reply, Fault>) -> Response {
	let id = new_request_id();
	if let Err(Fault::Internal(why)) = &outcome {
		tracing::error!(request_id = id, why, "a request failed");
	}
	respond(outcome, &id)
}

fn new_request_id() -> String {
	random::<16>().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Where the request came from. None if the settings do not say how Guild can know that.
pub(crate) fn address(app: &App, request: &Parts) -> Option<IpAddr> {
	match app.address_position? {
		0 => Some(request.extensions.get::<ConnectInfo<Peer>>()?.0.0.ip()),
		// A caller can put any address before those that the proxies add.
		position => {
			let all = request.headers.get_all("x-forwarded-for").iter().rev();
			let all = all.filter_map(|value| value.to_str().ok()).flat_map(|value| value.rsplit(','));
			all.map(str::trim).nth(position - 1)?.parse().ok()
		}
	}
}

/// What GitHub calls a message in its list of those that it sent. A sender without the secret can write anything
/// there, so only what looks like an id counts.
fn delivery(headers: &HeaderMap) -> Option<String> {
	let id = headers.get("x-github-delivery")?.to_str().ok()?;
	let fits = id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit() || byte == b'-');
	fits.then(|| id.to_owned())
}

async fn serve(
	app: Shared,
	operation: &'static Operation,
	path: BTreeMap<String, String>,
	request: Request,
) -> Response {
	let started = Instant::now();
	let request_id = new_request_id();
	let (parts, body) = request.into_parts();
	let delivery = (operation.id == "receiveHook").then(|| delivery(&parts.headers)).flatten();
	let outcome = async {
		let body = tokio::time::timeout(LONGEST_BODY, to_bytes(body, MAX_BODY)).await;
		let body = body.map_err(|_| refuse(ErrorCode::InvalidRequest, "The body did not arrive in 30 seconds."))?;
		let body = body.map_err(|_| refuse(ErrorCode::PayloadTooLarge, "The body is over 1 MiB."))?;
		boxed(|| run(&app, operation, path, parts, body, &request_id)).await
	};
	let outcome = before_stop(&app, outcome).await;
	if let Err(Fault::Internal(why)) = &outcome {
		tracing::error!(operation = operation.id, request_id, why, "a request failed");
	}
	let (outcome, content) = match outcome {
		Ok((reply, content)) => (Ok(reply), content),
		Err(fault) => (Err(fault), Content::Nothing),
	};
	let mut response = respond(outcome, &request_id);
	content.answer(&mut response);
	if operation.id == "getReadiness"
		&& let Ok(value) = HeaderValue::from_str(&VERSION)
	{
		response.headers_mut().insert("x-guild-version", value);
	}
	observe(operation.id, &request_id, response.status(), started, delivery);
	response
}

fn observe(operation: &'static str, request_id: &str, status: StatusCode, started: Instant, delivery: Option<String>) {
	let milliseconds = started.elapsed().as_millis() as u64;
	let code = status.as_str().to_owned();
	metrics::counter!("guild_requests_total", "operation" => operation, "status" => code).increment(1);
	metrics::histogram!("guild_request_seconds", "operation" => operation).record(started.elapsed());
	let status = status.as_u16();
	if matches!(operation, "getHealth" | "getReadiness") && status < 400 {
		// A platform asks every few seconds.
		tracing::debug!(operation, request_id, status, milliseconds, "request");
	} else {
		tracing::info!(operation, request_id, status, milliseconds, delivery, "request");
	}
}

async fn run(
	app: &Shared,
	operation: &'static Operation,
	path: BTreeMap<String, String>,
	parts: Parts,
	body: Bytes,
	request_id: &str,
) -> Result<(Reply, Content), Fault> {
	let received = Instant::now();
	may_start(app, operation, operation.method != Method::Get)?;
	let streams = matches!(operation.output, Output::Stream(_));
	let for_runtime = operation.id == "streamRuntimeEvents";
	if streams && app.places.full(app.limits.streams, for_runtime) {
		// Those who find no room ask again and again. Checked here, they use up no limit that others need.
		return Err(Fault::Full);
	}
	app.unread.takes(operation).map_err(Full::refuse)?;
	let from = address(app, &parts);
	let query = parts.uri.query().unwrap_or_default().to_owned();
	let mut headers = parts.headers;
	let mut session = None;
	let caller = match operation.access {
		Access::Public | Access::Signed => Caller {
			subject: String::new(),
			app: None,
			name: Called::Nothing,
			person_present: false,
			operator: false,
			product: false,
			expires: None,
			agent_key: None,
			confirmed: None,
		},
		_ => {
			// `getMe` says whether a person is signed in, and only a fresh answer from NyxID shows that.
			session = board::sign_in_by_cookie(app, &mut headers, operation.method != Method::Get).await?;
			let fresh = operation.method != Method::Get || operation.person || operation.id == "getMe";
			let workspace = path.get("workspace_id").map_or("", String::as_str);
			let counts = Counts { app, workspace, operation };
			let caller = app.identity.verify(&headers, from, fresh, Some(&counts)).await?;
			if let Some(session) = &session {
				board::check_person(app, session, &caller).await?;
			}
			caller
		}
	};
	let place = streams.then(|| Place::take(app, &caller, for_runtime)).transpose()?;
	let profile = match operation.id {
		"getMyWorkspaces" if caller.person_present => app.identity.profile(&headers).await?,
		_ => None,
	};
	let arrived = jiff::Timestamp::now().round(jiff::Unit::Millisecond).map_err(Fault::internal)?;
	let request_id = request_id.to_owned();
	let call = Call {
		uri: parts.uri,
		operation,
		path,
		query,
		headers,
		body,
		caller,
		asked_name: Default::default(),
		log_runtime_refusal: std::sync::Once::new(),
		session,
		profile,
		received,
		counted: Default::default(),
		asking: Default::default(),
		request_id,
		arrived,
		audit_id: crate::vault::new_id(arrived),
	};
	let reply = tokio::time::timeout(LONGEST_REQUEST, boxed(|| perform(app, &call))).await;
	let mut reply = reply.unwrap_or_else(|_| {
		if call.asking.load(Ordering::Relaxed) {
			tracing::warn!(operation = operation.id, call.request_id, "NyxID did not answer in time");
			return Err(Missing::Silent.into());
		}
		Err(Fault::Unreachable)
	});
	if let Err(Fault::Refused(refusal)) = &mut reply
		&& refusal.code == ErrorCode::PersonRequired
	{
		refusal.approvable_on_page.get_or_insert_with(|| RequestOperation::named(operation.id).is_some());
	}
	if matches!(reply, Err(Fault::Unreachable)) {
		tracing::warn!(operation = operation.id, call.request_id, "the database does not answer");
		return Err(no_database());
	}
	let mut reply = reply?;
	let content = match (reply.stream.take(), place, reply.body.take()) {
		(Some(opening), Some(place), _) => Content::Stream {
			id: match &opening {
				Opening::Runtime { stream_id, .. } => Some(stream_id.to_string()),
				Opening::Workspace { .. } | Opening::Log { .. } => None,
			},
			body: streams::start(app.clone(), call, opening, place),
		},
		(_, _, Some(text)) => {
			// A change is made already, so its answer goes out.
			if operation.method == Method::Get {
				app.unread.has_room(&call, text.len()).map_err(Full::refuse)?;
			}
			Content::Text(app.unread.keep(&call.caller, text))
		}
		_ => Content::Nothing,
	};
	Ok((reply, content))
}

enum Content {
	Nothing,
	Text(Bytes),
	Stream { id: Option<String>, body: Body },
}

impl Content {
	fn answer(self, response: &mut Response) {
		let (id, body) = match self {
			Self::Nothing => return,
			Self::Text(text) => return *response.body_mut() = text.into(),
			Self::Stream { id, body } => (id, body),
		};
		*response.body_mut() = body;
		let headers = response.headers_mut();
		headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
		// Some proxies collect an answer before they pass it on, unless this says no.
		headers.insert(HeaderName::from_static("x-accel-buffering"), HeaderValue::from_static("no"));
		if let Some(id) = id.and_then(|id| HeaderValue::from_str(&id).ok()) {
			headers.insert(HeaderName::from_static("stream-id"), id);
		}
	}
}

/// Waits for an answer of NyxID, and lets the request know what it waits for.
async fn asking<T>(call: &Call, question: impl Future<Output = T>) -> T {
	call.asking.store(true, Ordering::Relaxed);
	let said = question.await;
	call.asking.store(false, Ordering::Relaxed);
	said
}

async fn perform(app: &Shared, call: &Call) -> Result<Reply, Fault> {
	let operation = call.operation;
	if operation.person && !call.caller.person_present && call.caller.approved_request().is_none() {
		let refusal = refuse(ErrorCode::PersonRequired, "Sign in as a person to do this.");
		boxed(|| record_denial(app, call, ErrorCode::PersonRequired)).await?;
		return Err(refusal);
	}
	if let Err((code, why)) = confirmed::fits(call) {
		if denies_access(call, code) {
			boxed(|| record_denial(app, call, code)).await?;
		}
		return Err(refuse(code, why));
	}
	if call.caller.agent_key.is_some() && !call.path.contains_key("workspace_id") {
		return Err(refuse(ErrorCode::Forbidden, "An agent key works only inside a workspace."));
	}
	for name in ["external_id", "subject"] {
		if call.path.get(name).is_some_and(|value| value.chars().count() > LONGEST_NAME) {
			return Err(Fault::field(name, format!("is 1 to {LONGEST_NAME} characters")));
		}
	}
	let replay = replay_key(call)?;
	let gives_up = Instant::now() + LONGEST_TRY;
	let mut wait = FIRST_WAIT;
	let too_long = |_| unavailable("Too many changes are waiting. Try again.");
	let mut contested = BTreeSet::<Key>::new();
	// Everyone takes these in the same order, first the beat, then the workspace, then the runs.
	let beat = (operation.id == "heartbeatRun").then(|| call.path.get("run_id")).flatten();
	let _beat = match beat {
		Some(run) => {
			let waits = tokio::time::timeout_at(gives_up.into(), app.turns.take_beat(run));
			Some(waits.await.map_err(too_long)?)
		}
		None => None,
	};
	let mut turn = None;
	// A claim looks at other work too, and never waits for NyxID because of that.
	let mut asks = operation.id != "claimWorkItem";
	// Each question is about all that the rounds so far missed. A slow answer would otherwise come when the one
	// before it is too old. The request can do without what it only wishes to know.
	let (mut needs, mut wishes) = (BTreeSet::new(), BTreeSet::new());
	loop {
		// A heartbeat seldom writes the workspace, so it queues there only if it lost with that.
		let queues = operation.method != Method::Get
			&& (beat.is_none() || contested.iter().any(|(kind, _)| *kind == WorkspaceDoc::NAME));
		if let Some(workspace) = call.path.get("workspace_id").filter(|_| queues && turn.is_none()) {
			let in_time = tokio::time::timeout_at(gives_up.into(), take_turn(app, call, workspace)).await;
			turn = in_time.map_err(too_long)?;
		}
		let lost_before = turn.is_some() && wait > FIRST_WAIT;
		let outcome = {
			// A heartbeat and whoever ends its run take turns, one attempt each.
			let ends = contested.iter().filter(|(kind, _)| *kind == RunDoc::NAME).map(|(_, key)| key.as_str());
			let ends = ends.filter_map(|key| key.rsplit('/').next());
			let waits =
				tokio::time::timeout_at(gives_up.into(), app.turns.take_runs(ends.chain(beat.map(|run| &**run))));
			let _runs = waits.await.map_err(too_long)?;
			boxed(|| attempt(app, call, replay.as_ref(), lost_before, asks, &mut contested, &mut turn)).await
		};
		match outcome {
			Err(Fault::Conflict | Fault::Unreachable) if Instant::now() < gives_up => {
				let jitter = u64::from(random::<1>()[0]) * wait.as_micros() as u64 / 255;
				tokio::time::sleep(Duration::from_micros(jitter)).await;
				wait = (wait * 2).min(LONGEST_WAIT);
			}
			Err(Fault::Membership(checks)) if Instant::now() < gives_up => {
				// Others in this workspace go on meanwhile.
				turn = None;
				needs.extend(checks);
				asking(call, learn(app, Some(call), &needs)).await?;
			}
			Err(Fault::Wish(checks)) => {
				turn = None;
				wishes.extend(checks);
				let all = needs.union(&wishes).cloned().collect();
				let question = tokio::time::timeout_at(gives_up.into(), learn(app, Some(call), &all));
				asks = !silent(app) && asking(call, question).await.is_ok_and(|said| said.is_ok());
			}
			Err(Fault::People(people)) if Instant::now() < gives_up => {
				asking(call, learn_people(app, &people)).await?;
			}
			Err(Fault::Name) if call.asked_name.get().is_none() => {
				let _ = call.asked_name.set(asking(call, app.identity.name(&call.headers)).await);
			}
			Err(Fault::Membership(_) | Fault::People(_) | Fault::Name) => return Err(Missing::Silent.into()),
			Err(Fault::Conflict) => return Err(unavailable("Too many changes happened at once. Try again.")),
			Err(Fault::Unreachable) => return Err(Fault::Unreachable),
			Err(fault) => {
				if let Fault::Refused(refusal) = &fault
					&& denies_access(call, refusal.code)
				{
					boxed(|| record_denial(app, call, refusal.code)).await?;
				}
				return Err(fault);
			}
			Ok(reply) => return Ok(reply),
		}
	}
}

/// A place in the queue of a workspace. A claim also goes first for its work item.
struct Turn<'a> {
	_lead: Option<RwLockWriteGuard<'a, ()>>,
	_place: MutexGuard<'a, ()>,
}

/// None for a claim that waited for another one of the same work item. Most often it only has to see that
/// the item is gone, and for that it needs no place in the queue.
async fn take_turn<'a>(app: &'a Shared, call: &Call, workspace: &str) -> Option<Turn<'a>> {
	let lead = match call.path.get("work_item_id").filter(|_| call.operation.id == "claimWorkItem") {
		Some(item) => Some(app.turns.lead(item).await?),
		None => None,
	};
	Some(Turn { _lead: lead, _place: app.turns.take(workspace).await })
}

struct ReplayKey {
	key: String,
	fingerprint: String,
}

/// The caller is the subject together with `Acting-As`. Everything else that changes what the request
/// means is part of the request.
fn replay_key(call: &Call) -> Result<Option<ReplayKey>, Fault> {
	if !matches!(call.operation.repeat, Repeat::Key | Repeat::KeyAndRevision)
		&& call.caller.approved_request().is_none()
	{
		return Ok(None);
	}
	let bytes = |name: &str| call.headers.get(name).map_or(&b""[..], HeaderValue::as_bytes);
	let sent = bytes("idempotency-key");
	if sent.is_empty() {
		return Err(refuse(ErrorCode::PreconditionRequired, "`Idempotency-Key` is required."));
	}
	if sent.len() > 255 || !sent.iter().all(u8::is_ascii_graphic) {
		return Err(Fault::field("Idempotency-Key", "is 1 to 255 visible ASCII characters"));
	}
	let workspace = call.path.get("workspace_id").map_or("", String::as_str);
	let path = serde_json::to_vec(&call.path).map_err(Fault::internal)?;
	Ok(Some(ReplayKey {
		key: sha256(&[workspace.as_bytes(), call.caller.subject.as_bytes(), bytes("acting-as"), sent]),
		fingerprint: sha256(&[
			call.operation.id.as_bytes(),
			&path,
			call.query.as_bytes(),
			&call.body,
			bytes("if-match"),
			bytes("acting-run"),
			bytes("fencing-token"),
		]),
	}))
}

/// `contested` is what the attempts before wanted to write. A lost attempt adds to it and never takes away,
/// because the next one can also lose while it takes these.
async fn attempt(
	app: &Shared,
	call: &Call,
	replay: Option<&ReplayKey>,
	lost_before: bool,
	asks: bool,
	contested: &mut BTreeSet<Key>,
	turn: &mut Option<Turn<'_>>,
) -> Result<Reply, Fault> {
	let held: Vec<Key> = contested.iter().filter(|_| lost_before).cloned().collect();
	let mut cx = Cx::begin_holding(app, Some(call), &held).await?;
	// It may have waited long for its place.
	app.unread.may_begin(call).map_err(Full::refuse)?;
	cx.asks = asks;
	confirmed::body(&cx)?;
	if let Some(replay) = replay
		&& let Some(stored) = cx.tx.get::<ReplayDoc>(&replay.key).await?
		&& cx.now_ms() - stored.created_ms < REPLAY_MS
	{
		let reply = boxed(|| repeat(&mut cx, replay, stored)).await?;
		// The commit waits until most of the database has what was read, so a new primary cannot lose it.
		cx.commit().await?;
		return Ok(reply);
	}
	let mut outcome = handle(&mut cx).await;
	if outcome.is_ok() {
		// Not every handler enters the workspace, but each one loads it before it changes something there.
		outcome = cx.may_go_on().and(outcome);
	}
	if outcome.is_ok() {
		boxed(|| cx.settle_all()).await?;
	}
	contested.extend(cx.contested());
	let Some(replay) = replay else {
		let reply = outcome?;
		record(&mut cx, AuditOutcome::Allowed).await?;
		cx.commit().await?;
		return Ok(reply);
	};
	match outcome {
		Ok(reply) => {
			let token_free = match call.operation.id {
				"createInvitation" => reply.body.as_deref().map(invitations::without_token).transpose()?,
				_ => None,
			};
			let body = token_free.as_deref().or(reply.body.as_deref());
			remember(&mut cx, replay, reply.status, body, reply.run_id.clone()).await?;
			record(&mut cx, AuditOutcome::Allowed).await?;
			cx.commit().await?;
			Ok(reply)
		}
		Err(Fault::Refused(refusal)) if stays(&cx, refusal.code) => {
			drop(cx);
			// What follows touches nothing that others write.
			*turn = None;
			let code = refusal.code;
			let problem = refusal.problem(&call.request_id);
			let body = serde_json::to_string(&problem).map_err(Fault::internal)?;
			let mut cx = Cx::begin(app, Some(call)).await?;
			let other = cx.tx.get::<ReplayDoc>(&replay.key).await?;
			if other.is_some_and(|d| cx.now_ms() - d.created_ms < REPLAY_MS) {
				return Err(Fault::Conflict);
			}
			remember(&mut cx, replay, problem.status, Some(&body), None).await?;
			cx.commit().await?;
			if denies_access(call, code) {
				boxed(|| record_denial(app, call, code)).await?;
			}
			Ok(Reply { status: problem.status, body: Some(body), run_id: None, stream: None })
		}
		Err(fault) => Err(fault),
	}
}

/// Whether a repeat gets this refusal again. One about the sign-in says nothing about the request, so whoever signs
/// in anew can send it again with the same key.
fn stays(cx: &Cx<'_>, code: ErrorCode) -> bool {
	code.status() < 429
		&& !matches!(code, ErrorCode::Unauthenticated | ErrorCode::PersonRequired)
		&& !cx.runtime_app_refused
		&& (code == ErrorCode::NotFound || !cx.held_back())
}

async fn remember(
	cx: &mut Cx<'_>,
	replay: &ReplayKey,
	status: u16,
	body: Option<&str>,
	run_id: Option<(WorkspaceId, RunId)>,
) -> Result<(), Fault> {
	let call = cx.call();
	let body = body.filter(|body| run_id.is_none() || body.len() <= LARGEST_KEPT);
	let doc = ReplayDoc {
		key: replay.key.clone(),
		fingerprint: replay.fingerprint.clone(),
		status,
		sealed_body: cx.app.keys.seal::<ReplayDoc>(&replay.key, body.unwrap_or_default())?,
		run_id,
		created_ms: cx.now_ms(),
		workspace_id: match call.path.get("workspace_id") {
			Some(id) => WorkspaceId::try_from(id.clone()).ok(),
			None => (call.operation.id == "createWorkspace" && status < 300).then(|| cx.workspace_id()),
		},
		by: Some(erasure::by(&call.caller.subject)),
	};
	cx.tx.put(&doc).await
}

async fn repeat(cx: &mut Cx<'_>, replay: &ReplayKey, stored: ReplayDoc) -> Result<Reply, Fault> {
	if stored.fingerprint != replay.fingerprint {
		return Err(refuse(ErrorCode::IdempotencyConflict, "This key was used for a different request."));
	}
	if stored.status < 300 {
		if cx.call().path.contains_key("workspace_id") {
			may_still(cx).await?;
		} else if cx.call().caller.approved_request().is_some() {
			match cx.call().operation.id {
				"createRuntime" => {
					org::check_visibility(cx, cx.body::<guild_contract::runtime::CreateRuntime>()?.visibility)?;
				}
				"rotateRuntimeSecret" => {
					cx.owned_runtime().await?;
				}
				_ => {}
			}
		}
	}
	if let Some((workspace, run)) = &stored.run_id {
		let run: Option<RunDoc> = cx.tx.get(&within(workspace, run)).await?;
		if run.is_none_or(|d| d.run.state != RunState::Active) {
			return Err(refuse(ErrorCode::StaleFence, "The run that this claim started has ended."));
		}
	}
	let body = cx.app.keys.open::<ReplayDoc>(&cx.app.store, &stored.key, &stored.sealed_body).await?;
	if body.is_empty()
		&& let Some((_, run)) = &stored.run_id
	{
		return crate::work::brief_again(cx, run).await;
	}
	if cx.call().operation.id == "createInvitation" && stored.status < 300 {
		return invitations::with_new_token(cx, &body).await;
	}
	Ok(Reply { status: stored.status, body: Some(body).filter(|b| !b.is_empty()), run_id: None, stream: None })
}

/// Whoever lost their access or their role since then does not get the first answer again.
async fn may_still(cx: &mut Cx<'_>) -> Result<(), Fault> {
	let operation = cx.call().operation;
	if let Some(request) = cx.call().caller.approved_request() {
		match request.operation {
			RequestOperation::UpdateTrigger => return cx.own_trigger().await.map(drop),
			RequestOperation::CreateAgent => {
				let member = cx.enter_as(Role::Member).await?;
				let body: guild_contract::runtime::CreateAgent = cx.body()?;
				return org::scopes_of_itself(&member, body.agent.scopes, &[]).map(drop);
			}
			_ => {}
		}
	}
	if operation.id == "startContract" {
		return work::can_create_root(&cx.enter().await?);
	}
	if matches!(operation.id, "createContract" | "publishContractVersion") {
		return contracts::author(cx).await.map(drop);
	}
	let least = match operation.access {
		// It makes the caller a member, and tells no more than the workspace that they joined.
		Access::Subject => return Ok(()),
		_ if ["resumeConnection", "seekConnection"].contains(&operation.id) => {
			return org::managed_connection(cx).await.map(drop);
		}
		Access::Admin => Role::Admin,
		Access::Member | Access::Worker => Role::Member,
		// enter checks the role for planning, answering an ask and guiding the worker.
		_ => Role::Viewer,
	};
	match cx.enter().await? {
		Who::Member(member) if member.role < least => Err(org::forbidden("Your role no longer allows this.")),
		_ => Ok(()),
	}
}

fn manages_access(operation: &Operation) -> bool {
	operation.person
		|| matches!(
			operation.id,
			"putAgent"
				| "archiveAgent"
				| "createProject"
				| "updateProject"
				| "resumeConnection"
				| "seekConnection"
				| "findWorkspaces"
				| "findPersonRecords"
		)
}

/// Whether this refusal goes on record. Of a change to work, only its limits are access.
fn denies_access(call: &Call, code: ErrorCode) -> bool {
	manages_access(call.operation)
		|| code == ErrorCode::PersonRequired
		|| call.operation.id == "updateWorkItem"
			&& serde_json::from_slice::<serde_json::Value>(&call.body).is_ok_and(|body| body.get("limits").is_some())
}

/// Writes who changed access, in the transaction that changed it.
async fn record(cx: &mut Cx<'_>, outcome: AuditOutcome) -> Result<(), Fault> {
	let call = cx.call();
	let manages = manages_access(call.operation)
		|| call.operation.id == "answerAsk"
		|| outcome == AuditOutcome::Denied
		|| !cx.changed_fields.is_empty();
	if !manages {
		return Ok(());
	}
	let workspace_id = call.path.get("workspace_id").and_then(|id| WorkspaceId::try_from(id.clone()).ok());
	let by_operator = call.operation.access == Access::Operator;
	let names = [
		"invitation_id",
		"subject",
		"agent_id",
		"runtime_id",
		"department_id",
		"project_id",
		"contract_id",
		"trigger_id",
		"ask_id",
		"work_item_id",
		"workspace_id",
	];
	let in_path = || names.iter().find_map(|name| call.path.get(*name)).cloned();
	let target = cx.target.clone().or_else(in_path).unwrap_or_default();
	let record = AuditRecord {
		// A second run of the same request replaces the record of the first.
		id: call.audit_id.clone(),
		// The list is in the order of the ids, so both have to name the same moment.
		at: Timestamp(call.arrived),
		actor: Some(cx.actor.clone()).filter(|actor| *actor != Actor::System),
		subject: call.caller.subject.clone(),
		app: call.caller.app.clone(),
		operation: call.operation.id.to_owned(),
		target,
		request_id: call.request_id.clone(),
		outcome,
		fields: cx.changed_fields.clone(),
		moved: cx.moved.clone(),
		owner_change: cx.owner_change.clone(),
		reason: cx.reason.clone(),
		confirmation: call.caller.confirmed.as_ref().map(Approved::confirmation),
	};
	if !by_operator {
		return cx.tx.put(&AuditDoc { workspace_id, record }).await;
	}
	if workspace_id.is_some() && !cx.changed_fields.is_empty() {
		let mut told = record.clone();
		(told.id, told.subject) = (new_id(call.arrived), PLATFORM_ADMINISTRATOR.to_owned());
		told.app = None;
		cx.tx.put(&AuditDoc { workspace_id, record: told }).await?;
	}
	cx.tx.put(&AuditDoc { workspace_id: None, record }).await
}

/// Whether the caller is or was in the workspace in the path, or runs the runtime that is connected there.
async fn has_a_place(cx: &mut Cx<'_>) -> Result<bool, Fault> {
	let call = cx.call();
	let Some(workspace) = call.path.get("workspace_id") else { return Ok(true) };
	let Ok(workspace) = &WorkspaceId::try_from(workspace.clone()) else { return Ok(false) };
	if let Some(key) = &call.caller.agent_key {
		return Ok(cx.by_key(key).await.is_ok());
	}
	let subject = &call.caller.subject;
	if cx.tx.get::<MemberDoc>(&within(workspace, subject)).await?.is_some() {
		return Ok(true);
	}
	let named = call.path.get("runtime_id").cloned();
	let acting = call.headers.get("acting-as").and_then(|value| value.to_str().ok()).map(str::to_owned);
	for id in named.into_iter().chain(acting) {
		let runtime = match cx.tx.get::<AgentDoc>(&within(workspace, &id)).await? {
			Some(doc) => doc.agent.runtime_id.to_string(),
			None => id,
		};
		if cx.tx.get::<ConnectionDoc>(&within(workspace, &runtime)).await?.is_some_and(|doc| doc.connected)
			&& cx.tx.get::<RuntimeDoc>(&runtime).await?.is_some_and(|doc| doc.belongs_to(subject))
		{
			return Ok(true);
		}
	}
	Ok(false)
}

async fn record_denial(app: &Shared, call: &Call, code: ErrorCode) -> Result<(), Fault> {
	let mut cx = Cx::begin(app, Some(call)).await?;
	// A stranger learns nothing about the workspace, and writes nothing into it. Only `forbidden` says that
	// Guild knows the caller here. Every other refusal can come before Guild looks at who asks, and so can any
	// refusal of a token for one answer.
	let known = code == ErrorCode::Forbidden && call.caller.confirmed.is_none();
	if !known && !has_a_place(&mut cx).await? {
		return Ok(());
	}
	record(&mut cx, AuditOutcome::Denied).await?;
	cx.commit().await
}

fn respond(outcome: Result<Reply, Fault>, request_id: &str) -> Response {
	let wait = match &outcome {
		Err(Fault::Limited { wait, .. }) => wait.as_millis().div_ceil(1000).max(1),
		// The streams of a replica rarely end, and each new try costs it something.
		Err(Fault::Full) => 5,
		_ => 1,
	};
	let reply = outcome.unwrap_or_else(|fault| {
		let refusal = match fault {
			Fault::Refused(refusal) => refusal,
			Fault::Unreachable => refused(ErrorCode::Unavailable, "The database does not answer."),
			Fault::Membership(_) | Fault::Wish(_) | Fault::People(_) | Fault::Name => {
				refused(ErrorCode::IdentityUnavailable, "NyxID did not say who belongs here.")
			}
			Fault::Limited { limit, why, .. } => {
				let mut refusal = refused(ErrorCode::RateLimited, why);
				refusal.limit = Some(limit);
				refusal
			}
			Fault::Conflict => refused(ErrorCode::Unavailable, "Too many changes happened at once."),
			Fault::Full => refused(ErrorCode::Unavailable, "This replica has as many open streams as it takes."),
			Fault::Internal(_) => refused(ErrorCode::Internal, "Something went wrong here. Quote the request id."),
		};
		let problem = refusal.problem(request_id);
		let body = serde_json::to_string(&problem).unwrap_or_default();
		Reply { status: problem.status, body: Some(body), run_id: None, stream: None }
	});
	let mut response = Response::new(reply.body.map_or_else(Body::empty, Body::from));
	*response.status_mut() = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
	let headers = response.headers_mut();
	let kind = if reply.status < 400 { "application/json" } else { "application/problem+json" };
	if reply.status != 204 {
		headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
	}
	headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
	if let Ok(id) = HeaderValue::from_str(request_id) {
		headers.insert(HeaderName::from_static("x-request-id"), id);
	}
	if matches!(reply.status, 429 | 503) {
		headers.insert(header::RETRY_AFTER, HeaderValue::from(wait as u64));
	}
	response
}

fn refused(code: ErrorCode, why: &str) -> Box<crate::fault::Refusal> {
	match refuse(code, why) {
		Fault::Refused(refusal) => refusal,
		_ => unreachable!("`refuse` makes a refusal"),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Operations of the contract that no Guild serves yet, and so the mock neither. Name each with its reason.
	const NOT_SERVED: &[&str] = &[];

	#[test]
	fn every_operation_of_the_contract_is_served() {
		let served: BTreeSet<_> = SERVED.iter().chain(UNAVAILABLE).chain(NOT_SERVED).copied().collect();
		assert_eq!(served, OPERATIONS.iter().map(|operation| operation.id).collect());
		assert_eq!(served.len(), SERVED.len() + UNAVAILABLE.len() + NOT_SERVED.len(), "an operation is named twice");
	}
}
