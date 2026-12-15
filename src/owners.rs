//! Owners and hand over.
//!
//! Every object has an owner: the user who made it. An owner is handed over
//! in two steps. Someone with the right `hand-over` proposes a user who has
//! the right `accept-ownership`; the object then appears in that user's
//! inbox. The proposed user takes it over, if they still have the right when
//! they do. Administrators set the owner directly.

use serde::Serialize;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    access::{Actor, need},
    can, can_obj,
    error::{AppError, AppResult},
    rights_obj, role_hit,
};

pub const HAND_OVER: &str = "hand-over";
pub const ACCEPT: &str = "accept-ownership";

/// The actor's rights on an object, or None when there is no such object.
/// Unlike `tree::object_rights` it does not need read: a proposed owner may
/// take over what they cannot open.
async fn rights_of(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Option<Vec<String>>> {
    Ok(sqlx::query_scalar(concat!(
        "select ",
        rights_obj!("x.acl_id", "$2", "x"),
        " from objects x where x.id = $1"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_optional(db)
    .await?)
}

/// The rights of an object for the actor, 404 unless they include read.
async fn visible(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Vec<String>> {
    match rights_of(db, who, id).await? {
        Some(r) if r.iter().any(|x| x == "read") => Ok(r),
        _ => Err(AppError::NotFound("no such object".into())),
    }
}

#[derive(Debug, Serialize, FromRow)]
pub struct UserRef {
    pub id: Uuid,
    pub name: String,
}

/// The users who could accept the object, other than its owner: what a hand
/// over offers. Needs hand-over.
pub async fn candidates(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Vec<UserRef>> {
    need(&visible(db, who, id).await?, HAND_OVER, "hand this over")?;
    let owner: Option<Uuid> = sqlx::query_scalar("select owner_id from objects where id = $1")
        .bind(id)
        .fetch_one(db)
        .await?;
    let users: Vec<UserRef> =
        sqlx::query_as("select id, username as name from users order by lower(username)")
            .fetch_all(db)
            .await?;
    let mut out = Vec::new();
    for u in users {
        if Some(u.id) == owner {
            continue;
        }
        let a = Actor::user(db, u.id).await?;
        if rights_of(db, &a, id)
            .await?
            .is_some_and(|r| r.iter().any(|x| x == ACCEPT))
        {
            out.push(u);
        }
    }
    Ok(out)
}

/// Proposes a new owner. Needs hand-over; the user must be able to accept.
pub async fn hand_over(db: &PgPool, who: &Actor, id: Uuid, to: Uuid) -> AppResult<()> {
    need(&visible(db, who, id).await?, HAND_OVER, "hand this over")?;
    if !candidates(db, who, id).await?.iter().any(|u| u.id == to) {
        return Err(AppError::BadRequest(
            "that user may not accept ownership of this, or owns it already".into(),
        ));
    }
    sqlx::query(
        "update objects set proposed_owner = $2, proposed_by = $3, proposed_at = now() where id = $1",
    )
    .bind(id)
    .bind(to)
    .bind(who.user_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Ends a hand over without a new owner. Whoever may hand the object over
/// cancels; the proposed owner declines.
pub async fn cancel(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let r = rights_of(db, who, id)
        .await?
        .ok_or_else(|| AppError::NotFound("no such object".into()))?;
    let proposed: Option<Uuid> =
        sqlx::query_scalar("select proposed_owner from objects where id = $1")
            .bind(id)
            .fetch_one(db)
            .await?;
    let mine = proposed.is_some() && proposed == who.user_id;
    if !mine && !(r.iter().any(|x| x == "read") && r.iter().any(|x| x == HAND_OVER)) {
        return Err(AppError::Forbidden(
            "you may not cancel this hand over".into(),
        ));
    }
    clear(db, id).await
}

async fn clear(db: &PgPool, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "update objects set proposed_owner = null, proposed_by = null, proposed_at = null where id = $1",
    )
    .bind(id)
    .execute(db)
    .await?;
    Ok(())
}

/// The proposed owner becomes the owner, if they may still accept ownership.
pub async fn take_over(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let r = rights_of(db, who, id).await?;
    let proposed: Option<Uuid> =
        sqlx::query_scalar("select proposed_owner from objects where id = $1")
            .bind(id)
            .fetch_optional(db)
            .await?
            .flatten();
    if r.is_none() || proposed.is_none() || proposed != who.user_id {
        return Err(AppError::NotFound(
            "nothing is being handed over to you here".into(),
        ));
    }
    if !r.unwrap_or_default().iter().any(|x| x == ACCEPT) {
        return Err(AppError::Forbidden(
            "you no longer have the right to accept ownership of this".into(),
        ));
    }
    sqlx::query(
        "update objects set owner_id = $2, proposed_owner = null, proposed_by = null, \
         proposed_at = null, updated_at = now() where id = $1",
    )
    .bind(id)
    .bind(who.user_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Sets the owner directly. Administrators only; ends any hand over.
pub async fn set_owner(db: &PgPool, who: &Actor, id: Uuid, owner: Uuid) -> AppResult<()> {
    if !who.is_admin() {
        return Err(AppError::Forbidden(
            "only administrators set the owner directly".into(),
        ));
    }
    visible(db, who, id).await?;
    let user: bool = sqlx::query_scalar("select exists (select 1 from users where id = $1)")
        .bind(owner)
        .fetch_one(db)
        .await?;
    if !user {
        return Err(AppError::BadRequest("the owner must be a user".into()));
    }
    let old: Option<Uuid> = sqlx::query_scalar("select owner_id from objects where id = $1")
        .bind(id)
        .fetch_one(db)
        .await?;
    let mut tx = db.begin().await?;
    sqlx::query(
        "update objects set owner_id = $2, proposed_owner = null, proposed_by = null, \
         proposed_at = null, updated_at = now() where id = $1",
    )
    .bind(id)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    // The new owner learns of it in their inbox, unless they set it themselves.
    if old != Some(owner) && who.user_id.is_some() && who.user_id != Some(owner) {
        sqlx::query(
            "insert into inbox_notices (user_id, object_id, kind, by_user) values ($1, $2, 'owner-set', $3)",
        )
        .bind(owner)
        .bind(id)
        .bind(who.user_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Removes a notice from the actor's inbox.
pub async fn dismiss(db: &PgPool, who: &Actor, notice: Uuid) -> AppResult<()> {
    let n = sqlx::query("delete from inbox_notices where id = $1 and user_id = $2")
        .bind(notice)
        .bind(who.user_id)
        .execute(db)
        .await?;
    if n.rows_affected() == 0 {
        return Err(AppError::NotFound("no such notice".into()));
    }
    Ok(())
}

/// Something in a user's inbox: an object waiting for them to act.
#[derive(Debug, Serialize, FromRow)]
pub struct InboxItem {
    /// For notices: the id to dismiss it with.
    pub notice_id: Option<Uuid>,
    pub object_id: Uuid,
    pub name: String,
    pub object_type: String,
    /// What is waiting: "take-over", or the notice "owner-set".
    pub task: String,
    pub owner_name: Option<String>,
    /// Who proposed the hand over, or set the owner.
    pub proposed_by_name: Option<String>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub proposed_at: Option<OffsetDateTime>,
    /// Whether the user may still accept ownership.
    pub can_take: bool,
    /// A place where the user can see the object, to go to it.
    pub node_id: Option<Uuid>,
    pub leaf_id: Option<Uuid>,
}

/// The objects waiting for the actor: hand overs proposed to them.
pub async fn inbox(db: &PgPool, who: &Actor) -> AppResult<Vec<InboxItem>> {
    let Some(me) = who.user_id else {
        return Ok(Vec::new());
    };
    Ok(sqlx::query_as(concat!(
        "select null::uuid as notice_id, o.id as object_id, o.name, o.type as object_type, 'take-over' as task, \
         (select username from users where id = o.owner_id) as owner_name, \
         (select username from users where id = o.proposed_by) as proposed_by_name, \
         o.proposed_at, ",
        can_obj!("o.acl_id", "accept-ownership", "$2", "o"),
        " as can_take, pl.node_id, pl.leaf_id \
         from objects o left join lateral (select l.node_id, l.id as leaf_id from leaves l \
           join nodes n on n.id = l.node_id where l.object_id = o.id and ",
        can!("l.acl_id", "read", "$2"),
        " and ",
        can!("n.acl_id", "read", "$2"),
        " limit 1) pl on true \
         where o.proposed_owner = $1 \
         union all \
         select i.id, o.id, o.name, o.type, i.kind, \
         (select username from users where id = o.owner_id), \
         (select username from users where id = i.by_user), i.created_at, false, pl.node_id, pl.leaf_id \
         from inbox_notices i join objects o on o.id = i.object_id \
         left join lateral (select l.node_id, l.id as leaf_id from leaves l \
           join nodes n on n.id = l.node_id where l.object_id = o.id and ",
        can!("l.acl_id", "read", "$2"),
        " and ",
        can!("n.acl_id", "read", "$2"),
        " limit 1) pl on true \
         where i.user_id = $1 \
         order by proposed_at desc nulls last"
    ))
    .bind(me)
    .bind(who.p())
    .fetch_all(db)
    .await?)
}
