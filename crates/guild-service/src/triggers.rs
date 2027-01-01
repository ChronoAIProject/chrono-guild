//! Schedules and inbound webhooks that create work items for the person who set them up.

use std::sync::atomic::Ordering;

use guild_contract::{
	ask::StopReason,
	common::*,
	error::ErrorCode,
	event::*,
	ids::*,
	lifecycle::{Cause, Status},
	org::*,
	runtime::{IssuedSecret, RotateSecret, Scope},
	signing::{self, GITHUB_HEADER, ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER},
	trigger::*,
	work::*,
};
use guild_rules::switches::{Caller, Switched};
use jiff::Timestamp as Moment;
use serde_json::Value;

use crate::{
	app::Shared,
	boxed::boxed,
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse},
	github::{self, Wish},
	org::{forbidden, next},
	runtimes::rotate,
	schedule::Schedule,
	store::{Doc, Query},
	switches::Offs,
	teams::take,
	texts::Clean,
	vault::sha256,
	work::{at_limit, small},
};

/// In one workspace.
const MOST: usize = 200;
/// A firing that is no later than this counts as on time. The next one cannot be due before.
const ON_TIME_MS: i64 = 300_000;
const LONGEST_HOOK_ID: usize = 255;
/// Issues of one trigger that nobody has begun with.
const MOST_WAITING: u64 = 100;

fn schedule_of(source: &TriggerSource, now: Moment) -> Result<Option<Schedule>, Fault> {
	match source {
		TriggerSource::Schedule { cron, time_zone, .. } => Schedule::parse(cron, time_zone, now).map(Some),
		TriggerSource::Webhook => Ok(None),
		TriggerSource::Github(source) => github::check(source).map(|()| None),
		TriggerSource::Unknown => Err(Fault::field("/source/type", "is not a kind of trigger")),
	}
}

fn next_fire(source: &TriggerSource, now: Moment) -> Result<Option<Timestamp>, Fault> {
	Ok(schedule_of(source, now)?.and_then(|schedule| schedule.after(now)).map(Timestamp))
}

/// Whether the originator may not choose this one any more. Every other error stays one.
fn refused(checked: Result<(), Fault>) -> Result<bool, Fault> {
	match checked {
		Err(Fault::Refused(refusal)) if refusal.code.status() < 429 => Ok(true),
		checked => checked.map(|()| false),
	}
}

/// How the work of a trigger for an issue is found again. `involves_id` takes it too.
fn about(trigger: &TriggerId, number: u64) -> String {
	format!("{trigger}/{number}")
}

/// Assigning a department also puts the work in that department.
pub fn template_department(template: &WorkTemplate) -> Option<&DepartmentId> {
	match &template.assignee {
		Some(Assignee::Department { id, .. }) => Some(id),
		_ => template.department_id.as_ref(),
	}
}

/// The same work as if someone had asked for it.
fn work(template: WorkTemplate, input: Option<Value>) -> CreateWorkItem {
	CreateWorkItem {
		title: template.title,
		goal: template.goal,
		acceptance_criteria: template.acceptance_criteria,
		expected_values: template.expected_values,
		participants: vec![],
		priority: template.priority,
		labels: template.labels,
		department_id: template.department_id,
		project_id: template.project_id,
		parent_id: None,
		blocked_by: vec![],
		assignee: template.assignee,
		originator_subject: None,
		creator_ref: None,
		follows_id: None,
		checks_id: None,
		blocker_failed: template.blocker_failed,
		on_failure: template.on_failure,
		review: template.review,
		due_at: None,
		not_before: None,
		resources: template.resources,
		input,
		limits: template.limits,
		start: true,
		extensions: Extensions::default(),
	}
}

