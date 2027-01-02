//! Removes who a person was from one workspace, or removes the whole workspace.
//!
//! The request itself already takes the identity away, so nobody can enter as this person any more. The
//! rest follows in small steps. Each step finds what is left by itself, so the work can stop anywhere and
//! begin again, also on a database that was restored from a backup.

use std::{
	collections::{BTreeMap, BTreeSet},
	time::Duration,
};

use guild_contract::{
	ask::{Answer, Ask, AskBody},
	common::*,
	erasure::*,
	error::ErrorCode,
	event::{EventBody, WorkUpdated},
	ids::*,
	inbox::OwnerChange,
	org::*,
	runtime::*,
	trigger::TriggerSource,
	work::*,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{
	app::{App, Shared},
	background::{ATTEMPT_MS, drained, elsewhere, in_time, interval, report},
	boxed::boxed,
	cx::{Cx, ENOUGH_BYTES, Pages, Reply},
	docs::*,
	erasure_list::ErasureList,
	fault::{Fault, not_found, refuse, unavailable},
	kept_out::keep_out,
	org::{disconnect, forbidden, leave, member_changed, next, workspace_changed},
	store::{Doc, Part, Query, Tx},
};

/// Stands before the member id in the place of a subject. No sign-in gives such a subject.
pub const ERASED: &str = "erased:";
const GONE: &str = "Erased";
/// While an erasure is open.
const LOOK: Duration = Duration::from_secs(1);
const LOOK_FOR_NEW: Duration = Duration::from_secs(5);
/// After a step that failed.
const REST: Duration = Duration::from_secs(10);
/// What Guild remembers of a sign-in ends by itself before this, also if nobody could clear it.
const CLEARED_MS: i64 = 90_000;
const AT_ONCE: usize = 100;
/// One workspace brings its connections along.
const ITEMS_AT_ONCE: usize = 10;
/// Parts of a log can hold a lot of text.
const LOGS_AT_ONCE: usize = 4;
const TRIES: u32 = 10;
/// How far a workspace's event numbers go up if the clock is behind them, which a right clock never is.
const FAR: u64 = 1_000_000_000_000;
/// Requests go first.
const BREATH: Duration = Duration::from_millis(10);
/// The fields of a work item that hold text.
const TEXT: [&str; 8] =
	["title", "goal", "acceptance_criteria", "expected_values", "labels", "resources", "input", "extensions"];

/// Does one transaction, again if someone else changed the same meanwhile. It is a macro because the
/// compiler cannot tell yet that the future of such a closure may move to another thread.
macro_rules! step {
	($job:expr, $workspace:expr, |$cx:ident| $work:expr) => {{
		let workspace: Option<&WorkspaceId> = $workspace;
		let mut tries = 1;
		loop {
			let once = boxed(|| async {
				let mut cx = begin_step($job.app, workspace, tries > 1).await?;
				let $cx = &mut cx;
				let done: Result<_, Fault> = async { $work }.await;
				let done = done?;
				if cx.tx.wrote() {
					boxed(|| cx.commit()).await?;
				}
				Ok(done)
			});
			match in_time(once).await {
				Err(Fault::Conflict) if tries < TRIES => tries += 1,
				done => break done,
			}
			tokio::time::sleep(BREATH * tries).await;
		}
	}};
}

/// Does this with every document that the query finds, a few in each transaction, and fewer if they are large.
macro_rules! each {
	($job:expr, $workspace:expr, $query:expr, $at_once:expr, |$cx:ident, $doc:ident: $kind:ty| $work:expr) => {{
		let query: Query = $query.limit($at_once);
		let mut after: Option<String> = None;
		loop {
			let next = step!($job, $workspace, |cx| {
				let part = cx.tx.find_part::<$kind>(query.clone().after(after.clone()), ENOUGH_BYTES).await?;
				for $doc in part.docs {
					let $cx = &mut *cx;
					$work;
				}
				Ok(part.next)
			});
			match next? {
				None => break,
				next => after = next,
			}
			tokio::time::sleep(BREATH).await;
		}
	}};
}

/// Does this with every record of one kind that a work item has, a part in each transaction. `$state` goes from one
/// record to the next. If the work item no longer has the revision `$seen`, the function ends with false.
macro_rules! records {
	($job:expr, $key:expr, $seen:expr, $state:ident, |$cx:ident, $doc:ident: $kind:ty| $work:expr) => {{
		let mut after: Option<String> = None;
		loop {
			let done = step!($job, Some(&$job.erasure.workspace_id), |cx| {
				if as_seen(cx, $key, $seen).await?.is_none() {
					return Ok(None);
				}
				#[allow(unused_mut)]
				let mut $state = $state.clone();
				let part = cx.tx.find_part::<$kind>(about($key).after(after.clone()), ENOUGH_BYTES).await?;
				for $doc in part.docs {
					let $cx = &mut *cx;
					$work;
				}
				if cx.tx.wrote() {
					// Whoever changes the workspace at the same moment then has to begin again, or this does.
					cx.change_workspace();
				}
				Ok(Some(($state, part.next)))
			});
			let Some((state, next)) = done? else { return Ok(false) };
			$state = state;
			after = next;
			if after.is_none() {
				break;
			}
			tokio::time::sleep(BREATH).await;
		}
	}};
}

/// Names a caller in the stored answers without saying who it is.
pub fn by(subject: &str) -> String {
	Sha256::digest(subject.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn marker(member: &MemberId) -> String {
	format!("{ERASED}{member}")
}

pub fn need_operator(cx: &Cx<'_>) -> Result<(), Fault> {
	if cx.call().caller.operator { Ok(()) } else { Err(forbidden("This needs a platform administrator.")) }
}

pub async fn find_person_records(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	need_operator(cx)?;
	let wanted: FindPersonRecords = cx.body()?;
	let old = Query::default().before(INDEX_VERSION, MEMBERS_VERSION).limit(1);
	if !cx.tx.find::<MemberDoc>(old).await?.is_empty() {
		return Err(unavailable("Guild still prepares older records for this search."));
	}
	if is_known(cx, &wanted.subject).await? {
		cx.target = Some(wanted.subject.clone());
	}
	let mut pages = Pages::new(records_of(&wanted.subject), wanted.limit, wanted.cursor)?;
	while let Some(MemberDoc { workspace_id, member, .. }) = pages.next(cx).await? {
		let owner = cx.owner_of(&workspace_id).await?;
		let needs = need(&owner, &member, &others(cx, &workspace_id, &member.id).await?);
		pages.add(PersonRecord { workspace_id, member_id: member.id, active: member.active, needs });
	}
	pages.reply(cx)
}

fn records_of(person: &str) -> Query {
	Query::default().is("person", person)
}

/// An audit record names only such a person. Who was erased everywhere must not come back through it.
pub async fn is_known(cx: &mut Cx<'_>, person: &str) -> Result<bool, Fault> {
	Ok(!cx.tx.find::<MemberDoc>(records_of(person).limit(1)).await?.is_empty())
}

/// Everyone else who is active there.
async fn others(cx: &mut Cx<'_>, workspace: &WorkspaceId, person: &MemberId) -> Result<Vec<MemberDoc>, Fault> {
	let active: Vec<MemberDoc> = cx.tx.find(Query::default().is("active", workspace.as_str())).await?;
	Ok(active.into_iter().filter(|doc| doc.member.id != *person).collect())
}

fn need(owner: &Owner, person: &Member, others: &[MemberDoc]) -> Option<ErasureNeed> {
	let is_owner = |member: &Member| member.role == Role::Owner;
	if others.is_empty() {
		Some(ErasureNeed::WholeWorkspace)
	} else if !person.active {
		None
	} else if matches!(owner, Owner::Person(_)) && is_owner(person) && !others.iter().any(|doc| is_owner(&doc.member)) {
		Some(ErasureNeed::NewOwner)
	} else {
		Some(ErasureNeed::Removal)
	}
}

/// The member who becomes the owner, if there may be one and it may be them.
fn heir(cx: &Cx<'_>, named: &str, person: &Member, others: &[MemberDoc]) -> Result<MemberDoc, Fault> {
	let refused = |why: &str| Err(refuse(ErrorCode::InvalidState, why));
	if !matches!(cx.workspace().workspace.owner, Owner::Person(_)) {
		return refused("An organization owns this workspace, so its administrators say who is an owner here.");
	}
	if !person.active || person.role != Role::Owner {
		return refused("The person is not an owner of this workspace, so it needs no new one.");
	}
	let is_named = |doc: &&MemberDoc| doc.member.subject == named || doc.member.id.as_str() == named;
	let Some(heir) = others.iter().find(is_named) else {
		return Err(Fault::field("/new_owner", "is no other active member of this workspace"));
	};
	let owners = others.iter().map(|doc| &doc.member).filter(|member| member.role == Role::Owner);
	let owners: BTreeSet<String> = owners.map(|member| member.subject.clone()).collect();
	let here = cx.can_sign_in(owners.iter().chain([&heir.member.subject]).cloned().collect())?;
	if !here.is_disjoint(&owners) {
		return refused("Another owner can still sign in, so they remove the person. It needs no new one.");
	}
	if !here.contains(&heir.member.subject) {
		return Err(Fault::field("/new_owner", "cannot sign in to NyxID any more"));
	}
	Ok(heir.clone())
}

/// Makes someone else the owner and takes the person out. Returns the person's record as it is then.
async fn hand_over(cx: &mut Cx<'_>, person: MemberDoc, mut to: MemberDoc) -> Result<MemberDoc, Fault> {
	if to.member.role != Role::Owner {
		let worked = to.member.role >= Role::Member;
		to.member.role = Role::Owner;
		to.member.revision = next(to.member.revision);
		cx.tx.put(&to).await?;
		member_changed(cx, &to.member, &["role"]).await?;
		cx.recheck_teams_of(to.member.id.as_str()).await?;
		if !worked {
			cx.recheck_agents_of(&to.member.id).await?;
		}
	}
	let id = cx.workspace_id();
	// It can belong to someone who is not an owner any more, from before it went on when they left. Then it still
	// does.
	let theirs = |owner: &str| owner == person.member.subject || owner.starts_with(ERASED);
	let goes_on = matches!(&cx.workspace().workspace.owner, Owner::Person(owner) if theirs(owner));
	let person_id = person.member.id.clone();
	leave(cx, person, to.member.id.clone()).await?;
	if goes_on {
		cx.pass_on(person_id.clone(), &to.member).await?;
	}
	member(cx, &id, &person_id).await?.ok_or_else(not_found)
}

pub async fn create_erasure(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	need_operator(cx)?;
	let wanted: CreateErasure = cx.body()?;
	let workspace = &wanted.workspace_id;
	let found = match MemberId::try_from(wanted.member.clone()) {
		Ok(id) => (Some(id.clone()), member(cx, workspace, &id).await?),
		Err(_) => (None, cx.tx.get::<MemberDoc>(&within(workspace, &wanted.member)).await?),
	};
	let doc = found.1;
	let id = found.0.or_else(|| doc.as_ref().map(|doc| doc.member.id.clone())).ok_or_else(not_found)?;
	cx.target = Some(id.to_string());
	let earlier: Vec<ErasureDoc> = cx.tx.find(Query::default().is("of", within(workspace, &id))).await?;
	let covers =
		|had: &Erasure| had.erase_workspace || (!wanted.erase_workspace && had.erase_text >= wanted.erase_text);
	if let Some(same) = earlier.into_iter().find(|doc| covers(&doc.erasure)) {
		return Reply::json(201, &same.erasure);
	}
	let doc = doc.ok_or_else(not_found)?;
	cx.load_workspace(workspace.as_str()).await?;
	let others = others(cx, workspace, &id).await?;
	let refused = |why: &str| Err(refuse(ErrorCode::InvalidState, why));
	if wanted.erase_workspace && wanted.new_owner.is_some() {
		return Err(Fault::field("/new_owner", "is not possible together with `erase_workspace`"));
	}
	if wanted.erase_workspace && !others.is_empty() {
		return refused("Other people are active in this workspace, so it cannot be erased with this person.");
	}
	let need = need(&cx.workspace().workspace.owner, &doc.member, &others);
	let heir = match (&wanted.new_owner, need) {
		(_, Some(ErasureNeed::WholeWorkspace)) if wanted.erase_workspace => None,
		(_, Some(ErasureNeed::WholeWorkspace)) => {
			return refused(
				"Nobody else is active in this workspace. Set `erase_workspace` to erase the whole workspace with all its work.",
			);
		}
		(Some(named), _) => Some(heir(cx, named, &doc.member, &others)?),
		(None, None) => None,
		(None, Some(ErasureNeed::NewOwner)) => {
			return refused(&format!("{workspace} needs a new owner. Name one of its active members in `new_owner`."));
		}
		(None, Some(_)) => return refused("Remove the person from the workspace first."),
	};
	let erasure = Erasure {
		id: cx.id(),
		workspace_id: workspace.clone(),
		member_id: Some(id.clone()),
		erase_text: wanted.erase_text,
		erase_workspace: wanted.erase_workspace,
		new_owner: heir.as_ref().map(|doc| doc.member.id.clone()),
		state: ErasureState::Running,
		created_at: cx.time(),
		completed_at: None,
	};
	let doc = match heir {
		Some(heir) => {
			cx.owner_change = Some(OwnerChange {
				workspace_id: workspace.clone(),
				erasure_id: Some(erasure.id.clone()),
				from_member_id: id,
				to_member_id: heir.member.id.clone(),
			});
			hand_over(cx, doc, heir).await?
		}
		None => doc,
	};
	begin(cx, &erasure, doc).await?;
	Reply::json(201, &erasure)
}

pub async fn get_erasure(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	need_operator(cx)?;
	let id: ErasureId = cx.path_id("erasure_id")?;
	let doc: Option<ErasureDoc> = cx.tx.get(id.as_str()).await?;
	Reply::json(200, &doc.ok_or_else(not_found)?.erasure)
}

pub async fn list_erasures(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	need_operator(cx)?;
	let query: PageQuery = cx.query()?;
	let all = Query::default().newest_first();
	cx.page(all, query.limit, query.cursor, |doc: ErasureDoc| Some(doc.erasure)).await
}

async fn member(cx: &mut Cx<'_>, workspace: &WorkspaceId, id: &MemberId) -> Result<Option<MemberDoc>, Fault> {
	let found: Vec<MemberDoc> = cx.tx.find(Query::default().is("id", id.as_str())).await?;
	Ok(found.into_iter().find(|doc| doc.workspace_id == *workspace))
}

/// From this commit on, nobody enters as this person, and nobody at all enters a workspace that goes.
async fn begin(cx: &mut Cx<'_>, erasure: &Erasure, doc: MemberDoc) -> Result<(), Fault> {
	let subject = Some(doc.member.subject.clone()).filter(|subject| !subject.starts_with(ERASED));
	cx.tx.put(&ErasureDoc { erasure: erasure.clone(), subject, looked: false, waits: false }).await?;
	if erasure.erase_workspace {
		let here = Query::default().is("workspace", erasure.workspace_id.as_str());
		for connection in cx.tx.keys_of::<ConnectionDoc>(here).await? {
			cx.told.insert(id_of(&connection).to_owned());
		}
		cx.tx.delete::<MemberDoc>(&doc.key());
		cx.delete_workspace();
		return Ok(());
	}
	forget_member(cx, doc).await
}

async fn forget_member(cx: &mut Cx<'_>, mut doc: MemberDoc) -> Result<(), Fault> {
	let nobody = marker(&doc.member.id);
	if doc.member.subject == nobody {
		return Ok(());
	}
	keep_out(cx, &doc.member.subject).await?;
	cx.tx.delete::<MemberDoc>(&doc.key());
	let subject = std::mem::replace(&mut doc.member.subject, nobody.clone());
	(doc.member.display_name, doc.named_ms) = ("Erased person".into(), None);
	doc.member.revision = next(doc.member.revision);
	cx.tx.put(&doc).await?;
	member_changed(cx, &doc.member, &["subject", "display_name"]).await?;
	if cx.workspace().workspace.owner == Owner::Person(subject) {
		cx.change_workspace().workspace.owner = Owner::Person(nobody);
		workspace_changed(cx, &["owner"]).await?;
	}
	Ok(())
}

pub async fn watch(app: Shared) {
	let mut draining = app.draining.subscribe();
	tokio::select! {
		() = app.keys.ready() => {}
		() = drained(&mut draining) => return,
	}
	let mut look = interval(LOOK);
	loop {
		tokio::select! {
			_ = look.tick() => {}
			() = drained(&mut draining) => return,
		}
		let outcome = tokio::select! {
			outcome = look_at_all(&app) => outcome,
			() = drained(&mut draining) => return,
		};
		match outcome {
			Ok(0) => look.reset_after(LOOK_FOR_NEW),
			Ok(_) => {}
			Err(_) => look.reset_after(REST),
		}
		report("erasure", outcome.map(drop));
	}
}

/// Returns how many are open.
async fn look_at_all(app: &Shared) -> Result<usize, Fault> {
	let unfinished =
		in_time(async { app.store.look().await?.find::<ErasureDoc>(Query::default().is("unfinished", 1)).await });
	let unfinished = unfinished.await?;
	metrics::gauge!("guild_erasures_open").set(unfinished.len() as f64);
	report("age of the list of erasures", in_time(tell_age_of_list(app)).await);
	let mut outcome = Ok(unfinished.len());
	for doc in unfinished {
		let early = doc.waits || doc.looked && !is_settled(app, &doc.erasure);
		if early || elsewhere(app, doc.erasure.workspace_id.as_str()) {
			continue;
		}
		// One that fails holds up no other.
		if let Err(fault) = boxed(|| go_through(app, doc.erasure.id.as_str())).await {
			outcome = Err(fault);
		}
	}
	outcome
}

/// A request that began before the erasure can still store something. So everything is looked at once more
/// when that has become impossible.
fn is_settled(app: &Shared, erasure: &Erasure) -> bool {
	let wait = app.store.longest_transaction_ms();
	jiff::Timestamp::now().as_millisecond() >= erasure.created_at.0.as_millisecond() + wait
}

/// Every erasure that this version begins has a person.
fn whom(erasure: &Erasure) -> Result<&MemberId, Fault> {
	erasure.member_id.as_ref().ok_or_else(|| Fault::Internal("an erasure names no person".into()))
}

/// Whether the person has a new record in the workspace. Nobody gets one while the erasure runs, but a replica of
/// an older version may have let them in.
async fn is_back(tx: &mut Tx, erasure: &Erasure, subject: Option<&str>) -> Result<bool, Fault> {
	let Some(subject) = subject.filter(|_| !erasure.erase_workspace) else { return Ok(false) };
	Ok(tx.get::<MemberDoc>(&within(&erasure.workspace_id, subject)).await?.is_some())
}

/// Erases everything that is left. It is done when nothing new can have come meanwhile.
async fn go_through(app: &Shared, id: &str) -> Result<bool, Fault> {
	let mut tx = app.store.begin().await?;
	let doc: ErasureDoc = tx.get(id).await?.ok_or_else(not_found)?;
	let there = tx.get::<WorkspaceDoc>(doc.erasure.workspace_id.as_str()).await?.is_some();
	let back = is_back(&mut tx, &doc.erasure, doc.subject.as_deref()).await?;
	drop(tx);
	if back {
		tracing::warn!(erasure = id, "the person is a member again, so this waits until that record is erased too");
		return Ok(false);
	}
	let settled = is_settled(app, &doc.erasure);
	let job = Job { app, erasure: &doc.erasure, member: whom(&doc.erasure)?, subject: doc.subject.as_deref() };
	if doc.erasure.erase_workspace {
		boxed(|| job.whole_workspace()).await?;
	} else if there {
		boxed(|| job.person()).await?;
	}
	let done = settled && boxed(|| job.outside()).await?;
	step!(job, None, |cx| {
		let mut doc: ErasureDoc = cx.tx.get(id).await?.ok_or_else(not_found)?;
		doc.looked = true;
		if done {
			doc.subject = None;
			doc.erasure.state = ErasureState::Done;
			doc.erasure.completed_at = Some(cx.time());
		}
		cx.tx.put(&doc).await
	})?;
	Ok(done)
}

async fn begin_step<'a>(app: &'a Shared, workspace: Option<&WorkspaceId>, again: bool) -> Result<Cx<'a>, Fault> {
	let held = workspace.filter(|_| again).map(|id| (WorkspaceDoc::NAME, id.to_string()));
	let mut cx = Cx::begin_holding(app, None, held.as_slice()).await?;
	match workspace {
		Some(id) => {
			cx.load_workspace(id.as_str()).await?;
		}
		None => cx.has_no_workspace(),
	}
	Ok(cx)
}

struct Job<'a> {
	app: &'a Shared,
	erasure: &'a Erasure,
	member: &'a MemberId,
	/// Missing if the identity was already gone when this began.
	subject: Option<&'a str>,
}

