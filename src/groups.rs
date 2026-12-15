//! Groups and roles. Each is a principal and an object of kind `principal`
//! (type `group` or `role`), so it can be placed in trees and is controlled by
//! an access policy: read shows its members, write renames it and changes its
//! members, delete removes it, change-policy puts it under another policy.
//!
//! Groups and roles behave the same in checks. The difference is meaning:
//! groups say who people are (Sales), roles what they do (Managers).

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    access::{
        ADMINISTRATORS, Actor, DELETE, EVERYONE, OWNER_ROLE, Principal, SYSTEM_ACL, WRITE, need,
    },
    error::{AppError, AppResult},
    tree::{self, clean_name},
};

#[derive(Debug, Serialize)]
pub struct Group {
    /// The object id, which leaves point at.
    pub id: Uuid,
    pub principal_id: Uuid,
    /// "group" or "role".
    pub kind: String,
    pub name: String,
    /// Everyone and Administrators: cannot be renamed or deleted, and
    /// Everyone's members are all users.
    pub builtin: bool,
    pub acl_id: Uuid,
    pub acl_name: String,
    pub rights: Vec<String>,
    pub members: Vec<Principal>,
    /// Groups and roles this one is a direct member of.
    pub member_of: Vec<Principal>,
}

fn is_builtin(principal: Uuid) -> bool {
    principal == EVERYONE || principal == ADMINISTRATORS || principal == OWNER_ROLE
}

/// Roles decide rights across all objects; only administrators make,
/// change and delete them. Groups are ordinary objects under their policy.
pub fn need_admin_for_role(who: &Actor, kind: &str) -> AppResult<()> {
    if kind == "role" && !who.is_admin() {
        return Err(AppError::Forbidden(
            "only administrators make, change and delete roles".into(),
        ));
    }
    Ok(())
}

fn check_kind(kind: &str) -> AppResult<()> {
    if kind == "group" || kind == "role" {
        Ok(())
    } else {
        Err(AppError::BadRequest(
            "a group's kind is \"group\" or \"role\"".into(),
        ))
    }
}

/// The principal of a group object.
async fn principal_of(db: &PgPool, object_id: Uuid) -> AppResult<(Uuid, String, String)> {
    sqlx::query_as("select id, kind::text, name from principals where object_id = $1")
        .bind(object_id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::NotFound("no such group".into()))
}