impl Cx<'_> {
	/// Whoever may read all work here may read what triggers create.
	async fn reads_triggers(&mut self) -> Result<(), Fault> {
		let who = self.enter().await?;
		match who.connection() {
			Some(connection) if !connection.scopes.contains(&Scope::WorkspaceRead) => {
				Err(forbidden("The connection has no `workspace_read` scope."))
			}
			_ => Ok(()),
		}
	}

	async fn trigger(&mut self) -> Result<TriggerDoc, Fault> {
		let id: TriggerId = self.path_id("trigger_id")?;
		self.tx.get(&within(&self.workspace_id(), &id)).await?.ok_or_else(not_found)
	}

	/// The trigger in the path, for its originator or an admin.
	pub(crate) async fn own_trigger(&mut self) -> Result<(Who, TriggerDoc), Fault> {
		let who = self.enter().await?;
		let doc = self.trigger().await?;
		if !matches!(doc.trigger.source, TriggerSource::Schedule { .. }) {
			self.need_person()?;
		}
		self.changes_trigger_as(&who, &doc)?;
		Ok((who, doc))
	}

	/// As whom the caller changes it. It is theirs, or they are an admin.
	fn changes_trigger_as(&self, who: &Who, doc: &TriggerDoc) -> Result<Caller, Fault> {
		let Who::Member(member) = who else { return Err(forbidden("Only a person can do this.")) };
		let by = self.changes_as(member, member.id == doc.trigger.originator);
		by.ok_or_else(|| forbidden("Only the trigger's originator or an admin can do this."))
	}

	/// Whether both the caller and the originator could give this work. `old` is what a change starts from.
	async fn check_template(
		&mut self,
		who: &Who,
		originator: &MemberId,
		template: &WorkTemplate,
		old: Option<&WorkTemplate>,
	) -> Result<(), Fault> {
		let mut clean = Clean::default();
		if let Some(old) = old {
			clean = clean.keeps([&old.title]).keeps(&old.labels).keeps_resources(&old.resources);
		}
		let mut wanted = work(template.clone(), None);
		let checked = async {
			self.check_parts(&mut wanted, &clean).await?;
			self.check_people(who, originator, &wanted, old).await
		};
		checked.await.map_err(|fault: Fault| fault.under("/template"))
	}

	async fn trigger_changed(&mut self, trigger: &Trigger, fields: &[&str], deleted: bool) -> Result<(), Fault> {
		let change = Changed {
			id: trigger.id.clone(),
			revision: trigger.revision,
			fields: fields.iter().map(|field| (*field).to_owned()).collect(),
		};
		let body = EventBody::TriggerUpdated(TriggerChanged { change, enabled: trigger.enabled, deleted });
		self.emit(trigger.id.as_str(), Default::default(), body).await.map(drop)
	}

	async fn disable(&mut self, doc: &mut TriggerDoc) -> Result<(), Fault> {
		let mut offs = Offs::of_trigger(doc);
		offs.add(self.switched_off(OffReason::OriginatorGone));
		let trigger = &mut doc.trigger;
		(trigger.enabled, trigger.next_fire_at) = (false, None);
		(trigger.switched_off, doc.also_off) = offs.split();
		trigger.revision = next(trigger.revision);
		trigger.updated_at = self.time();
		self.tx.put(doc).await?;
		self.trigger_changed(&doc.trigger, &["enabled", "switched_off"], false).await
	}

	pub async fn disable_triggers_of(&mut self, member: &MemberId) -> Result<(), Fault> {
		let theirs = Query::default().is("originator", member.as_str());
		for mut doc in self.tx.find::<TriggerDoc>(theirs).await? {
			if doc.trigger.enabled {
				self.disable(&mut doc).await?;
			}
		}
		Ok(())
	}

	/// The originator with the rights that they have now. If they may give no work any more, it disables the trigger
	/// and returns nothing.
	async fn acts_for(&mut self, doc: &mut TriggerDoc) -> Result<Option<Member>, Fault> {
		let owner = self.workspace().workspace.owner.clone();
		let member = match self.member(&doc.trigger.originator).await? {
			Some(member) => self.here(&owner, member)?,
			None => None,
		};
		let member = member.filter(|member| member.role >= Role::Member);
		if member.is_none() {
			self.disable(doc).await?;
		}
		Ok(member)
	}

	/// Creates the work item, unless the originator may not any more. `issue` is the number of the one that it is about.
	async fn fire(
		&mut self,
		doc: &mut TriggerDoc,
		mut wanted: CreateWorkItem,
		issue: Option<u64>,
		fired_for: Timestamp,
	) -> Result<Option<Firing>, Fault> {
		let Some(member) = self.acts_for(doc).await? else { return Ok(None) };
		if wanted.start && self.queue_is_full().await? {
			return self.fired(&doc.trigger.id, FiringOutcome::LeftOut, None, fired_for).await.map(Some);
		}
		let originator = member.id.clone();
		self.actor = Actor::Trigger(doc.trigger.id.clone());
		if let Some(Assignee::Department { id, .. }) = &wanted.assignee {
			wanted.department_id = Some(id.clone());
		}
		let who = Who::Member(member);
		let gone = match &wanted.assignee {
			// If nobody can have the role any more, its leader is asked like for other work.
			Some(Assignee::Department { id, .. }) => refused(self.open_department(id, "/assignee/id").await)?,
			Some(assignee) => {
				refused(self.check_assignee(&who, &originator, assignee).await)?
					|| refused(self.must_listen(&who, assignee).await)?
			}
			None => false,
		};
		if let ReviewPolicy::Reviewer { reviewer } = &mut wanted.review
			&& refused(self.check_party(&who, &originator, &assignee_of(reviewer), "/review/reviewer/id").await)?
		{
			let contact = self.workspace().workspace.escalation_contact.clone();
			let works = wanted.assignee == Some(Assignee::Member(contact.clone()));
			*reviewer = Party::Member(if works { originator.clone() } else { contact });
		}
		let mut item = self.create(wanted, originator, None, None, None).await?;
		if let Some(number) = issue {
			item.involved.extend([doc.trigger.id.to_string(), about(&doc.trigger.id, number)]);
			self.tx.put(&item).await?;
		}
		let id = item.item.id.clone();
		if gone {
			// As if it had been given before the assignee went away. A leader or a person hears of it.
			boxed(|| self.take_away(item, "The assignee of the trigger can no longer take the work.")).await?;
		}
		doc.last_item = Some(id.clone());
		doc.trigger.last_fired_at = Some(fired_for);
		self.fired(&doc.trigger.id, FiringOutcome::Created, Some(id), fired_for).await.map(Some)
	}

	async fn queue_is_full(&mut self) -> Result<bool, Fault> {
		refused(self.room_here::<ItemDoc>(StopReason::QueuedWorkItems).await)
	}

	async fn fired(
		&mut self,
		id: &TriggerId,
		outcome: FiringOutcome,
		work_item_id: Option<WorkItemId>,
		fired_for: Timestamp,
	) -> Result<Firing, Fault> {
		self.actor = Actor::Trigger(id.clone());
		// Nobody hears of a message that is left out for another reason.
		let reason = (outcome == FiringOutcome::LeftOut).then_some(LeftOut::TooMany);
		let body = TriggerFired { id: id.clone(), outcome, work_item_id: work_item_id.clone(), fired_for, reason };
		self.emit(id.as_str(), Default::default(), EventBody::TriggerFiredEvent(body)).await?;
		Ok(Firing { trigger_id: id.clone(), outcome, work_item_id, fired_for, reason })
	}

	/// The stop is over. Each schedule whose time came meanwhile is due now, and its `missed` decides.
	pub async fn release_schedules(&mut self) -> Result<(), Fault> {
		let all = Query::default().is("workspace", self.workspace_id().as_str());
		for mut doc in self.tx.find::<TriggerDoc>(all).await? {
			let Some(held) = doc.held_fire.take() else { continue };
			if doc.trigger.enabled {
				doc.trigger.next_fire_at = Some(held);
			}
			self.tx.put(&doc).await?;
		}
		Ok(())
	}

	/// Fires a schedule for the last moment that has come, and moves it to the next one.
	async fn fire_schedule(&mut self, mut doc: TriggerDoc) -> Result<(), Fault> {
		let TriggerSource::Schedule { missed, overlap, .. } = doc.trigger.source else { return Ok(()) };
		let Some(due) = doc.trigger.next_fire_at.filter(|due| doc.trigger.enabled && due.0 <= self.now) else {
			return Ok(());
		};
		let Some(schedule) = schedule_of(&doc.trigger.source, self.now)? else { return Ok(()) };
		doc.trigger.next_fire_at = schedule.after(self.now).map(Timestamp);
		if self.is_stopped() {
			doc.held_fire = doc.held_fire.or(Some(due));
			return self.tx.put(&doc).await;
		}
		if self.open_workspace().is_err() {
			return self.tx.put(&doc).await;
		}
		let latest = Timestamp(schedule.latest(due.0, self.now));
		let late = self.now_ms() - latest.0.as_millisecond() > ON_TIME_MS;
		let id = doc.trigger.id.clone();
		if missed == Missed::Skip && (late || latest != due) {
			// One event stands for all that were missed.
			let last = if late { latest } else { Timestamp(schedule.before(due.0, latest.0)) };
			self.fired(&id, FiringOutcome::SkippedMissed, None, last).await?;
			if late {
				return self.tx.put(&doc).await;
			}
		}
		let previous = match &doc.last_item {
			Some(id) if overlap == Overlap::Skip => Some(self.item(id).await?),
			_ => None,
		};
		if let Some(open) = previous.filter(|doc| !doc.item.status.is_terminal()) {
			self.fired(&id, FiringOutcome::SkippedOverlap, Some(open.item.id.clone()), latest).await?;
			return self.tx.put(&doc).await;
		}
		let wanted = work(doc.trigger.template.clone(), None);
		if self.fire(&mut doc, wanted, None, latest).await?.is_some() {
			self.tx.put(&doc).await?;
		}
		Ok(())
	}
}