impl Job<'_> {
	async fn person(&self) -> Result<(), Fault> {
		let (here, id) = (&self.erasure.workspace_id, self.member);
		let theirs = Query::default().is("owner", id.as_str());
		each!(self, Some(here), theirs, AT_ONCE, |cx, doc: AgentDoc| boxed(|| forget_agent(cx, doc)).await?);
		let grants = Query::default().is("workspace", here.as_str()).is("by", id.as_str());
		each!(self, Some(here), grants, AT_ONCE, |cx, doc: ContractGrantDoc| {
			cx.tx.delete::<ContractGrantDoc>(&doc.key());
		});
		let runtimes = self.own_runtimes().await?;
		for runtime in &runtimes {
			step!(self, Some(here), |cx| disconnect(cx, runtime).await)?;
		}
		if let Some(subject) = self.subject {
			self.empty_inbox(subject).await?;
			let records = Query::default().is("workspace", here.as_str());
			let owner = BuildTurnDoc::key_for(&Owner::Person(subject.into()));
			self.forget_turns(records.clone().among([owner].into())).await?;
			each!(self, None, records.clone(), AT_ONCE, |cx, doc: AuditDoc| self.clean_audit(cx, doc, subject).await?);
			let answers = records.is("by", by(subject));
			each!(self, None, answers, AT_ONCE, |cx, doc: ReplayDoc| cx.tx.delete::<ReplayDoc>(&doc.key));
		}
		if self.erasure.erase_text {
			boxed(|| self.text(&runtimes)).await?;
		}
		Ok(())
	}

	/// The private runtimes of the person, also after their identity was taken out of them.
	async fn own_runtimes(&self) -> Result<Vec<RuntimeId>, Fault> {
		let nobody = marker(self.member);
		let owners: Vec<String> = self.subject.map(str::to_owned).into_iter().chain([nobody]).collect();
		let listed = Query::default().one_of("for", owners.iter().map(|owner| subject_key(owner)));
		let runtimes: Vec<RuntimeDoc> = step!(self, None, |cx| cx.tx.find(listed.clone()).await)?;
		let runtimes = runtimes.into_iter().map(|doc| doc.runtime);
		let private = runtimes.filter(|runtime| runtime.visibility == RuntimeVisibility::Private);
		Ok(private
			.filter(|runtime| runtime.owner_subject.as_ref().is_some_and(|owner| owners.contains(owner)))
			.map(|runtime| runtime.id)
			.collect())
	}

	async fn empty_inbox(&self, subject: &str) -> Result<(), Fault> {
		let entries = Query::default().is("for", subject_key(subject));
		each!(self, None, entries, AT_ONCE, |cx, doc: InboxDoc| {
			if doc.entry.workspace_id == self.erasure.workspace_id {
				cx.tx.delete::<InboxDoc>(&doc.key());
			}
		});
		Ok(())
	}

	async fn clean_audit(&self, cx: &mut Cx<'_>, doc: AuditDoc, subject: &str) -> Result<(), Fault> {
		let id = self.member.as_str();
		change(cx, doc, |doc| {
			if doc.record.subject == subject {
				doc.record.subject = id.to_owned();
				doc.record.confirmation = None;
			}
			if doc.record.target == subject {
				doc.record.target = id.to_owned();
			} else if let Some(path) = doc.record.target.strip_suffix(&format!("/{subject}")) {
				doc.record.target = format!("{path}/{id}");
			}
		})
		.await
	}

	/// The rest belongs to the person and to no workspace, so it stays while they are active in another one.
	/// Returns false if some of it has to wait.
	async fn outside(&self) -> Result<bool, Fault> {
		let Some(subject) = self.subject else { return Ok(true) };
		let active = Query::default().is("subject", subject).limit(1);
		let active: Vec<MemberDoc> = step!(self, None, |cx| cx.tx.find(active.clone()).await)?;
		if !active.is_empty() {
			return Ok(true);
		}
		let grants = Query::default().is("recipient", by(subject));
		each!(self, None, grants, AT_ONCE, |cx, doc: ContractGrantDoc| {
			cx.tx.delete::<ContractGrantDoc>(&doc.key());
		});
		step!(self, None, |cx| {
			let key = BuildTurnDoc::key_for(&Owner::Person(subject.into()));
			cx.tx.delete::<BuildTurnDoc>(&key);
			Ok(())
		})?;
		let nobody = marker(self.member);
		for runtime in self.own_runtimes().await? {
			let of = Query::default().is("runtime", runtime.as_str());
			let connections: Vec<ConnectionDoc> = step!(self, None, |cx| cx.tx.find(of.clone()).await)?;
			for doc in connections {
				step!(self, Some(&doc.connection.workspace_id), |cx| disconnect(cx, &runtime).await)?;
			}
		}
		let theirs = Query::default().is("for", subject_key(subject));
		each!(self, None, theirs, AT_ONCE, |cx, doc: RuntimeDoc| {
			let time = cx.time();
			cx.told.insert(doc.runtime.id.to_string());
			change(cx, doc, |doc| {
				let runtime = &mut doc.runtime;
				if runtime.owner_subject.as_deref() == Some(subject) {
					runtime.external_id = None;
				}
				if runtime.visibility == RuntimeVisibility::Private && runtime.owner_subject.as_deref() == Some(subject)
				{
					runtime.name = "Erased runtime".into();
					runtime.delivery = Delivery::Stream;
					runtime.state = Lifecycle::Archived;
					doc.secrets = vec![];
				}
				for field in [&mut runtime.owner_subject, &mut runtime.principal] {
					if field.as_deref() == Some(subject) {
						*field = Some(nobody.clone());
					}
				}
				runtime.revision = next(runtime.revision);
				runtime.updated_at = time;
			})
			.await?;
		});
		let records = Query::default().is("outside", 1);
		each!(self, None, records, AT_ONCE, |cx, doc: AuditDoc| self.clean_audit(cx, doc, subject).await?);
		let answers = Query::default().is("by", by(subject));
		each!(self, None, answers, AT_ONCE, |cx, doc: ReplayDoc| cx.tx.delete::<ReplayDoc>(&doc.key));
		let sessions = Query::default().is("subject", subject);
		each!(self, None, sessions, AT_ONCE, |cx, doc: SessionDoc| cx.tx.delete::<SessionDoc>(&doc.key));
		let mut waits = false;
		each!(self, None, Query::default().is("user", subject), AT_ONCE, |cx, doc: ClearDoc| {
			if doc.done || doc.received_ms < cx.now_ms() - CLEARED_MS {
				cx.tx.delete::<ClearDoc>(&doc.key);
			} else {
				waits = true;
			}
		});
		Ok(!waits)
	}

	async fn forget_turns(&self, turns: Query) -> Result<(), Fault> {
		each!(self, None, turns, AT_ONCE, |cx, doc: BuildTurnDoc| {
			let mut turns = doc;
			turns.workspaces.remove(&self.erasure.workspace_id);
			if turns.workspaces.is_empty() {
				cx.tx.delete::<BuildTurnDoc>(&turns.key());
			} else {
				cx.tx.put(&turns).await?;
			}
		});
		Ok(())
	}

	async fn whole_workspace(&self) -> Result<(), Fault> {
		let here = Query::default().is("workspace", self.erasure.workspace_id.as_str());
		let members: Vec<MemberDoc> = step!(self, None, |cx| cx.tx.find(here.clone()).await)?;
		let members = members.into_iter().map(|doc| doc.member.subject);
		for subject in members.chain(self.subject.map(str::to_owned)) {
			self.empty_inbox(&subject).await?;
		}
		self.forget_turns(here.clone()).await?;
		for kind in KINDS {
			self.delete_all(kind).await?;
		}
		each!(self, None, here.clone(), AT_ONCE, |cx, doc: AuditDoc| cx.tx.delete::<AuditDoc>(&doc.key()));
		each!(self, None, here, AT_ONCE, |cx, doc: ReplayDoc| cx.tx.delete::<ReplayDoc>(&doc.key));
		Ok(())
	}

	/// The key of everything in a workspace begins with its id.
	async fn delete_all(&self, kind: &'static str) -> Result<(), Fault> {
		let here = Query::default().starting(self.erasure.workspace_id.as_str()).limit(AT_ONCE);
		loop {
			let count = step!(self, None, |cx| {
				let keys = cx.tx.keys(kind, &here).await?;
				let count = keys.len();
				keys.into_iter().for_each(|key| cx.tx.remove(kind, key));
				Ok(count)
			});
			if count? < AT_ONCE {
				return Ok(());
			}
			tokio::time::sleep(BREATH).await;
		}
	}

	async fn contracts(&self, own: &Own) -> Result<(), Fault> {
		let here = &self.erasure.workspace_id;
		let records = Query::default().is("workspace", here.as_str());
		each!(self, Some(here), records.clone(), AT_ONCE, |cx, doc: ContractDoc| {
			let mut doc = doc;
			if doc.contract.built_in.is_none() && own.did(&doc.contract.created_by) && doc.contract.name != GONE {
				doc.contract.name = GONE.into();
				doc.save(cx, &["name"]).await?;
			}
		});
		each!(self, Some(here), records.clone(), AT_ONCE, |cx, doc: ContractVersionDoc| {
			let mut doc = doc;
			let builtin = doc.is_catalog_version();
			let version = &mut doc.version;
			if !builtin && own.did(&version.published_by) && version.source.take().is_some() {
				doc.module = None;
				doc.image_id = None;
				doc.build_status = None;
				doc.tries = None;
				doc.stopped = None;
				let outline = &mut version.outline;
				outline.name = GONE.into();
				outline.needs.clear();
				outline.roles.clear();
				outline.commands.clear();
				outline.reviewed = None;
				outline.steps.clear();
				outline.states.clear();
				version.examples.clear();
				version.problems.clear();
				version.promises.clear();
				version.proven = false;
				version.build = None;
				version.state = guild_contract::contracts::VersionState::Refused;
				let grants = Query::default().starting(format!("{}/", doc.key()));
				for key in cx.tx.keys_of::<ContractGrantDoc>(grants).await? {
					cx.tx.delete::<ContractGrantDoc>(&key);
				}
				cx.tx.put(&doc).await?;
				let mut contract: ContractDoc =
					cx.tx.get(&within(here, &doc.contract_id)).await?.ok_or_else(not_found)?;
				let fields: &[_] = if contract.contract.approved_version == Some(doc.version.number) {
					contract.contract.approved_version = None;
					contract.approval = None;
					&["versions", "approved_version", "approval"]
				} else {
					&["versions"]
				};
				contract.save(cx, fields).await?;
			}
		});
		each!(self, Some(here), records.clone(), 1, |cx, doc: ContractRunDoc| {
			boxed(|| own.forget_contract_run(cx, doc)).await?;
		});
		each!(self, Some(here), records.clone(), AT_ONCE, |cx, doc: ContractEntryDoc| {
			if !doc.entry.erased
				&& cx.tx.get::<ContractRunDoc>(&within(here, &doc.root)).await?.is_some_and(|run| run.erased)
			{
				let mut doc = doc;
				doc.entry.body = None;
				doc.entry.erased = true;
				cx.tx.put(&doc).await?;
			}
		});

		Ok(())
	}

	/// Removes what the person, their agents and their private runtimes wrote.
	async fn text(&self, runtimes: &[RuntimeId]) -> Result<(), Fault> {
		let (here, id) = (&self.erasure.workspace_id, self.member);
		let theirs = Query::default().is("owner", id.as_str());
		let agents = step!(self, None, |cx| cx.tx.keys_of::<AgentDoc>(theirs.clone()).await)?;
		let agents = agents.iter().map(|key| id_of(key).to_owned());
		let own = Own(agents.chain(runtimes.iter().map(ToString::to_string)).chain([id.to_string()]).collect());
		boxed(|| self.contracts(&own)).await?;
		let items = Query::default().is("workspace", here.as_str());
		let mut after = None;
		loop {
			let some = items.clone().after(after).limit(ITEMS_AT_ONCE);
			let keys = step!(self, None, |cx| cx.tx.keys_of::<ItemDoc>(some.clone()).await)?;
			for key in &keys {
				boxed(|| own.forget_item(self, key)).await?;
			}
			after = keys.into_iter().nth(ITEMS_AT_ONCE - 1);
			if after.is_none() {
				break;
			}
			tokio::time::sleep(BREATH).await;
		}
		let questions = Query::default().is("item", here.as_str());
		each!(self, Some(here), questions, AT_ONCE, |cx, doc: AskDoc| {
			own.forget_ask(cx, doc, &Traces::default()).await?;
		});
		for id in &own.0 {
			let logs = Query::default().is("holder", id.as_str()).starting(format!("{here}/"));
			each!(self, None, logs, LOGS_AT_ONCE, |cx, doc: LogDoc| {
				change(cx, doc, |doc| {
					for entry in &mut doc.entries {
						entry.text = GONE.into();
						entry.tool = None;
					}
				})
				.await?;
			});
		}
		let triggers = Query::default().is("originator", id.as_str());
		each!(self, Some(here), triggers, AT_ONCE, |cx, doc: TriggerDoc| {
			change(cx, doc, |doc| {
				doc.trigger.name = GONE.into();
				if let TriggerSource::Github(source) = &mut doc.trigger.source {
					source.repository = "erased/erased".into();
					source.label.iter_mut().for_each(|label| *label = GONE.into());
				}
				let template = &mut doc.trigger.template;
				(template.title, template.goal) = (GONE.into(), GONE.into());
				template.acceptance_criteria.clear();
				template.expected_values.clear();
				template.labels.clear();
				template.resources.clear();
			})
			.await?;
		});
		let events = Query::default().starting(format!("{here}/"));
		each!(self, None, events.clone(), AT_ONCE, |cx, doc: EventDoc| {
			change(cx, doc, |doc| {
				if let EventBody::RunProgressedEvent(progress) = &mut doc.event.body
					&& own.has(party_id(&progress.run.holder))
				{
					progress.progress.message = GONE.into();
				}
				doc.place.take_if(|place| own.has(place.agent_id.as_str()));
			})
			.await?;
		});
		// A batch that waits is a copy of events. The next attempt makes it again.
		each!(self, None, events, AT_ONCE, |cx, doc: ConnectionDoc| {
			let now = cx.now_ms();
			change(cx, doc, |doc| {
				if doc.batch.take().is_some() {
					doc.next_attempt_ms = doc.next_attempt_ms.min(now + ATTEMPT_MS);
				}
			})
			.await?;
		});
		Ok(())
	}
}

