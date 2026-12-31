//! Comments and artifacts. Neither starts, wakes or steers an agent.

use std::collections::BTreeSet;

use guild_contract::{
	ask::StopReason,
	common::*,
	error::{Conflict, ErrorCode},
	event::*,
	ids::*,
	org::*,
	runtime::*,
	work::*,
};

use crate::{
	cx::{Cx, Pages, Reply, Who, Words},
	docs::*,
	fault::{Fault, not_found, refuse},
	org::forbidden,
	store::{Doc, Query},
	texts::Clean,
	work::at_limit,
};

/// On one work item. More than any work needs, and an end for an agent in a loop.
const MOST_COMMENTS: u64 = 10_000;
/// One call that looks for words ends after so many, or after so many bytes of text.
const COMMENTS_LOOKED_THROUGH: usize = 2_000;
const TEXT_LOOKED_THROUGH: usize = 4 << 20;
const COMMENTS_AT_ONCE: usize = 100;
const MOST_ARTIFACTS: u64 = 1_000;
const MOST_PARTICIPANTS: usize = 20;
/// In one comment, people and agents together.
const MOST_MENTIONS: usize = 20;
/// How much an agent may write in an hour on a work item that it does not hold, and how much all such agents may write
/// there. Two that listen to each other would go on for ever.
const COMMENTS_OF_ONE: u32 = 60;
const COMMENTS_OF_ALL: u32 = 200;
const HOUR_MS: i64 = 3_600_000;

impl Hour {
	fn is_over(self, now: i64) -> bool {
		now - self.since_ms >= HOUR_MS
	}

	/// With one comment more.
	fn and_one(self, now: i64) -> Self {
		let Self { since_ms, comments } = if self.is_over(now) { Self { since_ms: now, comments: 0 } } else { self };
		Self { since_ms, comments: comments + 1 }
	}
}

impl Said {
	/// Counts one more comment, or says which hour is full and how many it takes. None as the agent stands for all.
	fn add(&mut self, agent: &AgentId, now: i64) -> Result<(), (Option<AgentId>, Hour, u32)> {
		self.each.retain(|_, hour| !hour.is_over(now));
		let one = self.each.get(agent.as_str()).copied().unwrap_or_default().and_one(now);
		let all = self.together.and_one(now);
		if all.comments > COMMENTS_OF_ALL {
			return Err((None, all, COMMENTS_OF_ALL));
		}
		if one.comments > COMMENTS_OF_ONE {
			return Err((Some(agent.clone()), one, COMMENTS_OF_ONE));
		}
		self.together = all;
		self.each.insert(agent.to_string(), one);
		Ok(())
	}
}