pub async fn list_triggers(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.reads_triggers().await?;
	let query: PageQuery = cx.query()?;
	let all = Query::default().is("workspace", cx.workspace_id().as_str());
	cx.page(all, query.limit, query.cursor, |doc: TriggerDoc| Some(doc.trigger)).await
}

pub async fn get_trigger(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.reads_triggers().await?;
	Reply::json(200, &cx.trigger().await?.trigger)
}

pub async fn create_trigger(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: CreateTrigger = cx.body()?;
	let Who::Member(member) = &who else { return Err(forbidden("Only a person can do this.")) };
	if member.role < Role::Member {
		return Err(forbidden("This needs the role `member` or higher."));
	}
	cx.open_workspace()?;
	let originator = member.id.clone();
	let all = Query::default().is("workspace", cx.workspace_id().as_str());
	if cx.tx.count::<TriggerDoc>(all).await? >= MOST as u64 {
		let why = format!("These are all {MOST} triggers that a workspace may have. Delete one first.");
		return Err(Fault::Refused(at_limit(&why, StopReason::TriggersPerWorkspace)));
	}
	let next_fire_at = next_fire(&wanted.source, cx.now)?;
	Clean::default().name("/name", &wanted.name)?;
	cx.check_template(&who, &originator, &wanted.template, None).await?;
	let id: TriggerId = cx.id();
	let trigger = Trigger {
		id: id.clone(),
		revision: Revision(1),
		name: wanted.name,
		enabled: true,
		switched_off: None,
		source: wanted.source,
		template: wanted.template,
		originator,
		next_fire_at,
		last_fired_at: None,
		created_at: cx.time(),
		updated_at: cx.time(),
	};
	let mut doc = TriggerDoc {
		also_off: vec![],
		workspace_id: cx.workspace_id(),
		trigger: trigger.clone(),
		secrets: vec![],
		last_item: None,
		held_fire: None,
	};
	let mut signing_secret = None;
	if is_hook(&trigger.source) {
		let secret = cx.app.new_signing_secret();
		doc.secrets
			.push(SealedSecret { sealed: cx.app.keys.seal::<TriggerDoc>(&doc.key(), &secret)?, expires_ms: None });
		signing_secret = Some(IssuedSecret { secret, previous_expires_at: None });
	}
	cx.target = Some(id.to_string());
	cx.tx.put(&doc).await?;
	cx.trigger_changed(&trigger, &[], false).await?;
	Reply::json(201, &CreatedTrigger { trigger, signing_secret })
}