/// Stores the document if this changes it.
async fn change<D: Doc>(cx: &mut Cx<'_>, mut doc: D, edit: impl FnOnce(&mut D)) -> Result<(), Fault> {
	let before = serde_json::to_value(&doc).map_err(Fault::internal)?;
	edit(&mut doc);
	if serde_json::to_value(&doc).map_err(Fault::internal)? != before {
		cx.tx.put(&doc).await?;
	}
	Ok(())
}

async fn forget_agent(cx: &mut Cx<'_>, doc: AgentDoc) -> Result<(), Fault> {
	let nobody = format!("{ERASED}{}", doc.agent.id);
	if doc.agent.external_id == nobody {
		return Ok(());
	}
	let id = doc.agent.id.clone();
	boxed(|| cx.archive_agent(doc)).await?;
	let mut doc = cx.agent(&id).await?;
	let agent = &mut doc.agent;
	agent.removed = None;
	agent.external_id = nobody;
	agent.name = "Erased agent".into();
	agent.description = String::new();
	agent.model = None;
	(agent.capabilities, agent.skills, agent.resources) = (vec![], vec![], vec![]);
	(agent.key_ids, agent.keys) = (vec![], vec![]);
	agent.extensions = Extensions::default();
	agent.revision = next(agent.revision);
	agent.updated_at = cx.time();
	cx.tx.put(&doc).await?;
	let fields =
		["external_id", "name", "description", "model", "capabilities", "skills", "resources", "key_ids", "extensions"];
	cx.agent_changed(&doc.agent, fields.map(str::to_owned).to_vec()).await
}

