//! What one person should look at, and what admins can look back on.
//!
//! An entry follows from an event and is stored with it, so whoever reads the events finds the reason. Only
//! `events_held` has no event, because nothing happened.

use std::collections::BTreeMap;

use guild_contract::{common::*, event::*, ids::*, inbox::*, lifecycle::*, org::*, runtime::*};

use crate::{
	cx::{Cx, Pages, Reply, Who},
	docs::*,
	fault::{Fault, not_found},
	org::forbidden,
	store::Query,
};

/// What an entry is about.
#[derive(Clone, Default)]
struct About {
	work_item_id: Option<WorkItemId>,
	ask_id: Option<AskId>,
	comment_id: Option<CommentId>,
	runtime_id: Option<RuntimeId>,
}

impl Cx<'_> {
	pub async fn tell_people(&mut self, body: &EventBody) -> Result<(), Fault> {
		let on = |id: &WorkItemId| About { work_item_id: Some(id.clone()), ..Default::default() };
		match body {
			EventBody::AskCreated(ask) => self.tell_of_ask(ask).await,
			EventBody::AskEscalated(ask) => {
				self.ask_is_over(&ask.id).await?;
				self.tell_of_ask(ask).await
			}
			EventBody::AskAnswered(ask) | EventBody::AskCanceled(ask) => self.ask_is_over(&ask.id).await,
			EventBody::WorkItemCreated(notice) => self.tell_assignee(&notice.work_item).await,
			EventBody::WorkItemUpdated(change) if change.fields.iter().any(|field| field == "assignee") => {
				self.tell_assignee(&change.work_item).await
			}
			EventBody::WorkItemMoved(moved) if matches!(moved.cause, Cause::Reassign | Cause::HandOff) => {
				self.tell_assignee(&moved.work_item).await
			}
			EventBody::WorkItemMoved(moved) if moved.work_item.status.is_terminal() => {
				let id = &moved.work_item.id;
				let watches: Vec<WatchDoc> = self.tx.find(Query::default().is("item", id.as_str())).await?;
				for watch in watches {
					self.tell(&watch.member_id, InboxReason::Finished, on(id)).await?;
				}
				Ok(())
			}
			EventBody::WorkItemOverdue(notice) => {
				let item = &notice.work_item;
				self.tell(&item.originator, InboxReason::Overdue, on(&item.id)).await?;
				match &item.assignee {
					Some(Assignee::Member(id)) if *id != item.originator => {
						self.tell(id, InboxReason::Overdue, on(&item.id)).await
					}
					_ => Ok(()),
				}
			}
			EventBody::WorkItemUnrouted(notice) => {
				let item = &notice.work_item;
				self.tell_originator(&item.originator, InboxReason::Unrouted, on(&item.id)).await
			}
			EventBody::WorkItemUnclaimed(notice) => {
				let item = &notice.work_item;
				self.tell_originator(&item.originator, InboxReason::Unclaimed, on(&item.id)).await
			}
			EventBody::CommentCreated(comment) => {
				let about = About { comment_id: Some(comment.id.clone()), ..on(&comment.work_item_id) };
				for id in &comment.mentions {
					self.tell(id, InboxReason::Mentioned, about.clone()).await?;
				}
				Ok(())
			}
			EventBody::LimitReached(limit) => match &limit.root_id {
				Some(root) => {
					let originator = self.item(root).await?.item.originator.clone();
					self.tell_originator(&originator, InboxReason::LimitReached, on(root)).await
				}
				None => self.tell_admins(InboxReason::LimitReached, None).await,
			},
			EventBody::WorkspaceUpdated(change) if change.change.fields.iter().any(|field| field == "stopped") => {
				let reason = if change.stopped { InboxReason::WorkspaceStopped } else { InboxReason::WorkspaceResumed };
				self.tell_admins(reason, None).await
			}
			EventBody::ConnectionUpdated(change)
				if self.actor == Actor::System && change.delivery_state == DeliveryState::Suspended =>
			{
				self.tell_admins(InboxReason::DeliverySuspended, Some(&change.runtime_id)).await
			}
			_ => Ok(()),
		}
	}

	/// Or the escalation contact, if the originator left.
	async fn tell_originator(&mut self, id: &MemberId, reason: InboxReason, about: About) -> Result<(), Fault> {
		let there = self.member(id).await?.is_some_and(|member| member.active);
		let contact = self.workspace().workspace.escalation_contact.clone();
		self.tell(if there { id } else { &contact }, reason, about).await
	}

	async fn tell_of_ask(&mut self, ask: &AskChanged) -> Result<(), Fault> {
		let Party::Member(id) = &ask.to else { return Ok(()) };
		let about =
			About { work_item_id: ask.work_item_id.clone(), ask_id: Some(ask.id.clone()), ..Default::default() };
		self.tell(id, InboxReason::Ask, about).await
	}

	async fn ask_is_over(&mut self, id: &AskId) -> Result<(), Fault> {
		for mut doc in self.tx.find::<InboxDoc>(Query::default().is("ask", id.as_str())).await? {
			doc.entry.state = InboxState::Archived;
			self.tx.put(&doc).await?;
		}
		Ok(())
	}

	async fn tell_assignee(&mut self, item: &WorkState) -> Result<(), Fault> {
		let Some(Assignee::Member(id)) = &item.assignee else { return Ok(()) };
		let about = About { work_item_id: Some(item.id.clone()), ..Default::default() };
		self.tell(id, InboxReason::Assigned, about).await
	}

	pub async fn tell_admins(&mut self, reason: InboxReason, runtime: Option<&RuntimeId>) -> Result<(), Fault> {
		let members: Vec<MemberDoc> =
			self.tx.find(Query::default().is("workspace", self.workspace_id().as_str())).await?;
		for doc in members.into_iter().filter(|doc| doc.member.role >= Role::Admin) {
			let about = About { runtime_id: runtime.cloned(), ..Default::default() };
			self.tell(&doc.member.id, reason, about).await?;
		}
		Ok(())
	}

	/// Nobody hears of what they did themselves, except of an ask, which they still have to answer. That work
	/// waits for someone is nobody's doing, and any request can be the one that finds out.
	async fn tell(&mut self, id: &MemberId, reason: InboxReason, about: About) -> Result<(), Fault> {
		if !matches!(reason, InboxReason::Ask | InboxReason::Unrouted | InboxReason::Unclaimed)
			&& self.actor == Actor::Member(id.clone())
		{
			return Ok(());
		}
		let Some(member) = self.member(id).await?.filter(|member| member.active) else { return Ok(()) };
		let entry = InboxEntry {
			id: self.id(),
			workspace_id: self.workspace_id(),
			reason,
			state: InboxState::Unread,
			work_item_id: about.work_item_id,
			ask_id: about.ask_id,
			comment_id: about.comment_id,
			runtime_id: about.runtime_id,
			created_at: self.time(),
		};
		self.tx.put(&InboxDoc { subject: member.subject, entry }).await
	}

	/// `due_at` has passed. It is said once for each `due_at`.
	pub async fn is_overdue(&mut self, key: &str) -> Result<(), Fault> {
		let Some(mut doc) = self.tx.get::<ItemDoc>(key).await? else { return Ok(()) };
		if doc.due().is_none_or(|due| due.0 > self.now) {
			return Ok(());
		}
		doc.overdue = doc.item.due_at;
		self.tx.put(&doc).await?;
		let notice = WorkItemNotice { work_item: Self::state_of(&doc.item) };
		self.emit_about(&doc, EventBody::WorkItemOverdue(notice)).await?;
		Ok(())
	}

	/// Whether the person is still in the workspace of an entry.
	async fn still_there(&mut self, subject: &str, workspace: &WorkspaceId) -> Result<bool, Fault> {
		let Some(doc) = self.tx.get::<MemberDoc>(&within(workspace, subject)).await? else { return Ok(false) };
		let owner = self.owner_of(workspace).await?;
		Ok(self.here(&owner, doc.member)?.is_some())
	}

	async fn watch(&mut self, active: bool) -> Result<Reply, Fault> {
		let who = self.enter().await?;
		let doc = self.visible_item(&who).await?;
		let Who::Member(member) = who else { return Err(forbidden("Only a person has an inbox.")) };
		let watch = WatchDoc {
			workspace_id: self.workspace_id(),
			work_item_id: doc.item.id.clone(),
			member_id: member.id,
			active,
		};
		self.tx.put(&watch).await?;
		Ok(Reply::empty())
	}
}