impl Cx<'_> {
	/// Two that come at once can both take the last place, and one more does no harm.
	async fn room_for<D: Doc>(&mut self, doc: &ItemDoc, new: usize) -> Result<(), Fault> {
		let (most, what, limit) = match D::NAME {
			CommentDoc::NAME => (MOST_COMMENTS, "comments", StopReason::CommentsPerWorkItem),
			_ => (MOST_ARTIFACTS, "artifacts", StopReason::ArtifactsPerWorkItem),
		};
		let there = Query::default().is("item", doc.item.id.as_str());
		if new == 0 || self.tx.count::<D>(there).await? + new as u64 <= most {
			return Ok(());
		}
		let why = format!("A work item can have at most {most} {what}.");
		Err(Fault::Refused(at_limit(&why, limit)))
	}

	/// How many there are, for whoever can read them. An agent can read what its work waits for without its comments.
	pub async fn comments_on(&mut self, who: &Who, doc: &ItemDoc) -> Result<Option<u64>, Fault> {
		if !self.may_see(who, doc).await? {
			return Ok(None);
		}
		let there = Query::default().is("item", doc.item.id.as_str());
		self.tx.count::<CommentDoc>(there).await.map(Some)
	}

	async fn comment(&mut self, item: &WorkItemId, id: &CommentId) -> Result<CommentDoc, Fault> {
		let found: Option<CommentDoc> = self.tx.get(&within(&self.workspace_id(), id)).await?;
		found.filter(|doc| doc.comment.work_item_id == *item).ok_or_else(not_found)
	}

	/// Whether the agent holds this work item now, and says so in `Acting-Run`.
	async fn holds(&mut self, agent: &Agent, doc: &ItemDoc) -> Result<bool, Fault> {
		Ok(self.acting(agent).await?.is_some_and(|held| held.item.id == doc.item.id))
	}

	/// The active departments that these agents belong to.
	pub async fn departments_with(&mut self, agents: &BTreeSet<String>) -> Result<BTreeSet<DepartmentId>, Fault> {
		let of = Query::default().one_of("member", agents.iter().map(String::as_str));
		let found: Vec<DepartmentDoc> = self.tx.find(of).await?;
		let active = found.into_iter().map(|doc| doc.department).filter(|one| one.state == Lifecycle::Active);
		Ok(active.map(|department| department.id).collect())
	}

	/// The agents of the departments that take part in the conversation on this. Those that it names itself are in
	/// [`ItemDoc::parties`].
	pub async fn agents_that_speak(&mut self, doc: &ItemDoc) -> Result<Vec<String>, Fault> {
		self.agents_in(doc.speaking_departments()).await
	}

	/// The agents of those departments that are active.
	pub async fn agents_in(
		&mut self,
		departments: impl IntoIterator<Item = &DepartmentId>,
	) -> Result<Vec<String>, Fault> {
		let mut agents = vec![];
		for id in departments {
			let department = self.department(id).await?.department;
			if department.state != Lifecycle::Active {
				continue;
			}
			agents.extend(department.members.into_iter().filter_map(|party| match party {
				Party::Agent(id) => Some(id.to_string()),
				Party::Member(_) => None,
			}));
		}
		Ok(agents)
	}

	/// Whether the agent takes part in the conversation on this. If so, it counts what it is about to write.
	async fn speaks(&mut self, id: &AgentId, doc: &mut ItemDoc) -> Result<bool, Fault> {
		let named = doc.item.participants.contains(&Participant::Agent(id.clone()));
		if !named && !self.agents_that_speak(doc).await?.iter().any(|agent| agent == id.as_str()) {
			return Ok(false);
		}
		if doc.item.status.is_terminal() {
			return Err(refuse(ErrorCode::InvalidState, "The work item is closed.").is(doc.item.status));
		}
		let agent = self.agent(id).await?.agent;
		if !agent.enabled || agent.state != AgentState::Active {
			let why = "This agent is paused or switched off, so it takes part in no conversation.";
			return Err(refuse(ErrorCode::InvalidState, why).is(AgentState::Paused));
		}
		if !self.may_start(&agent, &Actor::System, &doc.item.originator).await? {
			return Err(forbidden("The agent's `access` does not let it take part in work of this person."));
		}
		let now = self.now_ms();
		if let Err((agent_id, hour, limit)) = doc.said.add(id, now) {
			let whose = if agent_id.is_some() { "This agent" } else { "The agents that take part here" };
			let detail = format!("{whose} wrote {limit} comments on this work item within an hour.");
			let resets_at = Some(self.after_ms(hour.since_ms + HOUR_MS - now));
			let used_up_limit = Some(UsedUpLimit {
				reason: StopReason::CommentsPerHour,
				department_id: None,
				work_item_id: Some(doc.item.id.clone()),
				agent_id,
				limit: limit.into(),
				used: Some(limit.into()),
				resets_at,
			});
			let refusal = Fault::Refused(at_limit(&detail, StopReason::CommentsPerHour));
			return Err(refusal.conflict(Conflict { resets_at, used_up_limit, ..Default::default() }));
		}
		self.tx.put(doc).await?;
		Ok(true)
	}

	/// Whether the caller may let this one take part.
	async fn check_participant(
		&mut self,
		who: &Who,
		originator: &MemberId,
		wanted: &Participant,
		field: &str,
	) -> Result<(), Fault> {
		let id = match wanted {
			Participant::Department(id) => return self.open_department(id, field).await,
			Participant::Agent(id) => id,
			Participant::Unknown => return Err(Fault::field(field, "is neither an agent nor a department")),
		};
		if who.party() == Some(Party::Agent(id.clone())) {
			return Err(forbidden("An agent cannot name itself."));
		}
		// One that only gives work can talk too.
		let agent = self.active_agent(id, field).await?;
		self.has_able_owner(&agent, field).await?;
		self.check_access(&agent, who, originator).await
	}

	/// The same for new work.
	pub async fn check_participants(
		&mut self,
		who: &Who,
		originator: &MemberId,
		wanted: &CreateWorkItem,
	) -> Result<(), Fault> {
		let named = &wanted.participants;
		if named.is_empty() {
			return Ok(());
		}
		let leads = match (who.party(), &wanted.department_id) {
			(Some(Party::Agent(id)), Some(department)) => self.department(department).await?.leader() == Some(&id),
			_ => false,
		};
		if !matches!(who, Who::Member(_)) && !leads {
			let why = "Only a person or the leader of the department can say who takes part in the conversation.";
			return Err(forbidden(why));
		}
		for (i, one) in named.iter().enumerate() {
			let field = format!("/participants/{i}");
			if named[..i].contains(one) {
				return Err(Fault::field(field, "is there twice"));
			}
			self.check_participant(who, originator, one, &format!("{field}/id")).await?;
		}
		Ok(())
	}

	/// The work item in the path, for someone who says who takes part in the conversation there. Also the one that the
	/// path names.
	async fn hosted(&mut self) -> Result<(Who, ItemDoc, Participant), Fault> {
		let (who, doc) = self.planned(true).await?;
		if !matches!(who, Who::Member(_)) && !self.leads(&who, &doc.item).await? {
			return Err(forbidden("Only the originator, the leader or an admin may do this."));
		}
		let id = self.segment("participant_id").to_owned();
		let agent = AgentId::try_from(id.clone()).map(Participant::Agent);
		let named = agent.or_else(|_| DepartmentId::try_from(id).map(Participant::Department));
		let named = named.map_err(|_| Fault::field("participant_id", "is not the id of an agent or a department"))?;
		Ok((who, doc, named))
	}

	fn holder_only(&self, what: &str) -> Fault {
		if self.header("acting-run").is_none() {
			return refuse(ErrorCode::PreconditionRequired, "`Acting-Run` is required.");
		}
		forbidden(what)
	}

	/// Adds all of them or none.
	pub async fn add_artifacts(
		&mut self,
		doc: &ItemDoc,
		run_id: Option<RunId>,
		added_by: Actor,
		new: Vec<NewArtifact>,
	) -> Result<Vec<Artifact>, Fault> {
		self.room_for::<ArtifactDoc>(doc, new.len()).await?;
		let mut added = Vec::with_capacity(new.len());
		for new in new {
			added.push(self.add_artifact(doc, run_id.clone(), added_by.clone(), new).await?);
		}
		Ok(added)
	}

	async fn add_artifact(
		&mut self,
		doc: &ItemDoc,
		run_id: Option<RunId>,
		added_by: Actor,
		new: NewArtifact,
	) -> Result<Artifact, Fault> {
		let artifact = Artifact {
			id: self.id(),
			work_item_id: doc.item.id.clone(),
			run_id: run_id.clone(),
			added_by,
			name: new.name,
			uri: new.uri,
			media_type: new.media_type,
			size_bytes: new.size_bytes,
			sha256: new.sha256,
			extensions: new.extensions,
			created_at: self.time(),
		};
		self.tx.put(&ArtifactDoc { workspace_id: self.workspace_id(), artifact: artifact.clone() }).await?;
		let added = ArtifactAdded { id: artifact.id.clone(), work_item_id: doc.item.id.clone(), run_id };
		self.emit_about(doc, EventBody::ArtifactCreated(added)).await?;
		Ok(artifact)
	}
}