impl ContractVersionDoc {
	pub(crate) fn text_erased(&self) -> bool {
		!self.is_catalog_version()
			&& self.version.state == guild_contract::contracts::VersionState::Refused
			&& self.version.outline.name == GONE
			&& self.version.source.is_none()
			&& self.version.build.is_none()
			&& self.version.problems.is_empty()
			&& self.module.is_none()
	}
}

/// The ids of a person, of their agents and of their private runtimes.
struct Own(BTreeSet<String>);

impl Own {
	fn has(&self, id: &str) -> bool {
		self.0.contains(id)
	}

	fn did(&self, actor: &Actor) -> bool {
		actor_id(actor).is_some_and(|id| self.has(id))
	}

	// Keep the identifiers needed to repeat an erasure. Cancel before
	// removing the frames so a concurrent answer cannot restore the text.
	async fn forget_contract_run(&self, cx: &mut Cx<'_>, mut doc: ContractRunDoc) -> Result<(), Fault> {
		let key = ContractVersionDoc::key_for(&doc.workspace_id, &doc.run.contract_id, doc.run.version);
		let version: ContractVersionDoc = cx.tx.get(&key).await?.ok_or_else(not_found)?;
		let author = !version.is_catalog_version()
			&& self.did(&version.version.published_by)
			&& (version.version.source.is_some() || version.version.outline.name == GONE);
		let starter = self.did(&doc.run.started_by);
		let wrote = |s: &OrderedStep| {
			s.by.as_ref().is_some_and(|p| self.has(party_id(p)))
				|| matches!(&s.owner,Some(AgentOwner::Member(id)) if self.has(id.as_str()))
		};
		if !author && !starter && !doc.steps.iter().any(wrote) {
			return Ok(());
		}
		let id = doc.run.work_item_id.clone();
		if doc.run.ended_at.is_none() {
			let root = cx.item(&id).await?;
			boxed(|| cx.close(root, guild_contract::lifecycle::Cause::Cancel, None)).await?;
			doc = cx.tx.get(&doc.key()).await?.ok_or_else(not_found)?;
		}
		doc.erased = true;
		if let Some(end) = &mut doc.run.ended {
			end.detail = None;
		}
		doc.approval.roles.clear();
		doc.approval.checks.clear();
		doc.needs.clear();
		doc.state.clear();
		doc.events.clear();
		doc.batches.clear();
		doc.principals.clear();
		for step in &mut doc.steps {
			step.subject = None;
		}
		cx.tx.put(&doc).await
	}

