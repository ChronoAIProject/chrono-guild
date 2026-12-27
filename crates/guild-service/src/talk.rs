//! Comments and artifacts. Neither starts, wakes or steers an agent.

use guild_contract::{ask::StopReason, common::*, error::ErrorCode, event::*, ids::*, org::*, runtime::*, work::*};

use crate::{
	cx::{Cx, Reply, Who},
	docs::*,
	fault::{Fault, refuse},
	org::forbidden,
	store::{Doc, Query},
	texts::Clean,
	work::at_limit,
};

/// On one work item. More than any work needs, and an end for an agent in a loop.
const MOST_COMMENTS: u64 = 10_000;
const MOST_ARTIFACTS: u64 = 1_000;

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

	/// Whether the agent holds this work item now, and says so in `Acting-Run`.
	async fn holds(&mut self, agent: &Agent, doc: &ItemDoc) -> Result<bool, Fault> {
		Ok(self.acting(agent).await?.is_some_and(|held| held.item.id == doc.item.id))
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
	let doc = cx.visible_item(&who).await?;
	match &who {
		Who::Member(member) if member.role >= Role::Member => {}
		Who::Member(_) => return Err(forbidden("This needs the role `member` or higher.")),
		Who::Agent(agent, _) => {
			if !cx.holds(agent, &doc).await? {
				let asked = Query::default().is("item", doc.item.id.as_str()).is("open_to", agent.id.as_str());
				if cx.tx.find::<AskDoc>(asked.limit(1)).await?.is_empty() {
					let why = "An agent comments on work that it holds or that has an open ask for it.";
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
	let mut mentions: Vec<MemberId> = vec![];
	for (i, id) in wanted.mentions.into_iter().enumerate() {
		if !cx.member(&id).await?.is_some_and(|member| member.active) {
			return Err(Fault::field(format!("/mentions/{i}"), "is not an active member here"));
		}
		if !mentions.contains(&id) {
			mentions.push(id);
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
		created_at: cx.time(),
	};
	cx.tx.put(&CommentDoc { workspace_id: cx.workspace_id(), comment: comment.clone() }).await?;
	let added = CommentAdded {
		id: comment.id.clone(),
		work_item_id: doc.item.id.clone(),
		author: comment.author.clone(),
		mentions: comment.mentions.clone(),
	};
	cx.emit_about(&doc, EventBody::CommentCreated(added)).await?;
	Reply::json(201, &comment)
}

pub async fn list_comments(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let who = cx.enter().await?;
	let query: CommentQuery = cx.query()?;
	let doc = cx.visible_item(&who).await?;
	let comments = Query::default().is("item", doc.item.id.as_str()).in_order(query.order);
	cx.page(comments, query.limit, query.cursor, |doc: CommentDoc| Some(doc.comment)).await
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