pub async fn update_trigger(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, mut doc) = cx.own_trigger().await?;
	cx.if_match(doc.trigger.revision)?;
	let (mut wanted, sent): (UpdateTrigger, _) = cx.body_with_fields()?;
	let old = &doc.trigger.template;
	if let Some(template) = &mut wanted.template
		&& let Some(Assignee::Department { id, role }) = &mut template.assignee
		&& let Some(Assignee::Department { id: previous, role: kept }) = &old.assignee
		&& *id == *previous
		&& sent.pointer("/template/assignee/role").is_none()
	{
		role.clone_from(kept);
	}
	if let Some(template) = &mut wanted.template {
		template.blocker_failed = template.blocker_failed.or(old.blocker_failed);
		template.on_failure = template.on_failure.or(old.on_failure);
		if template_department(template) == template_department(old) {
			crate::review::keep_role(&mut template.review, &old.review, &sent["template"]["review"]);
		}
	}
	drop(sent);
	if let Some(template) = &wanted.template
		&& (crate::work::raises(&old.limits, &template.limits)
			|| old.review != ReviewPolicy::None && template.review != old.review)
	{
		cx.need_person()?;
	}
	let originator = doc.trigger.originator.clone();
	let clean = Clean::default().keeps([&doc.trigger.name]);
	wanted.name.iter().try_for_each(|name| clean.name("/name", name))?;
	if let Some(source) = &wanted.source
		&& std::mem::discriminant(source) != std::mem::discriminant(&doc.trigger.source)
	{
		return Err(refuse(ErrorCode::InvalidState, "A trigger keeps the type of its source. Create another one."));
	}
	let by = cx.changes_trigger_as(&who, &doc)?;
	let before = Offs::of_trigger(&doc);
	let mut offs = before.clone();
	if let Some(on) = wanted.enabled {
		offs.switch(on, Switched::Trigger, by, |reason| cx.switched_off(reason))?;
	}
	// One that was switched off before Guild kept a reason has none.
	let enabled = wanted.enabled.map_or(doc.trigger.enabled, |_| offs.is_empty());
	if enabled && !doc.trigger.enabled {
		cx.open_workspace()?;
		if !cx.able(&originator).await? {
			return Err(refuse(ErrorCode::InvalidState, "The trigger's originator can no longer give work here."));
		}
	}
	if let Some(template) = wanted.template.as_ref().filter(|template| **template != doc.trigger.template) {
		if !cx.able(&originator).await? {
			return Err(refuse(ErrorCode::InvalidState, "The trigger's originator can no longer give work here."));
		}
		cx.check_template(&who, &originator, template, Some(&doc.trigger.template)).await?;
	}
	let old = &mut doc.trigger;
	let mut fields = take!(wanted into old, name source template);
	if old.enabled != enabled {
		old.enabled = enabled;
		fields.push("enabled");
	}
	if offs != before {
		(old.switched_off, doc.also_off) = offs.split();
		fields.push("switched_off");
	}
	if !fields.is_empty() {
		if fields.contains(&"source") || fields.contains(&"enabled") {
			let next = next_fire(&old.source, cx.now)?;
			old.next_fire_at = next.filter(|_| old.enabled);
		}
		old.revision = next(old.revision);
		old.updated_at = cx.time();
		cx.tx.put(&doc).await?;
		cx.trigger_changed(&doc.trigger, &fields, false).await?;
		cx.changed_fields.extend(fields.into_iter().map(str::to_owned));
	}
	Reply::json(200, &doc.trigger)
}