	// Copies on items are removed in the ordinary per-item erasure pass. It
	// advances the revision and emits an update without saving the old text.
	async fn forget_contract_fields(&self, cx: &mut Cx<'_>, item: &mut StoredItem) -> Result<(), Fault> {
		let root = if let Some(link) = &item.step {
			&link.run_item_id
		} else if item.contract.is_some() {
			&item.id
		} else {
			return Ok(());
		};
		let doc: ContractRunDoc = cx.tx.get(&within(&cx.workspace_id(), root)).await?.ok_or_else(not_found)?;
		if !doc.erased {
			return Ok(());
		}
		let key = ContractVersionDoc::key_for(&doc.workspace_id, &doc.run.contract_id, doc.run.version);
		let version: ContractVersionDoc = cx.tx.get(&key).await?.ok_or_else(not_found)?;
		let author = !version.is_catalog_version()
			&& self.did(&version.version.published_by)
			&& version.version.outline.name == GONE;
		if let Some(step) = &item.step
			&& item.goal.starts_with(&step.name)
		{
			item.goal =
				crate::contracts::runs::instructions(&step.name, step.role.as_deref(), &version.version.outline);
		}
		if author || self.did(&doc.run.started_by) {
			item.input = None;
		} else if let Some(input) = &mut item.input {
			let mut copy: Value = serde_json::from_str(input.get()).map_err(Fault::internal)?;
			if let Some(fields) = copy.as_object_mut() {
				fields.remove("subject");
				fields.remove("check");
				fields.remove("branch");
				fields.remove("commit");
			}
			*input = serde_json::value::to_raw_value(&copy).map_err(Fault::internal)?;
		}
		if author {
			if item.step.is_some() || item.title == item.goal {
				item.title = GONE.into();
			}
			item.goal = GONE.into();
			item.expected_values.clear();
			if let Some(link) = &mut item.step {
				link.name = GONE.into();
				link.role = None;
			}
		}
		// A decision repeats the goal, including the starter's inputs and
		// possibly another worker's failure. Keep both copies in sync.
		if let Some(link) = &item.step
			&& let Some(id) =
				link.number.checked_sub(1).and_then(|i| doc.steps.get(i as usize)).and_then(|s| s.ask.as_ref())
		{
			let question = cx.ask(id).await?;
			change(cx, question, |doc| {
				if let AskBody::Question { text, choices, .. } = &mut doc.ask.body {
					text.clone_from(&item.goal);
					if author {
						choices.clear();
					}
				}
				if author && let Some(Answer::Question { text, note }) = &mut doc.ask.answer {
					*text = GONE.into();
					*note = None;
				}
			})
			.await?;
		}
		let n = item.step.as_ref().map(|s| s.number).or(doc.adopted);
		if let Some(step) = n.and_then(|n| n.checked_sub(1)).and_then(|n| doc.steps.get(n as usize))
			&& (step.by.as_ref().is_some_and(|p| self.has(party_id(p)))
				|| matches!(&step.owner,Some(AgentOwner::Member(id)) if self.has(id.as_str())))
		{
			item.result.iter_mut().for_each(forget_result);
		}
		Ok(())
	}

	/// Takes out what they wrote in the ask and what it repeats of theirs.
	async fn forget_ask(&self, cx: &mut Cx<'_>, ask: AskDoc, traces: &Traces) -> Result<(), Fault> {
		let (asked, answered) =
			(self.did(&ask.ask.from), ask.ask.answered_by.as_ref().is_some_and(|by| self.has(party_id(by))));
		// Only agents pass on. If nobody else could answer, the ask ended there and is still put to the agent.
		let passed_by =
			if let Party::Agent(_) = &ask.ask.to { Some(&ask.ask.to) } else { ask.ask.escalated_from.as_ref() };
		let passed = passed_by.is_some_and(|by| self.has(party_id(by)));
		change(cx, ask, |doc| {
			doc.ask.pass_note.take_if(|_| passed);
			if asked {
				doc.ask.extensions = Extensions::default();
			}
			match &mut doc.ask.body {
				AskBody::Question { text, choices, .. } if asked => {
					*text = GONE.into();
					choices.clear();
				}
				AskBody::Routing { declined_reason: said_before, .. }
				| AskBody::Decision { detail: said_before, .. } => traces.forget(said_before),
				_ => {}
			}
			if let Some(answer) = doc.ask.answer.as_mut().filter(|_| answered) {
				match answer {
					Answer::Question { text, note } => {
						*text = GONE.into();
						*note = None;
					}
					Answer::Review { feedback: text, .. }
					| Answer::Routing { note: text, .. }
					| Answer::Decision { note: text, .. } => text.clear(),
					Answer::Unknown => {}
				}
			}
		})
		.await
	}

	/// Removes their text from a work item and all its records. Text of others stays, also in a record that both
	/// changed.
	async fn forget_item(&self, job: &Job<'_>, key: &str) -> Result<(), Fault> {
		// Nearly every work item is small.
		if step!(job, Some(&job.erasure.workspace_id), |cx| self.forget_at_once(cx, key).await)? {
			return Ok(());
		}
		for _ in 0..TRIES {
			if boxed(|| self.forget_in_parts(job, key)).await? {
				return Ok(());
			}
		}
		Err(Fault::Conflict)
	}

