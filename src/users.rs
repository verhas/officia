//! Users: administrators add and remove them.
//!
//! A user is also a principal with the same id, kept in step by database
//! triggers (see `migrations/0001_schema.sql`), so policies and groups can name
//! users directly.

use serde::Serialize;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    access::{ADMINISTRATORS, Actor},
    error::{AppError, AppResult},
};

#[derive(Debug, Serialize, FromRow)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// How many objects the user owns.
    pub owns: i64,
    /// The groups the user is a direct member of.
    pub groups: Vec<String>,
    pub admin: bool,
    /// Two-factor authentication is set up.
    pub totp: bool,
}

fn need_admin(who: &Actor) -> AppResult<()> {
    if who.is_admin() {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "only administrators manage users".into(),
        ))
    }
}

/// A new password: long enough by the settings, and hashed.
async fn hash(db: &PgPool, password: &str) -> AppResult<String> {
    crate::auth::long_enough(db, password).await?;
    crate::auth::hash_password(password)
}

pub async fn list(db: &PgPool, who: &Actor) -> AppResult<Vec<User>> {
    need_admin(who)?;
    Ok(sqlx::query_as(
        "select u.id, u.username, u.created_at, \
         (select count(*) from objects o where o.owner_id = u.id) as owns, \
         coalesce((select array_agg(g.name order by g.name) from memberships m \
           join principals g on g.id = m.group_id where m.member_id = u.id), '{}') as groups, \
         exists (select 1 from memberships m where m.member_id = u.id and m.group_id = $1) as admin, \
         u.totp_secret is not null as totp \
         from users u order by lower(u.username)",
    )
    .bind(ADMINISTRATORS)
    .fetch_all(db)
    .await?)
}

/// Adds a user. Names are short, lower case words, as they appear in policies.
pub async fn create(db: &PgPool, who: &Actor, username: &str, password: &str) -> AppResult<Uuid> {
    need_admin(who)?;
    let name = username.trim();
    let ok = !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c));
    if !ok {
        return Err(AppError::BadRequest(
            "a user name uses lower case letters, digits, dots, dashes and underscores".into(),
        ));
    }
    let taken: bool = sqlx::query_scalar(
        "select exists (select 1 from users where username = $1) \
         or exists (select 1 from principals where kind = 'user' and name = $1)",
    )
    .bind(name)
    .fetch_one(db)
    .await?;
    if taken {
        return Err(AppError::Conflict(format!(
            "there is already a user named “{name}”"
        )));
    }
    Ok(sqlx::query_scalar(
        "insert into users (username, password_hash) values ($1, $2) returning id",
    )
    .bind(name)
    .bind(hash(db, password).await?)
    .fetch_one(db)
    .await?)
}

pub async fn set_password(db: &PgPool, who: &Actor, id: Uuid, password: &str) -> AppResult<()> {
    need_admin(who)?;
    let n = sqlx::query("update users set password_hash = $2 where id = $1")
        .bind(id)
        .bind(hash(db, password).await?)
        .execute(db)
        .await?;
    if n.rows_affected() == 0 {
        return Err(AppError::NotFound("no such user".into()));
    }
    // Whoever knew the old password is logged out.
    sqlx::query("delete from sessions where user_id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Turns off a user's 2FA, for one who lost their phone: they log in with
/// the password and set it up again.
pub async fn remove_totp(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    need_admin(who)?;
    let n = sqlx::query("update users set totp_secret = null, totp_pending = null where id = $1")
        .bind(id)
        .execute(db)
        .await?;
    if n.rows_affected() == 0 {
        return Err(AppError::NotFound("no such user".into()));
    }
    Ok(())
}

/// Deletes a user, with their principal, memberships and policy entries.
/// What they own goes to `heir` first; without one, a user who owns objects
/// is not deleted. Nobody deletes themselves, and Administrators keeps a
/// member.
pub async fn delete(db: &PgPool, who: &Actor, id: Uuid, heir: Option<Uuid>) -> AppResult<()> {
    need_admin(who)?;
    if who.user_id == Some(id) {
        return Err(AppError::BadRequest("you cannot delete yourself".into()));
    }
    let exists: bool = sqlx::query_scalar("select exists (select 1 from users where id = $1)")
        .bind(id)
        .fetch_one(db)
        .await?;
    if !exists {
        return Err(AppError::NotFound("no such user".into()));
    }
    let last_admin: bool = sqlx::query_scalar(
        "select exists (select 1 from memberships where group_id = $1 and member_id = $2) \
         and (select count(*) from memberships where group_id = $1) = 1",
    )
    .bind(ADMINISTRATORS)
    .bind(id)
    .fetch_one(db)
    .await?;
    if last_admin {
        return Err(AppError::Conflict(
            "this is the last administrator; make someone else one first".into(),
        ));
    }
    let mut tx = db.begin().await?;
    if let Some(heir) = heir {
        if heir == id {
            return Err(AppError::BadRequest(
                "the new owner must be another user".into(),
            ));
        }
        let ok: bool = sqlx::query_scalar("select exists (select 1 from users where id = $1)")
            .bind(heir)
            .fetch_one(&mut *tx)
            .await?;
        if !ok {
            return Err(AppError::BadRequest("the new owner must be a user".into()));
        }
        sqlx::query("update objects set owner_id = $2 where owner_id = $1")
            .bind(id)
            .bind(heir)
            .execute(&mut *tx)
            .await?;
    }
    let owns: i64 = sqlx::query_scalar("select count(*) from objects where owner_id = $1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if owns > 0 {
        return Err(AppError::Conflict(format!(
            "this user owns {owns} object{}; choose who takes them over",
            if owns == 1 { "" } else { "s" }
        )));
    }
    sqlx::query("delete from users where id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
