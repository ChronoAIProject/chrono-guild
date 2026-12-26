//! Schedules and inbound webhooks that create work items for the person who set them up.

use std::sync::atomic::Ordering;

use guild_contract::{
	ask::StopReason,
	common::*,
	error::ErrorCode,
	event::*,
	ids::*,
	org::*,
	runtime::{IssuedSecret, RotateSecret, Scope},
	signing::{self, ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER},
	trigger::*,
	work::*,
};
use jiff::Timestamp as Moment;
use serde_json::Value;

use crate::{
	app::Shared,
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, not_found, refuse},
	org::{forbidden, next},
	runtimes::rotate,
	schedule::Schedule,
	store::{Doc, Query},
	switches::Offs,
	teams::take,
	texts::Clean,
	work::{at_limit, small},
};

/// In one workspace.
const MOST: usize = 200;
/// A firing that is no later than this counts as on time. The next one cannot be due before.
const ON_TIME_MS: i64 = 300_000;
const LONGEST_HOOK_ID: usize = 255;

fn schedule_of(source: &TriggerSource, now: Moment) -> Result<Option<Schedule>, Fault> {
	match source {
		TriggerSource::Schedule { cron, time_zone, .. } => Schedule::parse(cron, time_zone, now).map(Some),
		TriggerSource::Webhook => Ok(None),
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

/// The same work as if someone had asked for it.
fn work(template: WorkTemplate, input: Option<Value>) -> CreateWorkItem {
	CreateWorkItem {
		title: template.title,
		goal: template.goal,
		acceptance_criteria: template.acceptance_criteria,
		expected_values: template.expected_values,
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
	async fn own_trigger(&mut self) -> Result<(Who, TriggerDoc), Fault> {
		let who = self.enter().await?;
		let doc = self.trigger().await?;
		self.owns(&who, &doc)?;
		Ok((who, doc))
	}

	/// Whether it is the caller's own. If it is not, the caller must be an admin.
	fn owns(&self, who: &Who, doc: &TriggerDoc) -> Result<bool, Fault> {
		let Who::Member(member) = who else { return Err(forbidden("Only a person can do this.")) };
		let own = member.role >= Role::Member && member.id == doc.trigger.originator;
		if !own && member.role < Role::Admin {
			return Err(forbidden("Only the trigger's originator or an admin can do this."));
		}
		Ok(own)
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
		let trigger = &mut doc.trigger;
		(trigger.enabled, trigger.next_fire_at) = (false, None);
		trigger.switched_off = Some(self.switched_off(OffReason::OriginatorGone));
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

	/// Creates the work item, with the rights that the originator has now. If they have none any more, it
	/// disables the trigger and returns nothing.
	async fn fire(
		&mut self,
		doc: &mut TriggerDoc,
		input: Option<Value>,
		fired_for: Timestamp,
	) -> Result<Option<Firing>, Fault> {
		let originator = doc.trigger.originator.clone();
		let owner = self.workspace().workspace.owner.clone();
		let member = match self.member(&originator).await? {
			Some(member) => self.here(&owner, member)?,
			None => None,
		};
		let Some(member) = member.filter(|member| member.role >= Role::Member) else {
			self.disable(doc).await?;
			return Ok(None);
		};
		self.actor = Actor::Trigger(doc.trigger.id.clone());
		let mut wanted = work(doc.trigger.template.clone(), input);
		if let Some(Assignee::Department(id)) = &wanted.assignee {
			wanted.department_id = Some(id.clone());
		}
		let who = Who::Member(member);
		let gone = match &wanted.assignee {
			Some(assignee) => refused(self.check_assignee(&who, &originator, assignee).await)?,
			None => false,
		};
		if let ReviewPolicy::Reviewer { reviewer } = &mut wanted.review
			&& refused(self.check_party(&who, &originator, &assignee_of(reviewer), "/review/reviewer/id").await)?
		{
			let contact = self.workspace().workspace.escalation_contact.clone();
			let works = wanted.assignee == Some(Assignee::Member(contact.clone()));
			*reviewer = Party::Member(if works { originator.clone() } else { contact });
		}
		let item = self.create(wanted, originator, None, None, None).await?;
		let id = item.item.id.clone();
		if gone {
			// As if it had been given before the assignee went away. A leader or a person hears of it.
			self.take_away(vec![item], "The assignee of the trigger can no longer take the work.").await?;
		}
		doc.last_item = Some(id.clone());
		doc.trigger.last_fired_at = Some(fired_for);
		self.fired(&doc.trigger.id, FiringOutcome::Created, Some(id), fired_for).await.map(Some)
	}

	async fn fired(
		&mut self,
		id: &TriggerId,
		outcome: FiringOutcome,
		work_item_id: Option<WorkItemId>,
		fired_for: Timestamp,
	) -> Result<Firing, Fault> {
		self.actor = Actor::Trigger(id.clone());
		let body = TriggerFired { id: id.clone(), outcome, work_item_id: work_item_id.clone(), fired_for };
		self.emit(id.as_str(), Default::default(), EventBody::TriggerFiredEvent(body)).await?;
		Ok(Firing { trigger_id: id.clone(), outcome, work_item_id, fired_for })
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
		if self.fire(&mut doc, None, latest).await?.is_some() {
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
	if trigger.source == TriggerSource::Webhook {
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
	let wanted: UpdateTrigger = cx.body()?;
	let originator = doc.trigger.originator.clone();
	let clean = Clean::default().keeps([&doc.trigger.name]);
	wanted.name.iter().try_for_each(|name| clean.name("/name", name))?;
	if let Some(source) = &wanted.source
		&& std::mem::discriminant(source) != std::mem::discriminant(&doc.trigger.source)
	{
		return Err(refuse(ErrorCode::InvalidState, "A trigger keeps the type of its source. Create another one."));
	}
	let own = cx.owns(&who, &doc)?;
	let before = Offs::new(doc.trigger.switched_off.as_ref(), &doc.also_off);
	let mut offs = before.clone();
	match wanted.enabled {
		Some(false) => offs.add(cx.switched_off(if own { OffReason::Owner } else { OffReason::Admin })),
		Some(true) => offs.lift(|reason| match reason {
			OffReason::NewOwner | OffReason::Admin => {
				matches!(&who, Who::Member(member) if member.role >= Role::Admin)
			}
			OffReason::Owner => own,
			OffReason::OriginatorGone | OffReason::Unknown => true,
		})?,
		None => {}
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
	cx.owns(&who, &doc)?;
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
	if doc.trigger.source != TriggerSource::Webhook {
		return Err(refuse(ErrorCode::InvalidState, "Only a webhook has a secret."));
	}
	let record = doc.key();
	let issued = rotate::<TriggerDoc>(cx, &record, &mut doc.secrets, wanted.overlap_seconds)?;
	cx.tx.put(&doc).await?;
	Reply::json(200, &issued)
}

pub async fn receive_hook(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let refused = || refuse(ErrorCode::SignatureInvalid, "The signature or timestamp did not verify.");
	let id: TriggerId = cx.path_id("trigger_id")?;
	let found: Vec<TriggerDoc> = cx.tx.find(Query::default().is("hook", id.as_str())).await?;
	let mut doc = found.into_iter().next().ok_or_else(not_found)?;
	let header = |name: &str| cx.header(name).ok_or_else(refused);
	let (message, sent, signatures) = (header(ID_HEADER)?, header(TIMESTAMP_HEADER)?, header(SIGNATURE_HEADER)?);
	if message.is_empty() || message.len() > LONGEST_HOOK_ID {
		return Err(Fault::field(ID_HEADER, "is 1 to 255 characters"));
	}
	let mut secrets = vec![];
	for secret in doc.secrets.iter().filter(|secret| secret.expires_ms.is_none_or(|at| at > cx.now_ms())) {
		secrets.push(cx.app.secret::<TriggerDoc>(&doc.key(), &secret.sealed).await?);
	}
	signing::verify(&secrets, message, sent, signatures, &cx.call().body, cx.now.as_second()).map_err(|_| refused())?;
	// Only a sender with the secret uses up the limit, and a transaction that runs again counts once.
	if !cx.call().counted.swap(true, Ordering::Relaxed) {
		cx.app.count_message(id.as_str()).await?;
	}
	let key = FiringDoc::key_of(&doc.workspace_id, &id, message);
	if let Some(first) = cx.tx.get::<FiringDoc>(&key).await? {
		return Reply::json(200, &first.firing);
	}
	cx.load_workspace(doc.workspace_id.as_str()).await?;
	if !doc.trigger.enabled || cx.open_workspace().is_err() {
		return Err(not_found());
	}
	cx.may_go_on()?;
	let HookPayload(input) = cx.body()?;
	small("input", Some(&input))?;
	let Some(firing) = cx.fire(&mut doc, Some(input), cx.time()).await? else {
		// It is disabled now, and that must be stored.
		let Fault::Refused(refusal) = not_found() else { return Err(not_found()) };
		return Reply::json(404, &refusal.problem(&cx.call().request_id));
	};
	cx.tx.put(&doc).await?;
	cx.tx.put(&FiringDoc { key, firing: firing.clone(), received_ms: cx.now_ms() }).await?;
	Reply::json(200, &firing)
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
