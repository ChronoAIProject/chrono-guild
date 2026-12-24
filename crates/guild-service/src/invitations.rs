//! Links that let a person join a workspace. A link that is used, revoked or useless is deleted.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use guild_contract::{ask::StopReason, common::*, error::ErrorCode, ids::*, org::*};

use crate::{
	cx::{Cx, Reply},
	docs::*,
	fault::{Fault, refuse, unavailable},
	org::{forbidden, seat},
	store::{Doc, Query},
	teams::frozen,
	vault::{random, sha256},
};

const LIVES_SECONDS: i64 = 7 * 86_400;
/// So few that archiving can end all of them in its own transaction.
const MOST_OPEN: usize = 50;

/// One answer for every link that does not work, so that nobody learns why, or whether it ever did.
fn gone() -> Fault {
	refuse(ErrorCode::NotFound, "This invitation link does not work any more. Ask for a new one.")
}

fn hash(token: &str) -> String {
	sha256(&[b"invitation", token.as_bytes()])
}

fn new_token() -> String {
	URL_SAFE_NO_PAD.encode(random::<32>())
}

/// Whether a member with this role may offer the other one by link.
fn may_offer(maker: &Member, role: Role) -> bool {
	maker.active && maker.role >= Role::Admin && role < maker.role
}

async fn open_links(cx: &mut Cx<'_>, field: &'static str, id: &str) -> Result<Vec<InvitationDoc>, Fault> {
	let now = cx.time();
	let mut links: Vec<InvitationDoc> = cx.tx.find(Query::default().is(field, id)).await?;
	// The database deletes them a little later.
	links.retain(|doc| doc.workspace_id == cx.workspace_id() && doc.invitation.expires_at.0 > now.0);
	Ok(links)
}

/// Ends every link of the workspace.
pub async fn end_all(cx: &mut Cx<'_>) -> Result<(), Fault> {
	for link in open_links(cx, "workspace", cx.workspace_id().as_str()).await? {
		cx.tx.delete::<InvitationDoc>(&link.key());
	}
	Ok(())
}

/// Ends the links that this member could not make any more.
pub async fn end_beyond(cx: &mut Cx<'_>, maker: &Member) -> Result<(), Fault> {
	for link in open_links(cx, "by", maker.id.as_str()).await? {
		if !may_offer(maker, link.invitation.role) {
			cx.tx.delete::<InvitationDoc>(&link.key());
		}
	}
	Ok(())
}

pub async fn list_invitations(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter_as(Role::Admin).await?;
	let query: PageQuery = cx.query()?;
	let now = cx.time();
	let links = Query::default().is("workspace", cx.workspace_id().as_str());
	let open = |doc: InvitationDoc| Some(doc.invitation).filter(|link| link.expires_at.0 > now.0);
	cx.page(links, query.limit, query.cursor, open).await
}

pub async fn create_invitation(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let maker = cx.enter_as(Role::Admin).await?;
	let CreateInvitation { role } = cx.body()?;
	if role == Role::Owner {
		return Err(Fault::field("/role", "cannot be `owner` in an invitation link"));
	}
	if !may_offer(&maker, role) {
		return Err(forbidden("Only an owner may invite someone as `admin`."));
	}
	frozen(cx.workspace().workspace.state, None, "workspace")?;
	if open_links(cx, "workspace", cx.workspace_id().as_str()).await?.len() >= MOST_OPEN {
		let why = format!("The workspace has {MOST_OPEN} open invitation links. Revoke one first.");
		return Err(refuse(ErrorCode::InvalidState, why));
	}
	let invitation = Invitation {
		id: cx.id(),
		role,
		created_by: maker.id,
		created_at: cx.time(),
		expires_at: cx.after(LIVES_SECONDS),
	};
	cx.target = Some(invitation.id.to_string());
	let token = new_token();
	let doc =
		InvitationDoc { workspace_id: cx.workspace_id(), invitation: invitation.clone(), token_hash: hash(&token) };
	cx.tx.put(&doc).await?;
	Reply::json(201, &NewInvitation { invitation, token })
}

/// What Guild remembers of the answer to `createInvitation`, because it keeps no token.
pub fn without_token(body: &str) -> Result<String, Fault> {
	let made: NewInvitation = serde_json::from_str(body).map_err(Fault::internal)?;
	serde_json::to_string(&made.invitation).map_err(Fault::internal)
}