pub async fn create_comment(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: CreateComment = cx.body()?;
	let mut doc = cx.visible_item(&who).await?;
	match &who {
		Who::Member(member) if member.role >= Role::Member => {}
		Who::Member(_) => return Err(forbidden("This needs the role `member` or higher.")),
		Who::Agent(agent, _) => {
			if !cx.holds(agent, &doc).await? {
				let asked = Query::default().is("item", doc.item.id.as_str()).is("open_to", agent.id.as_str());
				if cx.tx.find::<AskDoc>(asked.limit(1)).await?.is_empty() && !cx.speaks(&agent.id, &mut doc).await? {
					let why = "An agent comments on work that it holds, that has an open ask for it, or that names it in \
						`participants`.";
					return Err(cx.holder_only(why));
				}
			}
		}
		Who::Runtime(_) => return Err(forbidden("A runtime comments for one of its agents.")),
	}
	if let Some(id) = &wanted.reply_to {
		let first: Option<CommentDoc> = cx.tx.get(&within(&cx.workspace_id(), id)).await?;
		if first.is_none_or(|d| d.comment.work_item_id != doc.item.id) {
			return Err(Fault::field("/reply_to", "is not a comment on this work item"));
		}
	}
	if wanted.mentions.len() + wanted.mentioned_agents.len() > MOST_MENTIONS {
		let why = format!("has too many entries. Together with `mentions` it can have {MOST_MENTIONS}");
		return Err(Fault::field("/mentioned_agents", why));
	}
	let mut mentions: Vec<MemberId> = vec![];
	for (i, id) in wanted.mentions.into_iter().enumerate() {
		if !cx.member(&id).await?.is_some_and(|member| member.active) {
			return Err(Fault::field(format!("/mentions/{i}"), "is not an active member here"));
		}
		if !mentions.contains(&id) {
			mentions.push(id);
		}
	}
	let mut mentioned_agents: Vec<AgentId> = vec![];
	for (i, id) in wanted.mentioned_agents.into_iter().enumerate() {
		if !cx.agent_may_see(&id, &doc).await? {
			// One text for all of them, so that it says nothing about an agent.
			let why = "is not an agent that can read this work item";
			return Err(Fault::field(format!("/mentioned_agents/{i}"), why));
		}
		if !mentioned_agents.contains(&id) {
			mentioned_agents.push(id);
		}
	}
	cx.room_for::<CommentDoc>(&doc, 1).await?;
	let comment = Comment {
		id: cx.id(),
		work_item_id: doc.item.id.clone(),
		author: who.actor(),
		text: wanted.text,
		reply_to: wanted.reply_to,
		mentions,
		mentioned_agents,
		created_at: cx.time(),
	};
	cx.tx.put(&CommentDoc { workspace_id: cx.workspace_id(), comment: comment.clone() }).await?;
	let added = CommentAdded {
		id: comment.id.clone(),
		work_item_id: doc.item.id.clone(),
		author: comment.author.clone(),
		mentions: comment.mentions.clone(),
		mentioned_agents: comment.mentioned_agents.clone(),
	};
	cx.emit_about(&doc, EventBody::CommentCreated(added)).await?;
	Reply::json(201, &comment)
}