	/// All of it in one transaction, or nothing if it is too much for one.
	async fn forget_at_once(&self, cx: &mut Cx<'_>, key: &str) -> Result<bool, Fault> {
		let Some(doc) = cx.tx.get::<ItemDoc>(key).await? else { return Ok(true) };
		let mut few = Few { about: about(key), room: ENOUGH_BYTES };
		let Some(runs) = few.all::<RunDoc>(cx).await? else { return Ok(false) };
		let Some(history) = few.all::<HistoryDoc>(cx).await? else { return Ok(false) };
		let Some(asks) = few.all::<AskDoc>(cx).await? else { return Ok(false) };
		let Some(comments) = few.all::<CommentDoc>(cx).await? else { return Ok(false) };
		let Some(guidance) = few.all::<GuidanceDoc>(cx).await? else { return Ok(false) };
		let Some(artifacts) = few.all::<ArtifactDoc>(cx).await? else { return Ok(false) };

		let mut traces = Traces::of(self, &doc);
		let mut wrote = traces.wrote.clone();
		runs.iter().for_each(|run| traces.see_run(self, &doc, run));
		history.iter().for_each(|entry| traces.see_entry(self, entry));
		asks.iter().for_each(|ask| traces.see_ask(ask));
		self.forget_in_item(cx, doc, &traces).await?;
		for run in runs {
			self.forget_run(cx, run, &traces).await?;
		}
		for entry in history {
			self.forget_entry(cx, entry, &traces, &mut wrote).await?;
		}
		for ask in asks {
			// The item pass may already have removed text from a decision.
			let ask = if matches!(ask.ask.body, AskBody::Question { closed: true, .. }) {
				cx.ask(&ask.ask.id).await?
			} else {
				ask
			};
			self.forget_ask(cx, ask, &traces).await?;
		}
		for comment in comments {
			self.forget_comment(cx, comment).await?;
		}
		for guidance in guidance {
			self.forget_guidance(cx, guidance).await?;
		}
		for artifact in artifacts {
			self.forget_artifact(cx, artifact).await?;
		}
		Ok(true)
	}

	/// The same in many small transactions. Others repeat what they said, in the work item, in asks and in the history,
	/// and only the record where it stands first says that it is theirs. So these go last. Whatever is left when this
	/// stops halfway still says what else has to go.
	///
	/// Returns false if someone changed the work item meanwhile. A change can repeat their words once more, and it
	/// always raises the revision. So each of these transactions looks at that, and then all begins again.
	async fn forget_in_parts(&self, job: &Job<'_>, key: &str) -> Result<bool, Fault> {
		let here = Some(&job.erasure.workspace_id);
		let item = step!(job, here, |cx| cx.tx.get::<ItemDoc>(key).await)?;
		let Some(item) = item else { return Ok(true) };
		let mut seen = item.item.revision;
		let mut traces = Traces::of(self, &item);
		let mut wrote = traces.wrote.clone();
		records!(job, key, seen, traces, |_cx, run: RunDoc| traces.see_run(self, &item, &run));
		records!(job, key, seen, traces, |_cx, entry: HistoryDoc| traces.see_entry(self, &entry));
		records!(job, key, seen, traces, |_cx, ask: AskDoc| traces.see_ask(&ask));
		let cleaned = step!(job, here, |cx| {
			let Some(item) = as_seen(cx, key, seen).await? else { return Ok(None) };
			self.forget_in_item(cx, item, &traces).await?;
			Ok(cx.tx.get::<ItemDoc>(key).await?.map(|doc| doc.item.revision))
		});
		let Some(cleaned) = cleaned? else { return Ok(false) };
		seen = cleaned;
		records!(job, key, seen, wrote, |cx, ask: AskDoc| {
			if !traces.is_first(&ask.ask) {
				self.forget_ask(cx, ask, &traces).await?;
			}
		});
		records!(job, key, seen, wrote, |cx, entry: HistoryDoc| {
			if !self.did(&entry.entry.actor) {
				change(cx, entry, |doc| traces.forget(&mut doc.entry.note)).await?;
			}
		});
		records!(job, key, seen, wrote, |cx, ask: AskDoc| self.forget_ask(cx, ask, &traces).await?);
		records!(job, key, seen, wrote, |cx, entry: HistoryDoc| {
			self.forget_entry(cx, entry, &traces, &mut wrote).await?;
		});
		records!(job, key, seen, wrote, |cx, run: RunDoc| self.forget_run(cx, run, &traces).await?);
		each!(job, None, about(key), AT_ONCE, |cx, doc: CommentDoc| self.forget_comment(cx, doc).await?);
		each!(job, here, about(key), AT_ONCE, |cx, doc: GuidanceDoc| self.forget_guidance(cx, doc).await?);
		each!(job, None, about(key), AT_ONCE, |cx, doc: ArtifactDoc| self.forget_artifact(cx, doc).await?);
		Ok(true)
	}

	async fn forget_run(&self, cx: &mut Cx<'_>, run: RunDoc, traces: &Traces) -> Result<(), Fault> {
		let mine = self.has(party_id(&run.run.holder));
		change(cx, run, |doc| {
			let run = &mut doc.run;
			if mine {
				run.note = None;
				run.model = None;
				run.progress.iter_mut().for_each(|progress| progress.message = GONE.into());
				run.failure.iter_mut().for_each(|failure| failure.message = GONE.into());
				run.result.iter_mut().for_each(forget_result);
			}
			doc.resumed.iter_mut().for_each(|resumed| traces.forget(&mut resumed.note));
		})
		.await
	}

	/// The entries come in their order, and `wrote` says for each field whether its value before this one is theirs.
	async fn forget_entry(
		&self,
		cx: &mut Cx<'_>,
		entry: HistoryDoc,
		traces: &Traces,
		wrote: &mut Wrote,
	) -> Result<(), Fault> {
		let mine = self.did(&entry.entry.actor);
		change(cx, entry, |doc| {
			traces.forget(&mut doc.entry.note);
			let HistoryChange::Edited { field, before, after } = &mut doc.entry.change else { return };
			let Some(wrote) = wrote.get_mut(field.as_str()) else { return };
			for (theirs, value) in [(*wrote, before), (mine, after)] {
				if theirs && !value.is_null() {
					*value = Value::from(GONE);
				}
			}
			*wrote = mine;
		})
		.await
	}

	async fn forget_comment(&self, cx: &mut Cx<'_>, comment: CommentDoc) -> Result<(), Fault> {
		if !self.did(&comment.comment.author) {
			return Ok(());
		}
		change(cx, comment, |doc| doc.comment.text = GONE.into()).await
	}

	async fn forget_guidance(&self, cx: &mut Cx<'_>, guidance: GuidanceDoc) -> Result<(), Fault> {
		if !self.did(&guidance.guidance.from) {
			return Ok(());
		}
		change(cx, guidance, |doc| doc.guidance.text = GONE.into()).await
	}

	async fn forget_artifact(&self, cx: &mut Cx<'_>, artifact: ArtifactDoc) -> Result<(), Fault> {
		if !self.did(&artifact.artifact.added_by) {
			return Ok(());
		}
		change(cx, artifact, |doc| {
			let artifact = &mut doc.artifact;
			artifact.name = GONE.into();
			artifact.uri = "erased:artifact".into();
			(artifact.media_type, artifact.sha256, artifact.size_bytes) = (None, None, None);
			artifact.extensions = Extensions::default();
		})
		.await
	}

	async fn forget_in_item(&self, cx: &mut Cx<'_>, mut doc: ItemDoc, traces: &Traces) -> Result<(), Fault> {
		let before = serde_json::to_value(&doc).map_err(Fault::internal)?;
		let item = &mut doc.item;
		self.forget_contract_fields(cx, item).await?;
		let theirs = |field: &str| traces.wrote[field];
		if item.step.is_none() && theirs("title") {
			item.title = GONE.into();
		}
		if item.step.is_none() && theirs("goal") {
			item.goal = GONE.into();
		}
		if theirs("acceptance_criteria") {
			item.acceptance_criteria.clear();
		}
		if item.step.is_none() && theirs("expected_values") {
			item.expected_values.clear();
		}
		if theirs("labels") {
			item.labels.clear();
			doc.label_marks = Some(vec![]);
		}
		if theirs("resources") {
			item.resources.clear();
		}
		if theirs("input") {
			item.input = None;
		}
		if theirs("extensions") {
			item.extensions = Extensions::default();
		}
		item.result.iter_mut().filter(|result| traces.results.contains(&of_result(result))).for_each(forget_result);
		if let Some(failure) = item.failure.as_mut().filter(|failure| traces.said.contains(&hashed(&failure.message))) {
			failure.message = GONE.into();
		}
		if let Some(WaitFor::Authorization { reason, url }) = item.waiting_for.as_mut().filter(|_| traces.they_paused) {
			*reason = GONE.into();
			*url = None;
		}
		doc.back.iter_mut().for_each(|back| traces.forget(&mut back.declined_reason));
		doc.continuations.retain(|holder, _| !self.has(holder));
		doc.place.take_if(|place| self.has(place.agent_id.as_str()));
		let after = serde_json::to_value(&doc).map_err(Fault::internal)?;
		if after == before {
			return Ok(());
		}
		doc.item.revision = next(doc.item.revision);
		doc.item.updated_at = cx.time();
		cx.tx.put(&doc).await?;
		let fields = TEXT.into_iter().chain(["result", "failure", "waiting_for", "step"]);
		let fields = fields.filter(|field| before["item"].get(field) != after["item"].get(field));
		let fields: Vec<String> = fields.map(str::to_owned).collect();
		if !fields.is_empty() {
			// The history keeps no entry, because it would hold the old text.
			let notice = WorkUpdated { work_item: Cx::state_of(&doc.item), fields };
			cx.emit_about(&doc, EventBody::WorkItemUpdated(notice)).await?;
		}
		Ok(())
	}
}

