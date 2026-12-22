//! Owners and hand over.
//!
//! Every object has an owner: the user who made it. An owner is handed over
//! in two steps. Someone with the right `hand-over` proposes a user who has
//! the right `accept-ownership`; the object then appears in that user's
//! inbox. The proposed user takes it over, if they still have the right when
//! they do. Administrators set the owner directly.
//!
//! An object can also be offered to a group (`group_offers`). It is then in
//! the inbox of every member who may accept it, and the first to take it
//! over owns it.
//!
//! Until someone takes it over, a hand over can be rolled back: the offer
//! ends and leaves the inbox it was in. Putting an object into the Trash
//! rolls back its hand over, and what is in the Trash is not handed over.

use serde::Serialize;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    access::{Actor, EVERYONE, need},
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
    not_in_trash(db, id).await?;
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

/// The groups with at least one of these users, also through other groups.
async fn groups_with(db: &PgPool, users: &[Uuid]) -> AppResult<Vec<UserRef>> {
    Ok(sqlx::query_as(
        "with recursive g(id) as ( \
             select group_id from memberships where member_id = any($1) \
             union select m.group_id from memberships m join g on m.member_id = g.id) \
         select p.id, p.name from principals p where p.kind = 'group' \
         and (p.id in (select id from g) or (p.id = $2 and cardinality($1) > 0)) \
         order by lower(p.name), p.name",
    )
    .bind(users)
    .bind(EVERYONE)
    .fetch_all(db)
    .await?)
}

/// Whom an object can be handed over to.
#[derive(Debug, Serialize)]
pub struct Recipients {
    pub users: Vec<UserRef>,
    /// The groups where someone may accept it.
    pub groups: Vec<UserRef>,
}

