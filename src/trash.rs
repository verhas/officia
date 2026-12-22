//! The Trash.
//!
//! An object whose last place in the trees is deleted goes into the Trash
//! (table `trash`), which keeps the name and the folder of that place. A hand
//! over of the object, and of its run or main form, that nobody has taken yet
//! is rolled back: it leaves the inbox it was in. What is in the Trash is not
//! handed over. The Trash of a user shows what they deleted and what they own;
//! putting something back places it into a folder, and the database takes it
//! out of the Trash whenever it gets a place again.

use serde::Serialize;
use sqlx::{FromRow, PgExecutor, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    access::{Actor, WRITE, need},
    can,
    error::{AppError, AppResult},
    owners,
    tree::{self, Leaf},
};

type Tx<'a> = sqlx::Transaction<'a, sqlx::Postgres>;

/// Whether an object is in the Trash.
pub async fn contains(db: impl PgExecutor<'_>, id: Uuid) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar("select exists (select 1 from trash where object_id = $1)")
            .bind(id)
            .fetch_one(db)
            .await?,
    )
}

/// A place that was deleted: the object, the name it had and its folder.
#[derive(Debug, FromRow)]
pub struct Gone {
    pub object_id: Uuid,
    pub name: String,
    pub node_id: Uuid,
}

/// Puts into the Trash the objects of deleted places that have no place
/// left, and rolls back their hand overs. Runs in the transaction that
/// deleted the places, after the delete.
pub async fn collect(tx: &mut Tx<'_>, who: &Actor, mut gone: Vec<Gone>) -> AppResult<()> {
    gone.sort_by_key(|g| g.object_id);
    gone.dedup_by_key(|g| g.object_id);
    if gone.is_empty() {
        return Ok(());
    }
    let mut ids: Vec<Uuid> = gone.iter().map(|g| g.object_id).collect();
    for g in &gone {
        ids.extend(owners::companions(&mut **tx, g.object_id).await?);
    }
    ids.sort();
    ids.dedup();
    // The locks of a take over, in its order: either the take over comes
    // first and the owner has changed, or the offer is gone when it looks.
    // Two deletes of an object's last two places wait for each other here,
    // so the second sees that none is left.
    sqlx::query("select 1 from workflow_runs where run_id = any($1) for update")
        .bind(&ids)
        .execute(&mut **tx)
        .await?;
    sqlx::query("select 1 from objects where id = any($1) order by id for update")
        .bind(&ids)
        .execute(&mut **tx)
        .await?;
    for g in gone {
        let placed: bool =
            sqlx::query_scalar("select exists (select 1 from leaves where object_id = $1)")
                .bind(g.object_id)
                .fetch_one(&mut **tx)
                .await?;
        if placed {
            continue;
        }
        sqlx::query(
            "insert into trash (object_id, name, node_id, deleted_by) \
             values ($1, $2, (select id from nodes where id = $3), $4) \
             on conflict (object_id) do nothing",
        )
        .bind(g.object_id)
        .bind(&g.name)
        .bind(g.node_id)
        .bind(who.user_id)
        .execute(&mut **tx)
        .await?;
        owners::withdraw(tx, g.object_id).await?;
        for c in owners::companions(&mut **tx, g.object_id).await? {
            owners::withdraw(tx, c).await?;
        }
    }
    Ok(())
}

/// An object in the Trash, as its owner or whoever deleted it sees it.
#[derive(Debug, Serialize, FromRow)]
pub struct TrashItem {
    pub object_id: Uuid,
    /// The name of its last place.
    pub name: String,
    pub object_type: String,
    pub owner_name: Option<String>,
    pub is_owner: bool,
    pub deleted_by_name: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub deleted_at: OffsetDateTime,
    /// The folder it was in, if it still exists and the user may see it.
    pub node_id: Option<Uuid>,
    pub node_name: Option<String>,
    /// Whether the user may put it back into that folder.
    pub can_put_back: bool,
}

/// The objects in the Trash the actor deleted or owns, newest first. God
/// mode sees all.
pub async fn list(db: &PgPool, who: &Actor) -> AppResult<Vec<TrashItem>> {
    Ok(sqlx::query_as(concat!(
        "select t.object_id, t.name, o.type as object_type, \
         (select username from users where id = o.owner_id) as owner_name, \
         coalesce(o.owner_id = $1, false) as is_owner, \
         (select username from users where id = t.deleted_by) as deleted_by_name, \
         t.deleted_at, n.id as node_id, n.name as node_name, \
         (n.id is not null and ",
        can!("n.acl_id", "write", "$2"),
        ") as can_put_back \
         from trash t join objects o on o.id = t.object_id \
         left join nodes n on n.id = t.node_id and ",
        can!("n.acl_id", "read", "$2"),
        " where $2::uuid[] is null or t.deleted_by = $1 or o.owner_id = $1 \
         order by t.deleted_at desc"
    ))
    .bind(who.user_id)
    .bind(who.p())
    .fetch_all(db)
    .await?)
}

/// Puts an object from the actor's Trash into a folder, under the name of
/// its last place. Needs write on the folder; the place gets the folder's
/// policy, the object keeps its own.
pub async fn put_back(db: &PgPool, who: &Actor, object_id: Uuid, node_id: Uuid) -> AppResult<Leaf> {
    let name: Option<String> = sqlx::query_scalar(
        "select t.name from trash t join objects o on o.id = t.object_id \
         where t.object_id = $1 and ($3::uuid[] is null or t.deleted_by = $2 or o.owner_id = $2)",
    )
    .bind(object_id)
    .bind(who.user_id)
    .bind(who.p())
    .fetch_optional(db)
    .await?;
    let name = name.ok_or_else(|| AppError::NotFound("it is not in your Trash".into()))?;
    let n = tree::node(db, who, node_id).await?;
    need(&n.rights, WRITE, "put things into this folder")?;
    let leaf: Uuid = sqlx::query_scalar(
        "insert into leaves (node_id, object_id, name, acl_id) values ($1, $2, $3, $4) returning id",
    )
    .bind(node_id)
    .bind(object_id)
    .bind(&name)
    .bind(n.acl_id)
    .fetch_one(db)
    .await?;
    tree::leaf(db, who, leaf).await
}