/// The records of the work item with this key.
fn about(key: &str) -> Query {
	Query::default().is("item", id_of(key))
}

/// Reads all records of a work item, as long as there is room for them.
struct Few {
	about: Query,
	room: usize,
}

impl Few {
	/// None if they are too large.
	async fn all<D: Doc>(&mut self, cx: &mut Cx<'_>) -> Result<Option<Vec<D>>, Fault> {
		let part: Part<D> = cx.tx.find_part(self.about.clone(), self.room.max(1)).await?;
		self.room = self.room.saturating_sub(part.bytes);
		Ok(part.next.is_none().then_some(part.docs))
	}
}

/// The work item, if its revision is still this one.
async fn as_seen(cx: &mut Cx<'_>, key: &str, revision: Revision) -> Result<Option<ItemDoc>, Fault> {
	Ok(cx.tx.get::<ItemDoc>(key).await?.filter(|doc| doc.item.revision == revision))
}

type Hashed = [u8; 32];
/// For each field with text, whether they wrote it as it is now.
type Wrote = BTreeMap<&'static str, bool>;

/// What a work item and its records say about them. Their words can be very many, so only the hashes are here.
#[derive(Clone, Default)]
struct Traces {
	/// Guild repeats some of what people say in the records of others.
	said: BTreeSet<Hashed>,
	results: BTreeSet<Hashed>,
	/// When they changed something.
	acted: BTreeSet<Timestamp>,
	they_paused: bool,
	wrote: Wrote,
}

impl Traces {
	fn of(own: &Own, doc: &ItemDoc) -> Self {
		let created = own.did(&doc.item.created_by);
		// The person who made the trigger wrote its template. The `input` is of whoever sent the message.
		let by_trigger = matches!(doc.item.created_by, Actor::Trigger(_)) && own.has(doc.item.originator.as_str());
		let wrote = TEXT.map(|field| (field, created || by_trigger && field != "input")).into();
		Self { wrote, ..Self::default() }
	}

	fn say(&mut self, text: Option<&String>) {
		self.said.extend(text.filter(|text| !text.is_empty()).map(|text| hashed(text)));
	}

	fn see_run(&mut self, own: &Own, item: &ItemDoc, doc: &RunDoc) {
		let run = &doc.run;
		if own.has(party_id(&run.holder)) {
			self.they_paused |= item.paused_run.as_ref() == Some(&run.id);
			self.say(run.note.as_ref());
			self.say(run.failure.as_ref().map(|failure| &failure.message));
			self.results.extend(run.result.as_ref().map(of_result));
		}
		// Without a name it can be theirs.
		if let Some(Resumed { by, note, .. }) = &doc.resumed
			&& by.as_ref().is_none_or(|by| own.did(by))
		{
			self.say(note.as_ref());
		}
	}

	/// The entries come in their order.
	fn see_entry(&mut self, own: &Own, doc: &HistoryDoc) {
		let mine = own.did(&doc.entry.actor);
		if mine {
			self.say(doc.entry.note.as_ref());
			self.acted.insert(doc.entry.at);
		}
		if let HistoryChange::Edited { field, .. } = &doc.entry.change
			&& let Some(wrote) = self.wrote.get_mut(field.as_str())
		{
			*wrote = mine;
		}
	}

	/// Comes after all entries of the history.
	fn see_ask(&mut self, doc: &AskDoc) {
		if let AskBody::Decision { detail, .. } = &doc.ask.body
			&& self.is_first(&doc.ask)
		{
			self.say(detail.as_ref());
		}
	}

	/// The reason to decline can stand in nothing but the decision that came of it, at the same moment.
	fn is_first(&self, ask: &Ask) -> bool {
		matches!(ask.body, AskBody::Decision { .. }) && self.acted.contains(&ask.created_at)
	}

	fn forget(&self, text: &mut Option<String>) {
		text.take_if(|text| self.said.contains(&hashed(text)));
	}
}

fn of_result(result: &Submission) -> Hashed {
	hashed(&serde_json::to_string(result).expect("a result is JSON"))
}

fn forget_result(result: &mut Submission) {
	*result = Submission { summary: GONE.into(), output: None };
}

fn hashed(text: &str) -> Hashed {
	Sha256::digest(text.as_bytes()).into()
}

/// Every erasure that this database knows, oldest first. A backup may be older than some of them.
pub async fn list(app: &App) -> Result<ErasureList, String> {
	let written_at = Timestamp(jiff::Timestamp::now());
	let read = async { app.store.begin().await?.find::<ErasureDoc>(Query::default()).await };
	let docs = in_time(read).await.map_err(|fault| format!("the erasures cannot be read: {fault:?}"))?;
	Ok(ErasureList { erasures: docs.into_iter().map(|doc| doc.erasure).collect(), written_at })
}

/// Notes that the list is written. Whoever watches the age then sees that the next one is due.
pub async fn note_list(app: &App, list: &ErasureList) -> Result<(), String> {
	let noted = note_time(app, list.written_at.0.as_millisecond());
	in_time(noted).await.map_err(|fault| format!("the list is written, but Guild could not note that: {fault:?}"))
}

async fn note_time(app: &App, written_ms: i64) -> Result<(), Fault> {
	let mut tx = app.store.begin().await?;
	let known: Option<ErasureListDoc> = tx.get(ErasureListDoc::KEY).await?;
	tx.put(&ErasureListDoc { written_ms, raising: known.is_some_and(|doc| doc.raising) }).await?;
	tx.commit().await
}

/// Without any list, the age counts from the first look. So it also grows where nobody ever wrote one.
async fn tell_age_of_list(app: &Shared) -> Result<(), Fault> {
	let now = jiff::Timestamp::now().as_millisecond();
	let known = app.store.look().await?.get::<ErasureListDoc>(ErasureListDoc::KEY).await?;
	let written_ms = match known {
		Some(doc) => doc.written_ms,
		None => {
			note_time(app, now).await?;
			now
		}
	};
	metrics::gauge!("guild_erasure_list_age_seconds").set((now - written_ms).max(0) as f64 / 1000.0);
	Ok(())
}

pub struct Applied {
	/// What a person has to look at.
	pub notes: Vec<String>,
	/// How many workspaces got new event numbers.
	pub raised: usize,
}

/// Prepares a restored database. It raises the event numbers of every workspace and repeats every erasure.
pub async fn apply(app: &Shared, erasures: Vec<Erasure>) -> Result<Applied, String> {
	let listed: BTreeSet<_> = erasures.iter().map(|erasure| &erasure.id).collect();
	let known = list(app).await?.erasures;
	let unlisted: Vec<_> =
		known.iter().filter(|known| !listed.contains(&known.id)).map(|known| known.id.as_str()).collect();
	if !unlisted.is_empty() {
		let unlisted = unlisted.join(", ");
		return Err(format!("the list is older than this database, which also knows {unlisted}. Take a newer list"));
	}
	note_all(app, &erasures).await.map_err(|fault| format!("nothing is erased yet, so do it again: {fault:?}"))?;
	// First, because an erasure sends events too.
	let raised = raise_all(app).await;
	let raised = raised.map_err(|fault| format!("the event numbers are not all raised, so do it again: {fault:?}"))?;
	let mut notes = vec![];
	for erasure in erasures {
		let note = repeat(app, &erasure).await;
		notes.extend(note.map_err(|fault| format!("{} is not finished, so do it again: {fault:?}", erasure.id))?);
	}
	Ok(Applied { notes, raised })
}

/// Receivers remember which event had which number. A database from a backup would give the numbers of the time
/// that it lost to other events, so each workspace goes on above them. Doing it twice does no harm.
async fn raise_all(app: &Shared) -> Result<usize, Fault> {
	struct Job<'a> {
		app: &'a Shared,
	}
	let job = Job { app };
	let raising = async |raising: bool| {
		step!(job, None, |cx| {
			let known: Option<ErasureListDoc> = cx.tx.get(ErasureListDoc::KEY).await?;
			let written_ms = known.map_or(cx.now_ms(), |doc| doc.written_ms);
			cx.tx.put(&ErasureListDoc { written_ms, raising }).await
		})
	};
	raising(true).await?;
	let mut raised = BTreeSet::new();
	each!(job, None, Query::default(), ITEMS_AT_ONCE, |cx, doc: WorkspaceDoc| {
		raised.insert(doc.key());
		raise(cx, doc).await?;
	});
	raising(false).await?;
	Ok(raised.len())
}