/// Nothing is kept of it but its events. What it created stays.
pub async fn delete_trigger(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let key = within(&cx.workspace_id(), &cx.path_id::<TriggerId>("trigger_id")?);
	let Some(mut doc) = cx.tx.get::<TriggerDoc>(&key).await? else { return Ok(Reply::empty()) };
	cx.changes_trigger_as(&who, &doc)?;
	doc.trigger.enabled = false;
	doc.trigger.revision = next(doc.trigger.revision);
	cx.tx.delete::<TriggerDoc>(&key);
	cx.trigger_changed(&doc.trigger, &["deleted"], true).await?;
	cx.changed_fields.push("deleted".into());
	Ok(Reply::empty())
}

pub async fn rotate_trigger_secret(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (_, mut doc) = cx.own_trigger().await?;
	let wanted: RotateSecret = cx.body()?;
	if !is_hook(&doc.trigger.source) {
		return Err(refuse(ErrorCode::InvalidState, "Only `webhook` and `github` have a secret."));
	}
	let record = doc.key();
	let issued = rotate::<TriggerDoc>(cx, &record, &mut doc.secrets, wanted.overlap_seconds)?;
	cx.tx.put(&doc).await?;
	Reply::json(200, &issued)
}

pub async fn receive_hook(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let id: TriggerId = cx.path_id("trigger_id")?;
	let found: Vec<TriggerDoc> = cx.tx.find(Query::default().is("hook", id.as_str())).await?;
	let doc = found.into_iter().next().ok_or_else(not_found)?;
	match doc.trigger.source.clone() {
		TriggerSource::Github(source) => cx.receive_issue(doc, &source).await,
		_ => cx.receive_message(doc).await,
	}
}