pub async fn put_participant(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, mut doc, named) = cx.hosted().await?;
	if !doc.item.participants.contains(&named) {
		let originator = doc.item.originator.clone();
		cx.check_participant(&who, &originator, &named, "participant_id").await?;
		if doc.item.participants.len() >= MOST_PARTICIPANTS {
			let why = format!("A work item can have at most {MOST_PARTICIPANTS} participants. Remove one first.");
			return Err(Fault::Refused(at_limit(&why, StopReason::ParticipantsPerWorkItem)));
		}
		doc.item.participants.push(named);
		cx.edited(&mut doc, &["participants"]).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn remove_participant(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (who, mut doc, named) = cx.hosted().await?;
	if doc.item.participants.contains(&named) {
		doc.item.participants.retain(|one| *one != named);
		cx.edited(&mut doc, &["participants"]).await?;
	}
	cx.item_reply(200, &who, &doc.item.id).await
}

pub async fn list_comments(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: CommentQuery = cx.query()?;
	let item = cx.visible_item(&who).await?.item.id.clone();
	let comments = Query::default().is("item", item.as_str()).in_order(query.order);
	let mut pages = Pages::new(comments, query.limit, query.cursor)?;
	if let Some(id) = &query.from_comment_id {
		pages.begin_with(cx.comment(&item, id).await?);
	}
	let words = Words::of(query.q.as_deref());
	if query.q.is_some() {
		pages.look_through(COMMENTS_LOOKED_THROUGH, TEXT_LOOKED_THROUGH, COMMENTS_AT_ONCE);
	}
	while let Some(CommentDoc { comment, .. }) = pages.next(cx).await? {
		if words.are_in(&comment.text) {
			pages.add(comment);
		}
	}
	pages.reply(cx)
}

pub async fn get_comment(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let item = cx.visible_item(&who).await?.item.id.clone();
	let id: CommentId = cx.path_id("comment_id")?;
	Reply::json(200, &cx.comment(&item, &id).await?.comment)
}

pub async fn create_artifact(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let wanted: NewArtifact = cx.body()?;
	let doc = cx.visible_item(&who).await?;
	let run_id = match &who {
		Who::Member(member) if member.role >= Role::Member => None,
		Who::Member(_) => return Err(forbidden("This needs the role `member` or higher.")),
		Who::Agent(agent, _) if cx.holds(agent, &doc).await? => doc.item.run_id.clone(),
		Who::Agent(..) => return Err(cx.holder_only("An agent adds artifacts only to work that it holds.")),
		Who::Runtime(_) => return Err(forbidden("A runtime adds artifacts for one of its agents.")),
	};
	if doc.item.status.is_terminal() {
		return Err(refuse(ErrorCode::InvalidState, "The work item is closed.").is(doc.item.status));
	}
	Clean::default().name("/name", &wanted.name)?;
	Clean::default().address("/uri", &wanted.uri)?;
	let added = cx.add_artifacts(&doc, run_id, who.actor(), vec![wanted]).await?;
	Reply::json(201, &added[0])
}

pub async fn list_artifacts(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: PageQuery = cx.query()?;
	let doc = cx.readable_item(&who).await?;
	let artifacts = Query::default().is("item", doc.item.id.as_str());
	cx.page(artifacts, query.limit, query.cursor, |doc: ArtifactDoc| Some(doc.artifact)).await
}