pub async fn recipients(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Recipients> {
    let users = candidates(db, who, id).await?;
    let ids: Vec<Uuid> = users.iter().map(|u| u.id).collect();
    Ok(Recipients {
        groups: groups_with(db, &ids).await?,
        users,
    })
}

/// Whether a user has the right to accept ownership of an object.
pub async fn may_accept(db: &PgPool, user: Uuid, id: Uuid) -> AppResult<bool> {
    let a = Actor::user(db, user).await?;
    Ok(rights_of(db, &a, id)
        .await?
        .is_some_and(|r| r.iter().any(|x| x == ACCEPT)))
}

type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

/// Refuses what is in the Trash: it is not handed over.
async fn not_in_trash(db: impl sqlx::PgExecutor<'_>, id: Uuid) -> AppResult<()> {
    if crate::trash::contains(db, id).await? {
        return Err(AppError::Conflict(
            "it is in the Trash: put it back into a folder before handing it over".into(),
        ));
    }
    Ok(())
}

/// Offers an object to a user and tells them in their inbox. The caller has
/// checked the rights of both.
pub async fn propose(tx: &mut Tx<'_>, who: &Actor, id: Uuid, to: Uuid) -> AppResult<()> {
    not_in_trash(&mut **tx, id).await?;
    withdraw(tx, id).await?;
    sqlx::query(
        "update objects set proposed_owner = $2, proposed_by = $3, proposed_at = now() where id = $1",
    )
    .bind(id)
    .bind(to)
    .bind(who.user_id)
    .execute(&mut **tx)
    .await?;
    notice(tx, to, id, who.user_id).await
}

/// Puts a hand over into a user's inbox, where it stays until they remove it.
async fn notice(tx: &mut Tx<'_>, to: Uuid, id: Uuid, by: Option<Uuid>) -> AppResult<()> {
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
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Offers an object to a group. The caller has checked the rights.
pub async fn propose_group(tx: &mut Tx<'_>, who: &Actor, id: Uuid, group: Uuid) -> AppResult<()> {
    not_in_trash(&mut **tx, id).await?;
    withdraw(tx, id).await?;
    sqlx::query("insert into group_offers (object_id, group_id, by_user) values ($1, $2, $3)")
        .bind(id)
        .bind(group)
        .bind(who.user_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Rolls back the hand over of an object, if one waits: the offer ends, and
/// the user it was offered to loses its entry in their inbox. Offers to a
/// group leave the members' inboxes with the offer.
pub async fn withdraw(tx: &mut Tx<'_>, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "delete from inbox_notices i using objects o \
         where o.id = $1 and i.object_id = o.id and i.user_id = o.proposed_owner \
         and i.kind = 'handover'",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    end_offer(tx, id).await
}

/// Ends an offer to a user or a group, if there is one. The entry in the
/// inbox stays: for taking over.
async fn end_offer(tx: &mut Tx<'_>, id: Uuid) -> AppResult<()> {
    sqlx::query(
        "update objects set proposed_owner = null, proposed_by = null, proposed_at = null \
         where id = $1 and proposed_owner is not null",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("delete from group_offers where object_id = $1")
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

/// Offers the object to a group. Needs hand-over; someone in the group, other
/// than the owner, must be able to accept.
pub async fn hand_to_group(db: &PgPool, who: &Actor, id: Uuid, group: Uuid) -> AppResult<()> {
    let r = recipients(db, who, id).await?;
    if !r.groups.iter().any(|g| g.id == group) {
        return Err(AppError::BadRequest(
            "nobody else in that group may accept ownership of this".into(),
        ));
    }
    let mut tx = db.begin().await?;
    propose_group(&mut tx, who, id, group).await?;
    tx.commit().await?;
    Ok(())
}

/// Rolls back a hand over that nobody has taken yet. Whoever may hand the
/// object over cancels; the proposed owner declines. Either way the offer
/// leaves the inbox.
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
    let mut tx = db.begin().await?;
    withdraw(&mut tx, id).await?;
    tx.commit().await?;
    Ok(())
}

/// A run and its main form are handed over together, so they are taken over
/// together: the other of the two, if this is one of them.
pub async fn companions(db: impl sqlx::PgExecutor<'_>, id: Uuid) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "select main_form from workflow_runs where run_id = $1 \
         union select run_id from workflow_runs where main_form = $1",
    )
    .bind(id)
    .fetch_all(db)
    .await?)
}

/// The user the object is offered to, alone or in a group, becomes its owner,
/// if they may still accept ownership. Of a group, the first one wins.
pub async fn take_over(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let gone = || AppError::NotFound("this is not, or no longer, being handed over to you".into());
    let me = who.user_id.ok_or_else(gone)?;
    // Membership, not rights: god mode does not make one a member.
    let groups = Actor::user(db, me).await?.p();
    let Some(r) = rights_of(db, who, id).await? else {
        return Err(gone());
    };
    let mut also = Vec::new();
    for c in companions(db, id).await? {
        let r = rights_of(db, who, c).await?.unwrap_or_default();
        if r.iter().any(|x| x == ACCEPT) {
            also.push(c);
        }
    }

    let mut tx = db.begin().await?;
    let ids: Vec<Uuid> = [id].into_iter().chain(also).collect();
    // A step locks the run first, so this does too.
    sqlx::query("select 1 from workflow_runs where run_id = any($1) for update")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    // In one order, so two people taking a run and its form do not block
    // each other. The second finds the offer gone.
    sqlx::query("select 1 from objects where id = any($1) order by id for update")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    for object in ids {
        let personal: bool = sqlx::query_scalar(
            "select coalesce(proposed_owner = $2, false) from objects where id = $1",
        )
        .bind(object)
        .bind(me)
        .fetch_one(&mut *tx)
        .await?;
        let group: Option<Option<Uuid>> = sqlx::query_scalar(
            "select g.by_user from group_offers g join objects o on o.id = g.object_id \
             where o.id = $1 and g.group_id = any($2) and o.owner_id is distinct from $3",
        )
        .bind(object)
        .bind(&groups)
        .bind(me)
        .fetch_optional(&mut *tx)
        .await?;
        if !personal && group.is_none() {
            if object == id {
                return Err(gone());
            }
            continue;
        }
        if object == id && !r.iter().any(|x| x == ACCEPT) {
            return Err(AppError::Forbidden(
                "you no longer have the right to accept ownership of this".into(),
            ));
        }
        end_offer(&mut tx, object).await?;
        sqlx::query("update objects set owner_id = $2, updated_at = now() where id = $1")
            .bind(object)
            .bind(me)
            .execute(&mut *tx)
            .await?;
        // The group's entry is gone; the new owner keeps one of their own.
        if let Some(by) = group {
            notice(&mut tx, me, object, by).await?;
        }
    }
    tx.commit().await?;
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
    withdraw(&mut tx, id).await?;
    sqlx::query("update objects set owner_id = $2, updated_at = now() where id = $1")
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
    if n.rows_affected() > 0 {
        return Ok(());
    }
    // An offer to a group leaves only this member's inbox.
    let n = sqlx::query(
        "insert into group_offers_hidden (offer_id, user_id) \
         select id, $2 from group_offers where id = $1 on conflict do nothing",
    )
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
    /// Why it is here: "handover", "group-handover" or "owner-set".
    pub task: String,
    /// The group it is offered to, for a group hand over.
    pub group_name: Option<String>,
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
    /// Whether the user may change the object's policy, so may give it the
    /// policy of the folder they move it to.
    pub can_change_policy: bool,
    /// A place where the user can see the object, to go to it.
    pub node_id: Option<Uuid>,
    pub leaf_id: Option<Uuid>,
}

/// The actor's inbox, newest first. Offers to their groups are in it while
/// they last, if the actor may accept them and does not own the object.
pub async fn inbox(db: &PgPool, who: &Actor) -> AppResult<Vec<InboxItem>> {
    let Some(me) = who.user_id else {
        return Ok(Vec::new());
    };
    Ok(sqlx::query_as(concat!(
        "with i as ( \
           select id, object_id, kind, by_user, created_at, null::uuid as group_id \
             from inbox_notices where user_id = $1 \
           union all \
           select g.id, g.object_id, 'group-handover', g.by_user, g.created_at, g.group_id \
             from group_offers g join objects o on o.id = g.object_id \
             where g.group_id = any($3) and o.owner_id is distinct from $1 \
               and not exists (select 1 from group_offers_hidden h \
                 where h.offer_id = g.id and h.user_id = $1) \
               and ",
        can_obj!("o.acl_id", "accept-ownership", "$3", "o"),
        ") select i.id as notice_id, o.id as object_id, o.name, o.type as object_type, i.kind as task, \
         (select name from principals where id = i.group_id) as group_name, \
         (select username from users where id = o.owner_id) as owner_name, \
         coalesce(o.owner_id = $1, false) as is_owner, \
         (i.group_id is not null or coalesce(o.proposed_owner = $1, false)) as pending, \
         (select username from users where id = i.by_user) as by_name, i.created_at, ",
        can_obj!("o.acl_id", "accept-ownership", "$2", "o"),
        " as can_take, ",
        can_obj!("o.acl_id", "change-policy", "$2", "o"),
        " as can_change_policy, pl.node_id, pl.leaf_id \
         from i join objects o on o.id = i.object_id \
         left join lateral (select l.node_id, l.id as leaf_id from leaves l \
           join nodes n on n.id = l.node_id where l.object_id = o.id and ",
        can!("l.acl_id", "read", "$2"),
        " and ",
        can!("n.acl_id", "read", "$2"),
        " limit 1) pl on true order by i.created_at desc"
    ))
    .bind(me)
    .bind(who.p())
    .bind(Actor::user(db, me).await?.p())
    .fetch_all(db)
    .await?)
}

/// Moves an object from the inbox into a folder: the owner files what was
/// handed to them. The object leaves its other folders; its entry in the new
/// one takes the folder's policy. The object keeps its own policy: a Finance
/// document handed to Production for review stays a Finance document. With
/// `take_policy` it takes the folder's policy too, which needs change-policy
/// on the object. Needs the inbox entry, ownership, and write on the folder.
pub async fn move_from_inbox(
    db: &PgPool,
    who: &Actor,
    notice: Uuid,
    node_id: Uuid,
    take_policy: bool,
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
    if take_policy {
        let r = rights_of(db, who, object_id).await?.unwrap_or_default();
        need(&r, "change-policy", "give it the folder's policy")?;
        let from: Uuid = sqlx::query_scalar("select acl_id from objects where id = $1")
            .bind(object_id)
            .fetch_one(db)
            .await?;
        crate::access::need_switch(db, who, from, Some(object_id), n.acl_id).await?;
    }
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
    if take_policy {
        sqlx::query("update objects set acl_id = $2, updated_at = now() where id = $1")
            .bind(object_id)
            .bind(n.acl_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    crate::tree::leaf(db, who, leaf_id).await
}