async fn raise(cx: &mut Cx<'_>, mut doc: WorkspaceDoc) -> Result<(), Fault> {
	let position = |number| Sequence::new(number).ok_or_else(|| Fault::Internal("the event order ran out".into()));
	let from = position(doc.sequence)?;
	doc.sequence = above(doc.sequence, jiff::Timestamp::now());
	doc.writes += 1;
	let to = position(doc.sequence)?;
	let id = doc.workspace.id.clone();
	// Who has every event still has every event. Otherwise each sweep looks for the rest until a new one comes.
	let connections: Vec<ConnectionDoc> = cx.tx.find(Query::default().starting(format!("{id}/"))).await?;
	for mut doc in connections.into_iter().filter(|doc| doc.connection.acknowledged == from) {
		doc.reach(to);
		cx.tx.put(&doc).await?;
	}
	let kept: Option<KeptDoc> = cx.tx.get(id.as_str()).await?;
	let mut kept = kept.unwrap_or_else(|| KeptDoc::new(id));
	match kept.passed_over.last_mut() {
		// Nothing has happened since the last time.
		Some(last) if last.to == from => last.to = to,
		_ => kept.passed_over.push(PassedOver { from, to }),
	}
	kept.writes += 1;
	cx.tx.put(&doc).await?;
	cx.tx.put(&kept).await
}

/// The microseconds since 1970. A workspace never has a million events in one second, so this is above all that
/// it gave out before this moment, also after an earlier restore of the same backup. A fixed distance would give
/// the same numbers to both. A program that keeps numbers as floating point still reads it exactly.
fn above(sequence: u64, now: jiff::Timestamp) -> u64 {
	let now = u64::try_from(now.as_microsecond()).unwrap_or_default();
	if now > sequence { now } else { sequence + FAR }
}

/// Whether a restore has raised the event numbers of this workspace. By itself, no workspace gets as far.
pub fn is_raised(sequence: u64) -> bool {
	sequence >= FAR
}

/// If this stops halfway, the database knows it, and `refuse_part_of_a_list` lets nobody serve.
async fn note_all(app: &Shared, erasures: &[Erasure]) -> Result<(), Fault> {
	for some in erasures.chunks(AT_ONCE) {
		let store = async {
			let mut tx = app.store.begin().await?;
			for erasure in some {
				let known: Option<ErasureDoc> = tx.get(erasure.id.as_str()).await?;
				let subject = known.and_then(|doc| doc.subject);
				tx.put(&ErasureDoc { erasure: erasure.clone(), subject, looked: false, waits: true }).await?;
			}
			tx.commit().await
		};
		in_time(store).await?;
	}
	Ok(())
}

/// Call this before the first request and before any background work.
pub async fn refuse_part_of_a_list(app: &App) -> Result<(), String> {
	let left = in_time(async {
		let mut tx = app.store.begin().await?;
		let list: Option<ErasureListDoc> = tx.get(ErasureListDoc::KEY).await?;
		let waiting = tx.count::<ErasureDoc>(Query::default().is("waits", 1)).await?;
		Ok((waiting, list.is_some_and(|list| list.raising)))
	});
	match left.await {
		Ok((0, false)) => Ok(()),
		Ok((0, true)) => {
			Err("`guild erasures apply` ended before every workspace had new event numbers. Run it again \
			 with the whole list, and then start Guild"
				.into())
		}
		Ok((count, _)) => Err(format!(
			"the list of erasures was applied only in part, and {count} of them are missing in this database. \
			 Run `guild erasures apply` again with the whole list, and then start Guild"
		)),
		Err(fault) => Err(format!("the erasures cannot be read: {fault:?}")),
	}
}

async fn repeat(app: &Shared, erasure: &Erasure) -> Result<Option<String>, Fault> {
	let job = Job { app, erasure, member: whom(erasure)?, subject: None };
	let here = &erasure.workspace_id;
	let there = step!(job, None, |cx| Ok(cx.tx.get::<WorkspaceDoc>(here.as_str()).await?.is_some()))?;
	let note = step!(job, there.then_some(here), |cx| begin_again(cx, erasure, there).await)?;
	while !boxed(|| go_through(app, erasure.id.as_str())).await? {
		tokio::time::sleep(LOOK).await;
	}
	Ok(note)
}

async fn begin_again(cx: &mut Cx<'_>, erasure: &Erasure, there: bool) -> Result<Option<String>, Fault> {
	let id = whom(erasure)?;
	let doc = member(cx, &erasure.workspace_id, id).await?;
	let erasure = Erasure { state: ErasureState::Running, completed_at: None, ..erasure.clone() };
	let known: Option<ErasureDoc> = cx.tx.get(erasure.id.as_str()).await?;
	let Some(mut doc) = doc.filter(|_| there) else {
		let subject = known.and_then(|doc| doc.subject);
		cx.tx.put(&ErasureDoc { erasure, subject, looked: false, waits: false }).await?;
		return Ok(None);
	};
	let mut note = None;
	if doc.member.active && !erasure.erase_workspace {
		let others = others(cx, &erasure.workspace_id, id).await?;
		let heir = others.iter().find(|other| erasure.new_owner.as_ref() == Some(&other.member.id)).cloned();
		if let Some(heir) = heir {
			let note = format!("{} is now an owner of {}", heir.member.id, erasure.workspace_id);
			doc = hand_over(cx, doc, heir).await?;
			return begin_with(cx, erasure, known, doc).await.map(|()| Some(note));
		}
		// Someone took over before the person was removed, but this backup is older than that.
		let successor = others.into_iter().max_by_key(|other| other.member.role);
		if let Some(mut other) = successor.clone().filter(|other| other.member.role != Role::Owner)
			&& doc.member.role == Role::Owner
		{
			other.member.role = Role::Owner;
			other.member.revision = next(other.member.revision);
			cx.tx.put(&other).await?;
			member_changed(cx, &other.member, &["role"]).await?;
			cx.recheck_agents_of(&other.member.id).await?;
			note = Some(format!("{} is now an owner of {}", other.member.id, erasure.workspace_id));
		}
		match successor {
			Some(other) => leave(cx, doc, other.member.id).await?,
			None => {
				note = Some(format!("{} has no active member", erasure.workspace_id));
				leave(cx, doc.clone(), doc.member.id).await?;
			}
		}
		doc = member(cx, &erasure.workspace_id, id).await?.ok_or_else(not_found)?;
	}
	begin_with(cx, erasure, known, doc).await?;
	Ok(note)
}

async fn begin_with(cx: &mut Cx<'_>, erasure: Erasure, known: Option<ErasureDoc>, doc: MemberDoc) -> Result<(), Fault> {
	begin(cx, &erasure, doc).await?;
	// The backup was made in the middle of this erasure. If the person is a member again, the rest is for the
	// erasure of that record.
	if let Some(subject) = known.and_then(|doc| doc.subject)
		&& !is_back(&mut cx.tx, &erasure, Some(&subject)).await?
	{
		cx.tx.put(&ErasureDoc { erasure, subject: Some(subject), looked: false, waits: false }).await?;
	}
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn id() -> WorkspaceId {
		WorkspaceId::try_from("wsp_01makwx0x1x4w7dx95xjqrfy5j".to_owned()).unwrap()
	}

	#[test]
	fn new_event_numbers_are_above_all_earlier_ones_and_exact_everywhere() {
		let now = jiff::Timestamp::now();
		let later = |seconds| now + jiff::SignedDuration::from_secs(seconds);
		let first = above(7, now);
		// The same backup comes back a minute later. Until then, the workspace gave out a thousand numbers a second.
		assert!(above(7, later(60)) > first + 60_000);
		// The clock was an hour ahead at the time of the first restore.
		let wrong = above(7, later(3600));
		assert_eq!(above(wrong, now), wrong + FAR);
		assert!(above(7, later(100 * 366 * 86_400)) < 1 << 53);
	}

	#[test]
	fn documents_from_before_the_raise_are_read() {
		let kept = serde_json::json!({
			"workspace_id": id(), "gone": Sequence::default(), "held_by": [], "writes": 3
		});
		let kept: KeptDoc = serde_json::from_value(kept).unwrap();
		assert!(!kept.passed(Sequence::new(5).unwrap()));
		let list: ErasureListDoc = serde_json::from_value(serde_json::json!({ "written_ms": 9 })).unwrap();
		assert!(!list.raising);
	}

	#[test]
	fn a_position_counts_as_lost_only_between_the_backup_and_the_new_numbers() {
		let at = |number| Sequence::new(number).unwrap();
		let mut kept = KeptDoc::new(id());
		kept.passed_over = vec![PassedOver { from: at(10), to: at(100) }, PassedOver { from: at(105), to: at(900) }];
		let lost: Vec<u64> = (0..=901).filter(|number| kept.passed(at(*number))).collect();
		assert!(lost.into_iter().eq((11..100).chain(106..900)));
	}
}