pub async fn group(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Group> {
    let rights = tree::object_rights(db, who, id)
        .await
        .map_err(|_| AppError::NotFound("no such group".into()))?;
    let (principal_id, kind, name) = principal_of(db, id).await?;
    let (acl_id, acl_name): (Uuid, String) = sqlx::query_as(
        "select o.acl_id, a.name from objects o join objects a on a.id = o.acl_id where o.id = $1",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    let list = |q: &'static str| async move {
        sqlx::query_as::<_, Principal>(q)
            .bind(principal_id)
            .fetch_all(db)
            .await
    };
    let members = list(
        "select p.id, p.kind::text as kind, p.name, p.object_id from memberships m \
         join principals p on p.id = m.member_id where m.group_id = $1 \
         order by p.kind desc, lower(p.name), p.name",
    )
    .await?;
    let member_of = list(
        "select p.id, p.kind::text as kind, p.name, p.object_id from memberships m \
         join principals p on p.id = m.group_id where m.member_id = $1 \
         order by p.kind, lower(p.name), p.name",
    )
    .await?;
    Ok(Group {
        id,
        principal_id,
        kind,
        name,
        builtin: is_builtin(principal_id),
        acl_id,
        acl_name,
        rights,
        members,
        member_of,
    })
}

/// Creates the object and principal of a new group or role, unplaced, under
/// `acl_id`. Placing it is the caller's job, in the same transaction.
pub async fn insert_group(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    kind: &str,
    name: &str,
    acl_id: Uuid,
    owner: Option<Uuid>,
) -> AppResult<(Uuid, Uuid)> {
    check_kind(kind)?;
    let name = clean_name(name)?;
    let taken: bool = sqlx::query_scalar(
        "select exists (select 1 from principals where kind = $1::principal_kind and name = $2)",
    )
    .bind(kind)
    .bind(&name)
    .fetch_one(&mut **tx)
    .await?;
    if taken {
        return Err(AppError::Conflict(format!(
            "there is already a {kind} named “{name}”"
        )));
    }
    let object_id: Uuid = sqlx::query_scalar(
        "insert into objects (kind, type, name, owner_id, acl_id) \
         values ('principal', $1, $2, $3, $4) returning id",
    )
    .bind(kind)
    .bind(&name)
    .bind(owner)
    .bind(acl_id)
    .fetch_one(&mut **tx)
    .await?;
    let principal_id: Uuid = sqlx::query_scalar(
        "insert into principals (kind, name, object_id) values ($1::principal_kind, $2, $3) returning id",
    )
    .bind(kind)
    .bind(&name)
    .bind(object_id)
    .fetch_one(&mut **tx)
    .await?;
    Ok((object_id, principal_id))
}

/// Replaces the members of a group inside a transaction.
pub async fn write_members(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    principal_id: Uuid,
    members: &[Uuid],
) -> AppResult<()> {
    if principal_id == EVERYONE && !members.is_empty() {
        return Err(AppError::BadRequest(
            "Everyone has every user as a member; it takes no others".into(),
        ));
    }
    let kind: String = sqlx::query_scalar("select kind::text from principals where id = $1")
        .bind(principal_id)
        .fetch_one(&mut **tx)
        .await?;
    if kind == "role" && !members.is_empty() {
        return Err(AppError::BadRequest(
            "a role has no members: people have a role through an object, as its owner or \
             named in a form field for the role"
                .into(),
        ));
    }
    sqlx::query("delete from memberships where group_id = $1")
        .bind(principal_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "insert into memberships (group_id, member_id) \
         select $1, m from unnest($2::uuid[]) m on conflict do nothing",
    )
    .bind(principal_id)
    .bind(members)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Renames a group and replaces its members. Needs write on it. The built-in
/// groups keep their names, and Administrators keeps at least one member.
pub async fn update_group(
    db: &PgPool,
    who: &Actor,
    id: Uuid,
    name: Option<&str>,
    members: Option<&[Uuid]>,
) -> AppResult<Group> {
    let g = group(db, who, id).await?;
    need(&g.rights, WRITE, "change this group")?;
    need_admin_for_role(who, &g.kind)?;
    let mut tx = db.begin().await?;
    if let Some(name) = name {
        let name = clean_name(name)?;
        if name != g.name {
            if g.builtin {
                return Err(AppError::Conflict(format!(
                    "“{}” is built in and keeps its name",
                    g.name
                )));
            }
            let taken: bool = sqlx::query_scalar(
                "select exists (select 1 from principals where kind = $1::principal_kind and name = $2)",
            )
            .bind(&g.kind)
            .bind(&name)
            .fetch_one(&mut *tx)
            .await?;
            if taken {
                return Err(AppError::Conflict(format!(
                    "there is already a {} named “{name}”",
                    g.kind
                )));
            }
            sqlx::query("update principals set name = $2 where id = $1")
                .bind(g.principal_id)
                .bind(&name)
                .execute(&mut *tx)
                .await?;
            sqlx::query("update objects set name = $2, updated_at = now() where id = $1")
                .bind(id)
                .bind(&name)
                .execute(&mut *tx)
                .await?;
        }
    }
    if let Some(members) = members {
        if g.principal_id == ADMINISTRATORS && members.is_empty() {
            return Err(AppError::Conflict(
                "Administrators needs at least one member, or nobody could manage the system"
                    .into(),
            ));
        }
        write_members(&mut tx, g.principal_id, members).await?;
        sqlx::query("update objects set updated_at = now() where id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    group(db, who, id).await
}

/// Deletes a group: its object, its principal, its memberships, the policy
/// entries naming it and its leaves in every tree. Needs delete on it.
pub async fn delete_group(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let g = group(db, who, id).await?;
    need_admin_for_role(who, &g.kind)?;
    need(&g.rights, DELETE, "delete this group")?;
    if g.builtin {
        return Err(AppError::Conflict(format!(
            "“{}” is built in and cannot be deleted",
            g.name
        )));
    }
    sqlx::query("delete from objects where id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Returns the principal of a group or role, creating it unplaced under the
/// system ACL if it is missing. For seeding.
pub async fn ensure_group(db: &PgPool, kind: &str, name: &str) -> AppResult<Uuid> {
    if let Some(id) = sqlx::query_scalar(
        "select id from principals where kind = $1::principal_kind and name = $2",
    )
    .bind(kind)
    .bind(name)
    .fetch_optional(db)
    .await?
    {
        return Ok(id);
    }
    let mut tx = db.begin().await?;
    let (_, id) = insert_group(&mut tx, kind, name, SYSTEM_ACL, None).await?;
    tx.commit().await?;
    Ok(id)
}