fn unsigned() -> Fault {
	refuse(ErrorCode::SignatureInvalid, "The signature or timestamp did not verify.")
}

impl Cx<'_> {
	async fn receive_message(&mut self, mut doc: TriggerDoc) -> Result<Reply, Fault> {
		let header = |name: &str| self.header(name).ok_or_else(unsigned);
		let (message, sent, signatures) = (header(ID_HEADER)?, header(TIMESTAMP_HEADER)?, header(SIGNATURE_HEADER)?);
		if message.is_empty() || message.len() > LONGEST_HOOK_ID {
			return Err(Fault::field(ID_HEADER, "is 1 to 255 characters"));
		}
		let mut secrets = vec![];
		for secret in doc.secrets_at(self.now_ms()) {
			secrets.push(self.app.secret::<TriggerDoc>(&doc.key(), secret).await?);
		}
		let (body, now) = (&self.call().body, self.now.as_second());
		signing::verify(&secrets, message, sent, signatures, body, now).map_err(|_| unsigned())?;
		self.count_message(&doc).await?;
		let key = FiringDoc::key_of(&doc.workspace_id, &doc.trigger.id, message);
		if let Some(first) = self.tx.get::<FiringDoc>(&key).await? {
			return Reply::json(200, &first.firing);
		}
		self.enter_for(&doc).await?;
		self.may_go_on()?;
		let HookPayload(input) = self.body()?;
		small("input", Some(&input))?;
		let wanted = work(doc.trigger.template.clone(), Some(input));
		let Some(firing) = self.fire(&mut doc, wanted, None, self.time()).await? else { return self.disabled() };
		if firing.outcome == FiringOutcome::LeftOut {
			return self.no_room();
		}
		self.tx.put(&doc).await?;
		self.tx.put(&FiringDoc { key, firing: firing.clone(), received_ms: self.now_ms() }).await?;
		Reply::json(200, &firing)
	}

	/// GitHub signs the body and nothing else. So the body is also what tells a repeat, and not the id beside it.
	async fn receive_issue(&mut self, mut doc: TriggerDoc, source: &GithubIssues) -> Result<Reply, Fault> {
		let signature = self.header(GITHUB_HEADER).ok_or_else(unsigned)?;
		let mut secrets = vec![];
		for secret in doc.secrets_at(self.now_ms()) {
			secrets.push(self.app.secret_text::<TriggerDoc>(&doc.key(), secret).await?);
		}
		let call = self.call();
		if !signing::is_from_github(&secrets, signature, &call.body) {
			return Err(unsigned());
		}
		let key = FiringDoc::key_of(&doc.workspace_id, &doc.trigger.id, &sha256(&[&call.body]));
		let first = self.tx.get::<FiringDoc>(&key).await?.map(|first| first.firing);
		let firing = match first {
			Some(first) => first,
			None => {
				self.enter_for(&doc).await?;
				let event = self.header("x-github-event").unwrap_or_default();
				let wish = match github::read(source, event, &call.body, self.now_ms())? {
					Ok(wish) => self.grant(&mut doc, wish).await?,
					Err(reason) => Granted::Nothing(reason),
				};
				match wish {
					Granted::Disabled => return self.disabled(),
					Granted::Nothing(reason) => Firing {
						trigger_id: doc.trigger.id.clone(),
						outcome: FiringOutcome::LeftOut,
						work_item_id: None,
						fired_for: self.time(),
						reason: Some(reason),
					},
					Granted::Firing(firing) if firing.outcome == FiringOutcome::LeftOut => return self.no_room(),
					Granted::Firing(firing) => {
						self.tx.put(&FiringDoc { key, firing: firing.clone(), received_ms: self.now_ms() }).await?;
						firing
					}
				}
			}
		};
		Reply::json(200, &firing)
	}

	/// What becomes of an issue. It has at most one work item of this trigger that is not closed, whatever comes and in
	/// whatever order. The workspace takes one change after the other, so two messages never both create one.
	async fn grant(&mut self, doc: &mut TriggerDoc, wish: Wish) -> Result<Granted, Fault> {
		self.count_message(doc).await?;
		self.may_go_on()?;
		let (repository, number) = match &wish {
			Wish::Work { issue, .. } => (&issue.repository, issue.number),
			Wish::Closed { repository, number } => (repository, *number),
		};
		let id = doc.trigger.id.clone();
		let open = Query::default().is("workspace", self.workspace_id().as_str()).is("open", 1);
		let open: Vec<ItemDoc> = self.tx.find(open.is("involved", about(&id, number))).await?;
		// The trigger can have been for another repository before.
		let of = |item: &ItemDoc| {
			let input: Value = serde_json::from_str(item.item.input.as_ref()?.get()).ok()?;
			Some(input.get("repository")?.as_str()?.to_owned())
		};
		let open = open.into_iter().find(|item| of(item).is_some_and(|name| name.eq_ignore_ascii_case(repository)));
		let now = self.time();
		let fired = match (wish, open) {
			(Wish::Work { issue, asked: true, .. }, Some(mut item)) if item.item.status == Status::Backlog => {
				if self.acts_for(doc).await?.is_none() {
					return Ok(Granted::Disabled);
				}
				if self.queue_is_full().await? {
					return self.fired(&id, FiringOutcome::LeftOut, None, now).await.map(Granted::Firing);
				}
				self.actor = Actor::Trigger(id.clone());
				// Its author can have changed it since. The person who asks for it now has seen it as it is now.
				let input = serde_json::to_value(&issue).map_err(Fault::internal)?;
				let old = item
					.item
					.input
					.as_ref()
					.map(|v| serde_json::from_str::<Value>(v.get()))
					.transpose()
					.map_err(Fault::internal)?;
				if old.as_ref() != Some(&input) {
					item.item.input = Some(serde_json::value::to_raw_value(&input).map_err(Fault::internal)?);
					self.edited(&mut item, &["input"]).await?;
				}
				self.go(&mut item, Cause::Start, None).await?;
				doc.trigger.last_fired_at = Some(now);
				self.tx.put(doc).await?;
				self.fired(&id, FiringOutcome::Started, Some(item.item.id.clone()), now).await?
			}
			(Wish::Work { .. }, Some(item)) => Firing {
				trigger_id: id,
				outcome: FiringOutcome::AlreadyOpen,
				work_item_id: Some(item.item.id.clone()),
				fired_for: now,
				reason: None,
			},
			(Wish::Work { issue, starts, .. }, None) => {
				let waiting = Query::default().is("involved", id.as_str()).is("status", word(Status::Backlog));
				if !starts && self.tx.count::<ItemDoc>(waiting).await? >= MOST_WAITING {
					return Ok(Granted::Nothing(LeftOut::TooMany));
				}
				let input = serde_json::to_value(&issue).map_err(Fault::internal)?;
				small("input", Some(&input))?;
				let mut wanted = work(doc.trigger.template.clone(), Some(input));
				wanted.title = github::title(&wanted.title, number);
				wanted.resources.push(github::link(&issue));
				wanted.start = starts;
				let Some(firing) = self.fire(doc, wanted, Some(number), now).await? else {
					return Ok(Granted::Disabled);
				};
				self.tx.put(doc).await?;
				firing
			}
			(Wish::Closed { .. }, Some(item)) if item.item.status == Status::Backlog && item.item.fence.is_none() => {
				self.actor = Actor::Trigger(id.clone());
				let item_id = item.item.id.clone();
				boxed(|| self.close(item, Cause::Cancel, Some("The issue was closed at GitHub.".into()))).await?;
				self.fired(&id, FiringOutcome::Withdrawn, Some(item_id), now).await?
			}
			(Wish::Closed { .. }, _) => return Ok(Granted::Nothing(LeftOut::Event)),
		};
		Ok(Granted::Firing(fired))
	}

	/// Only a sender with the secret uses up the limit, and a transaction that runs again counts once.
	async fn count_message(&self, doc: &TriggerDoc) -> Result<(), Fault> {
		if !self.call().counted.swap(true, Ordering::Relaxed) {
			self.app.count_message(doc.trigger.id.as_str()).await?;
		}
		Ok(())
	}

	/// Whoever sends to a trigger that is off learns only that it is not there.
	async fn enter_for(&mut self, doc: &TriggerDoc) -> Result<(), Fault> {
		self.load_workspace(doc.workspace_id.as_str()).await?;
		if !doc.trigger.enabled || self.open_workspace().is_err() {
			return Err(not_found());
		}
		Ok(())
	}

	/// Too much work is queued. The sender can send the message again, because nothing is dropped after a 200. The
	/// event about it must be stored.
	fn no_room(&self) -> Result<Reply, Fault> {
		let why = "The workspace has as many queued work items as it may. Send this again later.";
		let refusal = at_limit(why, StopReason::QueuedWorkItems);
		Reply::json(409, &refusal.problem(&self.call().request_id))
	}

	/// The trigger has just been disabled, and that must be stored.
	fn disabled(&self) -> Result<Reply, Fault> {
		let Fault::Refused(refusal) = not_found() else { return Err(not_found()) };
		Reply::json(404, &refusal.problem(&self.call().request_id))
	}
}

enum Granted {
	Firing(Firing),
	Nothing(LeftOut),
	/// The originator may give no work any more.
	Disabled,
}

/// Fires a schedule that is due.
pub async fn fire(app: &Shared, key: &str, asks: bool) -> Result<(), Fault> {
	let _turn = app.turns.take(workspace_of(key)).await;
	let mut cx = Cx::begin(app, None).await?;
	cx.asks = asks;
	cx.load_workspace(workspace_of(key)).await?;
	if let Some(doc) = cx.tx.get::<TriggerDoc>(key).await? {
		cx.fire_schedule(doc).await?;
	}
	cx.commit().await
}
