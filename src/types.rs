//! Object types and the custom actions that apply to each.
//!
//! The built-in actions apply to every type and are never listed. A type
//! lists the custom actions that make sense for it; the access policy editor
//! offers those, and forms designed on the type will too. Managing types needs
//! the same right as managing actions: write on the actions policy.

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};

use crate::{
    access::{Actor, need_actions_write, slug},
    error::{AppError, AppResult},
};

#[derive(Debug, Serialize, FromRow)]
pub struct ObjectType {
    pub name: String,
    pub title: String,
    pub description: String,
    pub builtin: bool,
    /// The custom actions that apply to this type, sorted.
    pub actions: Vec<String>,
    /// How many objects have this type.
    pub objects: i64,
}

#[derive(Debug, Deserialize)]
pub struct TypeIn {
    pub name: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub actions: Option<Vec<String>>,
}

macro_rules! select_type {
    () => {
        "select t.name, t.title, t.description, t.builtin, \
         coalesce((select array_agg(a.action_name order by a.action_name) \
                   from object_type_actions a where a.type_name = t.name), '{}') as actions, \
         (select count(*) from objects o where o.type = t.name) as objects \
         from object_types t"
    };
}

pub async fn types(db: &PgPool) -> AppResult<Vec<ObjectType>> {
    Ok(sqlx::query_as(concat!(
        select_type!(),
        " order by not t.builtin, lower(t.title), t.name"
    ))
    .fetch_all(db)
    .await?)
}

pub async fn object_type(db: &PgPool, name: &str) -> AppResult<ObjectType> {
    sqlx::query_as(concat!(select_type!(), " where t.name = $1"))
        .bind(name)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("there is no type `{name}`")))
}

/// Refuses an object type that is not defined.
pub async fn need_type(db: &PgPool, name: &str) -> AppResult<()> {
    let ok: bool = sqlx::query_scalar("select exists (select 1 from object_types where name = $1)")
        .bind(name)
        .fetch_one(db)
        .await?;
    if ok {
        Ok(())
    } else {
        Err(AppError::BadRequest(format!("there is no type `{name}`")))
    }
}

async fn write_actions(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    name: &str,
    actions: &[String],
) -> AppResult<()> {
    let bad: Option<(String, bool)> = sqlx::query_as(
        "select a, coalesce(x.builtin, false) from unnest($1::text[]) a \
         left join actions x on x.name = a where x.name is null or x.builtin limit 1",
    )
    .bind(actions)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((a, builtin)) = bad {
        return Err(AppError::BadRequest(if builtin {
            format!("the built-in action `{a}` applies to every type; list only custom actions")
        } else {
            format!("there is no action `{a}`")
        }));
    }
    sqlx::query("delete from object_type_actions where type_name = $1")
        .bind(name)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "insert into object_type_actions (type_name, action_name) \
         select $1, a from unnest($2::text[]) a on conflict do nothing",
    )
    .bind(name)
    .bind(actions)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn create_type(db: &PgPool, who: &Actor, t: &TypeIn) -> AppResult<ObjectType> {
    need_actions_write(db, who).await?;
    let name = slug(t.name.as_deref().unwrap_or(""), "a type")?;
    let title = crate::tree::clean_name(t.title.as_deref().unwrap_or(name))?;
    let mut tx = db.begin().await?;
    let done = sqlx::query(
        "insert into object_types (name, title, description) values ($1, $2, $3) \
         on conflict do nothing",
    )
    .bind(name)
    .bind(&title)
    .bind(t.description.as_deref().unwrap_or("").trim())
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::Conflict(format!(
            "there is already a type `{name}`"
        )));
    }
    write_actions(&mut tx, name, t.actions.as_deref().unwrap_or(&[])).await?;
    tx.commit().await?;
    object_type(db, name).await
}

/// Changes a type's title, description and actions; what is left out stays.
/// A built-in type keeps its title and description too.
pub async fn update_type(
    db: &PgPool,
    who: &Actor,
    name: &str,
    t: &TypeIn,
) -> AppResult<ObjectType> {
    need_actions_write(db, who).await?;
    let cur = object_type(db, name).await?;
    let mut tx = db.begin().await?;
    if !cur.builtin && (t.title.is_some() || t.description.is_some()) {
        let title = match &t.title {
            Some(x) => crate::tree::clean_name(x)?,
            None => cur.title.clone(),
        };
        sqlx::query("update object_types set title = $2, description = $3 where name = $1")
            .bind(name)
            .bind(title)
            .bind(t.description.as_deref().unwrap_or(&cur.description).trim())
            .execute(&mut *tx)
            .await?;
    }
    if let Some(actions) = &t.actions {
        write_actions(&mut tx, name, actions).await?;
    }
    tx.commit().await?;
    object_type(db, name).await
}

/// Removes a custom type that no object has.
pub async fn delete_type(db: &PgPool, who: &Actor, name: &str) -> AppResult<()> {
    need_actions_write(db, who).await?;
    let t = object_type(db, name).await?;
    if t.builtin {
        return Err(AppError::Conflict(format!(
            "the built-in type `{name}` cannot be removed"
        )));
    }
    if t.objects > 0 {
        return Err(AppError::Conflict(format!(
            "{} object(s) have the type `{name}`; it cannot be removed while in use",
            t.objects
        )));
    }
    sqlx::query("delete from object_types where name = $1")
        .bind(name)
        .execute(db)
        .await?;
    Ok(())
}