/// The answer to a repeated `createInvitation`. Nobody received the first token, or they do not need it.
pub async fn with_new_token(cx: &mut Cx<'_>, remembered: &str) -> Result<Reply, Fault> {
	cx.enter_as(Role::Admin).await?;
	let made: Invitation = serde_json::from_str(remembered).map_err(Fault::internal)?;
	let mut doc = find(cx, &made.id).await?;
	let token = new_token();
	doc.token_hash = hash(&token);
	cx.tx.put(&doc).await?;
	Reply::json(201, &NewInvitation { invitation: doc.invitation, token })
}

async fn find(cx: &mut Cx<'_>, id: &InvitationId) -> Result<InvitationDoc, Fault> {
	let doc: Option<InvitationDoc> = cx.tx.get(&within(&cx.workspace_id(), id)).await?;
	doc.filter(|doc| doc.invitation.expires_at.0 > cx.time().0).ok_or_else(gone)
}

pub async fn revoke_invitation(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	cx.enter_as(Role::Admin).await?;
	let id: InvitationId = cx.path_id("invitation_id")?;
	let key = within(&cx.workspace_id(), &id);
	if cx.tx.get::<InvitationDoc>(&key).await?.is_some() {
		cx.tx.delete::<InvitationDoc>(&key);
	}
	Ok(Reply::empty())
}

/// The link that the request names, if it works. Also loads its workspace and the caller's place there.
async fn opened(cx: &mut Cx<'_>) -> Result<(InvitationDoc, Option<MemberDoc>), Fault> {
	let InvitationToken { token } = cx.body()?;
	let id = InvitationId::try_from(cx.segment("invitation_id").to_owned()).map_err(|_| gone())?;
	match cx.load_workspace(cx.segment("workspace_id")).await {
		Err(Fault::Refused(_)) => return Err(gone()),
		loaded => loaded?,
	}
	let link = find(cx, &id).await?;
	if link.token_hash != hash(&token) {
		return Err(gone());
	}
	let maker = cx.member(&link.invitation.created_by).await?.ok_or_else(gone)?;
	let (owner, subject) = (cx.workspace().workspace.owner.clone(), &cx.call().caller.subject);
	cx.need([(&owner, maker.subject.as_str()), (&owner, subject.as_str())])?;
	let works = cx.here(&owner, maker)?.is_some_and(|maker| may_offer(&maker, link.invitation.role));
	if !works || cx.workspace().workspace.state != Lifecycle::Active {
		return Err(gone());
	}
	let key = within(&cx.workspace_id(), subject);
	Ok((link, cx.tx.get(&key).await?))
}

pub async fn preview_invitation(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (link, existing) = opened(cx).await?;
	let here = match existing {
		Some(doc) => cx.here(&cx.workspace().workspace.owner, doc.member)?,
		None => None,
	};
	let preview = InvitationPreview {
		workspace_name: cx.workspace().workspace.name.clone(),
		role: link.invitation.role,
		expires_at: link.invitation.expires_at,
		current_role: here.map(|member| member.role),
	};
	Reply::json(200, &preview)
}

pub async fn accept_invitation(cx: &mut Cx<'_>) -> Result<Reply, Fault> {
	let (link, existing) = opened(cx).await?;
	let role = link.invitation.role;
	let (owner, caller) = (&cx.workspace().workspace.owner, &cx.call().caller);
	if matches!(owner, Owner::Organization(_)) && cx.standing(owner, &caller.subject)?.is_none() {
		// Nobody gets in unchecked.
		return Err(unavailable("Guild cannot check yet who belongs to this organization."));
	}
	if existing.as_ref().is_some_and(|doc| doc.member.active) {
		return Err(refuse(ErrorCode::AlreadyExists, "You are in this workspace already."));
	}
	if cx.role_ceiling(&caller.subject)?.is_none_or(|most| most < role) {
		return Err(forbidden("Your role in the organization does not allow this role here. Ask for another link."));
	}
	cx.room_here::<MemberDoc>(StopReason::MembersPerWorkspace).await?;
	cx.tx.delete::<InvitationDoc>(&link.key());
	let known = existing.as_ref().map(|doc| doc.member.display_name.clone());
	let display_name = caller.name.clone().or(known).unwrap_or_else(|| caller.subject.clone());
	let member = seat(cx, existing, caller.subject.clone(), PutMember { display_name, role }).await?;
	Reply::json(200, &member)
}
