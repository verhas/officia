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
        if may_accept(db, u.id, id).await? {
            out.push(u);
        }
    }
    Ok(out)
}

/// Whether a user has the right to accept ownership of an object.
pub async fn may_accept(db: &PgPool, user: Uuid, id: Uuid) -> AppResult<bool> {
    let a = Actor::user(db, user).await?;
    Ok(rights_of(db, &a, id)
        .await?
        .is_some_and(|r| r.iter().any(|x| x == ACCEPT)))
}

type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

/// Offers an object to a user and tells them in their inbox. The caller has
/// checked the rights of both.
pub async fn propose(tx: &mut Tx<'_>, who: &Actor, id: Uuid, to: Uuid) -> AppResult<()> {
    sqlx::query(
        "update objects set proposed_owner = $2, proposed_by = $3, proposed_at = now() where id = $1",
    )
    .bind(id)
    .bind(to)
    .bind(who.user_id)
    .execute(&mut **tx)
    .await?;
    // The entry stays in their inbox until they remove it.
    sqlx::query(
        "delete from inbox_notices where user_id = $1 and object_id = $2 and kind = 'handover'",
    )
    .bind(to)
    .bind(id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "insert into inbox_notices (user_id, object_id, kind, by_user) values ($1, $2, 'handover', $3)",
    )
    .bind(to)
    .bind(id)
    .bind(who.user_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Ends an offer, if there is one.
pub async fn withdraw(tx: &mut Tx<'_>, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "update objects set proposed_owner = null, proposed_by = null, proposed_at = null \
         where id = $1 and proposed_owner is not null",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Proposes a new owner. Needs hand-over; the user must be able to accept.
pub async fn hand_over(db: &PgPool, who: &Actor, id: Uuid, to: Uuid) -> AppResult<()> {
    need(&visible(db, who, id).await?, HAND_OVER, "hand this over")?;
    if !candidates(db, who, id).await?.iter().any(|u| u.id == to) {
        return Err(AppError::BadRequest(
            "that user may not accept ownership of this, or owns it already".into(),
        ));
    }
    let mut tx = db.begin().await?;
    propose(&mut tx, who, id, to).await?;
    tx.commit().await?;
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

/// Removes an entry from the actor's inbox. The object is not touched.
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

/// An entry in a user's inbox. Entries stay until the user removes them;
/// removing one never touches the object.
#[derive(Debug, Serialize, FromRow)]
pub struct InboxItem {
    /// The entry's id, to remove it or to move the object with.
    pub notice_id: Uuid,
    pub object_id: Uuid,
    pub name: String,
    pub object_type: String,
    /// Why it is here: "handover" or "owner-set".
    pub task: String,
    pub owner_name: Option<String>,
    /// Whether the user owns the object now.
    pub is_owner: bool,
    /// Whether the hand over to the user still waits for them.
    pub pending: bool,
    /// Who handed it over, or set the owner.
    pub by_name: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Whether the user may accept ownership now.
    pub can_take: bool,
    /// A place where the user can see the object, to go to it.
    pub node_id: Option<Uuid>,
    pub leaf_id: Option<Uuid>,
}

/// The actor's inbox, newest first.
pub async fn inbox(db: &PgPool, who: &Actor) -> AppResult<Vec<InboxItem>> {
    let Some(me) = who.user_id else {
        return Ok(Vec::new());
    };
    Ok(sqlx::query_as(concat!(
        "select i.id as notice_id, o.id as object_id, o.name, o.type as object_type, i.kind as task, \
         (select username from users where id = o.owner_id) as owner_name, \
         coalesce(o.owner_id = $1, false) as is_owner, \
         coalesce(o.proposed_owner = $1, false) as pending, \
         (select username from users where id = i.by_user) as by_name, i.created_at, ",
        can_obj!("o.acl_id", "accept-ownership", "$2", "o"),
        " as can_take, pl.node_id, pl.leaf_id \
         from inbox_notices i join objects o on o.id = i.object_id \
         left join lateral (select l.node_id, l.id as leaf_id from leaves l \
           join nodes n on n.id = l.node_id where l.object_id = o.id and ",
        can!("l.acl_id", "read", "$2"),
        " and ",
        can!("n.acl_id", "read", "$2"),
        " limit 1) pl on true \
         where i.user_id = $1 order by i.created_at desc"
    ))
    .bind(me)
    .bind(who.p())
    .fetch_all(db)
    .await?)
}

/// Moves an object from the inbox into a folder: the owner files what was
/// handed to them. The object leaves its other folders and takes the policy
/// of the new one, so it is where its owner keeps it, under that folder's
/// rules. Needs the inbox entry, ownership, and write on the folder.
pub async fn move_from_inbox(
    db: &PgPool,
    who: &Actor,
    notice: Uuid,
    node_id: Uuid,
) -> AppResult<crate::tree::Leaf> {
    let object: Option<(Uuid, String, Option<Uuid>)> = sqlx::query_as(
        "select o.id, o.name, o.owner_id from inbox_notices i join objects o on o.id = i.object_id \
         where i.id = $1 and i.user_id = $2",
    )
    .bind(notice)
    .bind(who.user_id)
    .fetch_optional(db)
    .await?;
    let Some((object_id, name, owner)) = object else {
        return Err(AppError::NotFound("no such inbox entry".into()));
    };
    if owner.is_none() || owner != who.user_id {
        return Err(AppError::Forbidden(
            "only the owner moves it; take it over first".into(),
        ));
    }
    let n = crate::tree::node(db, who, node_id).await?;
    need(&n.rights, "write", "put things into this folder")?;
    let mut tx = db.begin().await?;
    sqlx::query("delete from leaves where object_id = $1")
        .bind(object_id)
        .execute(&mut *tx)
        .await?;
    let leaf_id: Uuid = sqlx::query_scalar(
        "insert into leaves (node_id, object_id, name, acl_id) values ($1, $2, $3, $4) returning id",
    )
    .bind(node_id)
    .bind(object_id)
    .bind(&name)
    .bind(n.acl_id)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query("update objects set acl_id = $2, updated_at = now() where id = $1")
        .bind(object_id)
        .bind(n.acl_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::tree::leaf(db, who, leaf_id).await
}