pub async fn list_inbox(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let query: InboxQuery = cx.query()?;
	let subject = cx.call().caller.subject.clone();
	let owner = subject_key(&subject);
	let find = match query.state {
		Some(state) => Query::default().is("for_state", format!("{owner}/{}", word(state))),
		None => Query::default().is("for", owner),
	};
	let mut pages = Pages::new(find.newest_first(), query.limit, query.cursor)?;
	let mut there = BTreeMap::new();
	while let Some(InboxDoc { entry, .. }) = pages.next(cx).await? {
		let id = entry.workspace_id.to_string();
		if !there.contains_key(&id) {
			let known = cx.still_there(&subject, &entry.workspace_id).await?;
			there.insert(id.clone(), known);
		}
		if there[&id] {
			pages.add(entry);
		}
	}
	pages.reply(cx)
}

pub async fn update_inbox_entry(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let wanted: UpdateInboxEntry = cx.body()?;
	let subject = cx.call().caller.subject.clone();
	let id: InboxEntryId = cx.path_id("inbox_entry_id")?;
	let doc: Option<InboxDoc> = cx.tx.get(id.as_str()).await?;
	let mut doc = doc.filter(|doc| doc.subject == subject).ok_or_else(not_found)?;
	if !cx.still_there(&subject, &doc.entry.workspace_id).await? {
		return Err(not_found());
	}
	if doc.entry.state != wanted.state {
		doc.entry.state = wanted.state;
		cx.tx.put(&doc).await?;
	}
	Reply::json(200, &doc.entry)
}

pub async fn watch_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.watch(true).await
}

pub async fn unwatch_work_item(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.watch(false).await
}

pub async fn list_audit(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	if !matches!(&who, Who::Member(member) if member.role >= Role::Admin) {
		return Err(forbidden("This needs the role `admin` or higher."));
	}
	let query: PageQuery = cx.query()?;
	let records = Query::default().is("workspace", cx.workspace_id().as_str()).newest_first();
	cx.page(records, query.limit, query.cursor, |doc: AuditDoc| Some(doc.record)).await
}

pub async fn list_operator_audit(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	if !cx.call().caller.operator {
		return Err(forbidden("This needs a platform administrator."));
	}
	let query: PageQuery = cx.query()?;
	let records = Query::default().is("outside", 1).newest_first();
	cx.page(records, query.limit, query.cursor, |doc: AuditDoc| Some(doc.record)).await
}
