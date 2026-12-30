//! The tree store: a forest of trees whose nodes hold leaves, and each leaf
//! points at an object.
//!
//! Nodes form an adjacency list (`parent_id`). Moving a node is one update;
//! paths and subtrees come from recursive queries. The database guards the
//! structure: a node's parent is in the same tree, each tree has one root, and
//! a node cannot move into its own subtree (trigger `nodes_check_move`).
//!
//! Every function takes the acting user ([`Actor`]) and applies the rules in
//! `docs/forest.md`: rows the user may not read are left out of every result,
//! asking for one by id answers 404, and a missing right on a visible thing
//! answers 403. A tree's rights are its root node's rights.

use serde::Serialize;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    access::{self, Ace, Actor, DELETE, READ, WRITE, has, need},
    can, can_obj,
    error::{AppError, AppResult},
    rights, rights_obj, role_hit,
};

/// Columns of a [`Node`] for the principals in `$p`, followed by its FROM
/// clause over `nodes n`.
macro_rules! node_sql {
    ($p:literal) => {
        concat!(
            "select n.id, n.tree_id, n.parent_id, n.name, n.created_at, \
             n.acl_id, na.name as acl_name, n.types, n.types_only, ",
            rights!("n.acl_id", $p),
            " as rights, \
             (select count(*) from nodes c where c.parent_id = n.id and ",
            can!("c.acl_id", "read", $p),
            ") as child_count, \
             (select count(*) from leaves x where x.node_id = n.id and ",
            can!("x.acl_id", "read", $p),
            ") as leaf_count \
             from nodes n join objects na on na.id = n.acl_id"
        )
    };
}

/// Columns of a [`Leaf`] for the principals in `$p`, followed by its FROM
/// clause over `leaves l`. The object's details are null when the user may
/// read the leaf but not the object.
macro_rules! leaf_sql {
    ($p:literal) => {
        concat!(
            "select l.id, l.node_id, l.object_id, l.name, l.acl_id, la.name as acl_name, ",
            rights!("l.acl_id", $p),
            " as rights, \
             v.ok as object_readable, ",
            rights_obj!("o.acl_id", $p, "o"),
            " as object_rights, \
             case when v.ok then o.type end as object_type, \
             case when v.ok then o.kind::text end as kind, \
             case when v.ok then o.content_type end as content_type, \
             case when v.ok then coalesce(octet_length(o.bytes), octet_length(o.text_content), \
                  octet_length(o.form_data::text))::bigint end as size, \
             case when v.ok then o.updated_at end as updated_at, \
             case when v.ok then o.acl_id end as object_acl_id, \
             case when v.ok then oa.name end as object_acl_name, \
             case when v.ok then o.form_schema end as form_schema, \
             case when v.ok then o.owner_id end as owner_id, \
             case when v.ok then (select u.username from users u where u.id = o.owner_id) end as owner_name, \
             o.proposed_owner, \
             (select u.username from users u where u.id = o.proposed_owner) as proposed_owner_name, \
             (select g.name from group_offers f join principals g on g.id = f.group_id \
              where f.object_id = o.id) as proposed_group_name, \
             (o.proposed_owner is null and exists (select 1 from group_offers f \
              where f.object_id = o.id and f.group_id = any(",
            $p,
            "))) as offered_to_my_group, \
             (select count(*) from leaves x where x.object_id = l.object_id and ",
            can!("x.acl_id", "read", $p),
            ") as link_count \
             from leaves l join objects o on o.id = l.object_id \
             join objects la on la.id = l.acl_id join objects oa on oa.id = o.acl_id \
             cross join lateral (select ",
            can_obj!("o.acl_id", "read", $p, "o"),
            " as ok) v"
        )
    };
}

/// Counts what in the subtree of node `$1`, without the node itself, the
/// principals in `$2` may not delete.
const UNDELETABLE: &str = concat!(
    "with recursive sub as ( \
         select id, acl_id from nodes where id = $1 \
         union all \
         select n.id, n.acl_id from nodes n join sub on n.parent_id = sub.id \
     ), items as ( \
         select acl_id from sub where id <> $1 \
         union all select l.acl_id from leaves l join sub on sub.id = l.node_id \
     ) select count(*) from items i where not ",
    can!("i.acl_id", "delete", "$2")
);

#[derive(Debug, Serialize, FromRow)]
pub struct Tree {
    pub id: Uuid,
    pub root_id: Uuid,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// The user's rights on the root node.
    pub rights: Vec<String>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Node {
    pub id: Uuid,
    pub tree_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub acl_id: Uuid,
    pub acl_name: String,
    /// The object types offered first for new items, in order.
    pub types: Vec<String>,
    /// Whether objects of other types are refused.
    pub types_only: bool,
    /// What the user may do: read lists it, write adds and removes children.
    pub rights: Vec<String>,
    /// Children the user may read.
    pub child_count: i64,
    pub leaf_count: i64,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Leaf {
    pub id: Uuid,
    pub node_id: Uuid,
    pub object_id: Uuid,
    pub name: String,
    pub acl_id: Uuid,
    pub acl_name: String,
    /// Rights on the leaf: read sees it, write renames it, delete removes it.
    pub rights: Vec<String>,
    /// False when the user sees the leaf but may not read its object; the
    /// object fields below are then null.
    pub object_readable: bool,
    pub object_rights: Vec<String>,
    pub object_type: Option<String>,
    pub kind: Option<String>,
    pub content_type: Option<String>,
    pub size: Option<i64>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub updated_at: Option<OffsetDateTime>,
    pub object_acl_id: Option<Uuid>,
    pub object_acl_name: Option<String>,
    /// For filled forms: the form definition the data fills in.
    pub form_schema: Option<Uuid>,
    /// Who owns the object; null for what the system made.
    pub owner_id: Option<Uuid>,
    pub owner_name: Option<String>,
    /// During a hand over: who is to take the object over.
    pub proposed_owner: Option<Uuid>,
    pub proposed_owner_name: Option<String>,
    /// During a hand over to a group: the group, and whether the user is in it.
    pub proposed_group_name: Option<String>,
    pub offered_to_my_group: bool,
    /// How many leaves the user can see, in any tree, point at the same object.
    pub link_count: i64,
    /// Path of the leaf's folder below the listed node, in deep listings.
    #[sqlx(default)]
    pub folder: Option<String>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Crumb {
    pub id: Uuid,
    /// "…" when the user may not read that folder.
    pub name: String,
    pub readable: bool,
}

/// One folder as a file manager shows it.
#[derive(Debug, Serialize)]
pub struct Listing {
    pub node: Node,
    /// From the root down to and including `node`.
    pub path: Vec<Crumb>,
    pub nodes: Vec<Node>,
    pub leaves: Vec<Leaf>,
}

/// What deleting a node would remove, as far as the user can see.
#[derive(Debug, Serialize, FromRow)]
pub struct Stats {
    pub nodes: i64,
    pub leaves: i64,
    /// Folders and items inside, visible or not, the user may not delete. A
    /// delete is refused while this is not zero.
    pub undeletable: i64,
}

/// One place where an object appears.
#[derive(Debug, Serialize, FromRow)]
pub struct Placement {
    pub leaf_id: Uuid,
    pub leaf_name: String,
    pub node_id: Uuid,
    pub tree_id: Uuid,
    /// Names from the root to the leaf's folder, joined with " / ".
    pub path: String,
}

/// Content of a new object.
pub enum Content {
    Text(String),
    Form(serde_json::Value),
    File {
        content_type: Option<String>,
        bytes: Vec<u8>,
    },
    /// An access policy with its entries.
    Acl(Vec<Ace>),
    /// A group or role (the object type says which) with its members.
    Group(Vec<Uuid>),
}

/// Trims a user-given name and rejects empty, overlong or control characters.
pub fn clean_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::BadRequest("a name cannot be empty".into()));
    }
    if name.chars().count() > 255 {
        return Err(AppError::BadRequest(
            "a name can be at most 255 characters".into(),
        ));
    }
    if name.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "a name cannot contain control characters".into(),
        ));
    }
    Ok(name.to_string())
}

/// The trees whose root the user may read.
pub async fn list_trees(db: &PgPool, who: &Actor) -> AppResult<Vec<Tree>> {
    Ok(sqlx::query_as(concat!(
        "select t.id, r.id as root_id, r.name, t.created_at, ",
        rights!("r.acl_id", "$1"),
        " as rights from trees t join nodes r on r.tree_id = t.id and r.parent_id is null \
         where ",
        can!("r.acl_id", "read", "$1"),
        " order by lower(r.name), r.name, t.id"
    ))
    .bind(who.p())
    .fetch_all(db)
    .await?)
}

/// Creates a tree. Needs write on the forest; the root gets the forest's ACL.
pub async fn create_tree(db: &PgPool, who: &Actor, name: &str) -> AppResult<Tree> {
    let name = clean_name(name)?;
    let forest = access::forest_acl(db).await?;
    need(&who.rights_on(db, forest).await?, WRITE, "create trees")?;
    let mut tx = db.begin().await?;
    let (id, created_at): (Uuid, OffsetDateTime) =
        sqlx::query_as("insert into trees default values returning id, created_at")
            .fetch_one(&mut *tx)
            .await?;
    let root_id: Uuid = sqlx::query_scalar(
        "insert into nodes (tree_id, name, acl_id) values ($1, $2, $3) returning id",
    )
    .bind(id)
    .bind(&name)
    .bind(forest)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Tree {
        id,
        root_id,
        name,
        created_at,
        rights: who.rights_on(db, forest).await?,
    })
}

/// Deletes a tree with all its nodes and leaves. Objects that have no place
/// left go into the Trash. Needs write on the forest and delete on the root
/// and on everything in the tree.
pub async fn delete_tree(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let root: Uuid =
        sqlx::query_scalar("select id from nodes where tree_id = $1 and parent_id is null")
            .bind(id)
            .fetch_optional(db)
            .await?
            .ok_or_else(|| AppError::NotFound("no such tree".into()))?;
    let r = node(db, who, root)
        .await
        .map_err(|_| AppError::NotFound("no such tree".into()))?;
    need(&r.rights, DELETE, "delete this tree")?;
    let forest = access::forest_acl(db).await?;
    need(&who.rights_on(db, forest).await?, WRITE, "delete trees")?;
    check_subtree_deletable(db, who, root).await?;
    let mut tx = db.begin().await?;
    let gone: Vec<crate::trash::Gone> = sqlx::query_as(
        "select l.object_id, l.name, l.node_id from leaves l \
         join nodes n on n.id = l.node_id where n.tree_id = $1",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("delete from trees where id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    crate::trash::collect(&mut tx, who, gone).await?;
    tx.commit().await?;
    Ok(())
}

async fn check_subtree_deletable(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let blocked: i64 = sqlx::query_scalar(UNDELETABLE)
        .bind(id)
        .bind(who.p())
        .fetch_one(db)
        .await?;
    if blocked > 0 {
        return Err(AppError::Forbidden(format!(
            "it contains {blocked} folder{s} or item{s} you may not delete",
            s = if blocked == 1 { "" } else { "s" }
        )));
    }
    Ok(())
}

/// A node the user may read, with their rights on it; 404 otherwise.
pub async fn node(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Node> {
    let n: Option<Node> = sqlx::query_as(concat!(node_sql!("$2"), " where n.id = $1"))
        .bind(id)
        .bind(who.p())
        .fetch_optional(db)
        .await?;
    match n {
        Some(n) if has(&n.rights, READ) => Ok(n),
        _ => Err(AppError::NotFound("no such folder".into())),
    }
}

/// The subfolders of a node the user may read, sorted by name.
pub async fn children(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Vec<Node>> {
    node(db, who, id).await?;
    Ok(sqlx::query_as(concat!(
        node_sql!("$2"),
        " where n.parent_id = $1 and ",
        can!("n.acl_id", "read", "$2"),
        " order by lower(n.name), n.name, n.id"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_all(db)
    .await?)
}

/// Names from the root down to and including the node. Folders the user may
/// not read show as "…".
pub async fn path(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Vec<Crumb>> {
    Ok(sqlx::query_as(concat!(
        "with recursive up as ( \
             select id, parent_id, name, acl_id, 0 as depth from nodes where id = $1 \
             union all \
             select n.id, n.parent_id, n.name, n.acl_id, up.depth + 1 \
             from nodes n join up on n.id = up.parent_id \
         ) select id, case when ok then name else '…' end as name, ok as readable \
           from up cross join lateral (select ",
        can!("up.acl_id", "read", "$2"),
        " as ok) v order by depth desc"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_all(db)
    .await?)
}

/// The leaves of a node the user may read; with `deep`, also those of all
/// subfolders reachable through folders the user may read.
pub async fn leaves(db: &PgPool, who: &Actor, id: Uuid, deep: bool) -> AppResult<Vec<Leaf>> {
    node(db, who, id).await?;
    let q = if deep {
        concat!(
            "with recursive sub as ( \
                 select id, null::text as folder from nodes where id = $1 \
                 union all \
                 select n.id, coalesce(sub.folder || ' / ', '') || n.name \
                 from nodes n join sub on n.parent_id = sub.id where ",
            can!("n.acl_id", "read", "$2"),
            ") select l.*, sub.folder from (",
            leaf_sql!("$2"),
            ") l join sub on sub.id = l.node_id where 'read' = any(l.rights) \
             order by sub.folder nulls first, lower(l.name), l.name, l.id"
        )
    } else {
        concat!(
            leaf_sql!("$2"),
            " where l.node_id = $1 and ",
            can!("l.acl_id", "read", "$2"),
            " order by lower(l.name), l.name, l.id"
        )
    };
    Ok(sqlx::query_as(q)
        .bind(id)
        .bind(who.p())
        .fetch_all(db)
        .await?)
}

pub async fn listing(db: &PgPool, who: &Actor, id: Uuid, deep: bool) -> AppResult<Listing> {
    let node = node(db, who, id).await?;
    Ok(Listing {
        path: path(db, who, id).await?,
        nodes: children(db, who, id).await?,
        leaves: leaves(db, who, id, deep).await?,
        node,
    })
}

pub async fn stats(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Stats> {
    node(db, who, id).await?;
    let (nodes, leaves): (i64, i64) = sqlx::query_as(concat!(
        "with recursive sub as ( \
             select id from nodes where id = $1 \
             union all \
             select n.id from nodes n join sub on n.parent_id = sub.id where ",
        can!("n.acl_id", "read", "$2"),
        ") select (select count(*) from sub) - 1, \
                  (select count(*) from leaves l where l.node_id in (select id from sub) and ",
        can!("l.acl_id", "read", "$2"),
        ")"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_one(db)
    .await?;
    let undeletable = sqlx::query_scalar(UNDELETABLE)
        .bind(id)
        .bind(who.p())
        .fetch_one(db)
        .await?;
    Ok(Stats {
        nodes,
        leaves,
        undeletable,
    })
}

/// Creates a folder. Needs write on the parent; the folder gets its ACL.
pub async fn create_node(db: &PgPool, who: &Actor, parent_id: Uuid, name: &str) -> AppResult<Node> {
    let name = clean_name(name)?;
    let parent = node(db, who, parent_id).await?;
    need(&parent.rights, WRITE, "add folders here")?;
    let id: Uuid = sqlx::query_scalar(
        "insert into nodes (tree_id, parent_id, name, acl_id, types, types_only) \
         select $1, $2, $3, $4, types, types_only from nodes where id = $2 returning id",
    )
    .bind(parent.tree_id)
    .bind(parent_id)
    .bind(&name)
    .bind(parent.acl_id)
    .fetch_one(db)
    .await?;
    node(db, who, id).await
}

/// Sets which object types a folder offers, in order, and whether it takes
/// only those. Needs change-policy on the folder; with `recursive`, on every
/// folder inside as well. What is in the folders already stays.
pub async fn set_types(
    db: &PgPool,
    who: &Actor,
    id: Uuid,
    types: &[String],
    only: bool,
    recursive: bool,
) -> AppResult<()> {
    let what = "change which types this folder takes";
    need(
        &node(db, who, id).await?.rights,
        access::CHANGE_POLICY,
        what,
    )?;
    for (i, t) in types.iter().enumerate() {
        crate::types::need_type(db, t).await?;
        if types[..i].contains(t) {
            return Err(AppError::BadRequest(format!(
                "the type `{t}` is listed twice"
            )));
        }
    }
    let mut tx = db.begin().await?;
    if recursive {
        let blocked: i64 = sqlx::query_scalar(concat!(
            "with recursive sub as ( \
                 select id, acl_id from nodes where id = $1 \
                 union all \
                 select n.id, n.acl_id from nodes n join sub on n.parent_id = sub.id \
             ) select count(*) from sub i where not ",
            can!("i.acl_id", "change-policy", "$2")
        ))
        .bind(id)
        .bind(who.p())
        .fetch_one(&mut *tx)
        .await?;
        if blocked > 0 {
            return Err(AppError::Forbidden(format!(
                "you may not change {blocked} of the folders inside"
            )));
        }
    }
    sqlx::query(
        "with recursive sub as ( \
             select id from nodes where id = $1 \
             union all \
             select n.id from nodes n join sub on n.parent_id = sub.id where $4 \
         ) update nodes set types = $2, types_only = $3 where id in (select id from sub)",
    )
    .bind(id)
    .bind(types)
    .bind(only)
    .bind(recursive)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Renames a node; renaming a root renames its tree. Needs write on the node.
pub async fn rename_node(db: &PgPool, who: &Actor, id: Uuid, name: &str) -> AppResult<Node> {
    let name = clean_name(name)?;
    need(
        &node(db, who, id).await?.rights,
        WRITE,
        "rename this folder",
    )?;
    sqlx::query("update nodes set name = $2 where id = $1")
        .bind(id)
        .bind(&name)
        .execute(db)
        .await?;
    node(db, who, id).await
}

/// Write on the parent of node `n`, which is removing a child from it.
async fn need_parent_write(db: &PgPool, who: &Actor, n: &Node, what: &str) -> AppResult<()> {
    let Some(parent) = n.parent_id else {
        return Ok(());
    };
    let r: Vec<String> = sqlx::query_scalar(concat!(
        "select ",
        rights!("x.acl_id", "$2"),
        " from nodes x where x.id = $1"
    ))
    .bind(parent)
    .bind(who.p())
    .fetch_one(db)
    .await?;
    need(&r, WRITE, what)
}

/// Deletes a node with its subtree and leaves. Objects that have no place
/// left go into the Trash. Needs delete on the node and everything below it,
/// and write on its parent.
pub async fn delete_node(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let n = node(db, who, id).await?;
    if n.parent_id.is_none() {
        return Err(AppError::Conflict(
            "the root of a tree cannot be deleted; delete the tree instead".into(),
        ));
    }
    need(
        &n.rights,
        DELETE,
        &format!("delete the folder “{}”", n.name),
    )?;
    need_parent_write(db, who, &n, "remove folders from here").await?;
    check_subtree_deletable(db, who, id).await?;
    let mut tx = db.begin().await?;
    let gone: Vec<crate::trash::Gone> = sqlx::query_as(
        "with recursive s(id) as ( \
             select $1::uuid union all select n.id from nodes n join s on n.parent_id = s.id) \
         select l.object_id, l.name, l.node_id from leaves l where l.node_id in (select id from s)",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query("delete from nodes where id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    crate::trash::collect(&mut tx, who, gone).await?;
    tx.commit().await?;
    Ok(())
}

/// A leaf with the rights on it and on its folder, for checks.
#[derive(FromRow)]
struct LeafCheck {
    name: String,
    node_id: Uuid,
    rights: Vec<String>,
    node_rights: Vec<String>,
}

async fn leaf_checks(db: &PgPool, who: &Actor, ids: &[Uuid]) -> AppResult<Vec<LeafCheck>> {
    let rows: Vec<LeafCheck> = sqlx::query_as(concat!(
        "select l.name, l.node_id, ",
        rights!("l.acl_id", "$2"),
        " as rights, ",
        rights!("n.acl_id", "$2"),
        " as node_rights from leaves l join nodes n on n.id = l.node_id where l.id = any($1)"
    ))
    .bind(ids)
    .bind(who.p())
    .fetch_all(db)
    .await?;
    let visible = rows.iter().filter(|r| has(&r.rights, READ)).count();
    if visible < ids.len() {
        return Err(AppError::NotFound("an item no longer exists".into()));
    }
    Ok(rows)
}

/// Moves nodes and leaves into `target`, all or nothing.
///
/// Moving takes an item out of one folder and into another: it needs delete
/// on the item, write on the folder it leaves and write on the target. Leaves
/// can move to any tree. Nodes move only within their own tree. A moved item
/// keeps its ACL.
pub async fn move_items(
    db: &PgPool,
    who: &Actor,
    target: Uuid,
    node_ids: &[Uuid],
    leaf_ids: &[Uuid],
) -> AppResult<()> {
    let t = node(db, who, target).await?;
    need(&t.rights, WRITE, "put things into this folder")?;
    for id in node_ids {
        let n = node(db, who, *id)
            .await
            .map_err(|_| AppError::NotFound("a folder to move no longer exists".into()))?;
        if n.tree_id != t.tree_id {
            return Err(AppError::Conflict(
                "folders can only be moved within their own tree".into(),
            ));
        }
        if n.parent_id != Some(target) {
            need(&n.rights, DELETE, &format!("move the folder “{}”", n.name))?;
            need_parent_write(db, who, &n, "take folders out of their folder").await?;
        }
    }
    for l in leaf_checks(db, who, leaf_ids).await? {
        if l.node_id != target {
            need(&l.rights, DELETE, &format!("move “{}”", l.name))?;
            need(&l.node_rights, WRITE, "take items out of their folder")?;
        }
    }

    let mut tx = db.begin().await?;
    for id in node_ids {
        sqlx::query(
            "update nodes set parent_id = $1 where id = $2 and parent_id is distinct from $1",
        )
        .bind(target)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    if !leaf_ids.is_empty() {
        sqlx::query("update leaves set node_id = $1 where id = any($2) and node_id <> $1")
            .bind(target)
            .bind(leaf_ids)
            .execute(&mut *tx)
            .await?;
        let present: i64 = sqlx::query_scalar("select count(*) from leaves where id = any($1)")
            .bind(leaf_ids)
            .fetch_one(&mut *tx)
            .await?;
        if present < leaf_ids.len() as i64 {
            return Err(AppError::NotFound(
                "an item to move no longer exists".into(),
            ));
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Places the objects of the given leaves into `target` as well, under the
/// same names. Needs read on the leaves and write on the target; the new
/// leaves get the target's ACL. Objects already in `target` are skipped.
/// Returns how many new leaves were made.
pub async fn link_leaves(
    db: &PgPool,
    who: &Actor,
    target: Uuid,
    leaf_ids: &[Uuid],
) -> AppResult<u64> {
    let t = node(db, who, target).await?;
    need(&t.rights, WRITE, "put things into this folder")?;
    leaf_checks(db, who, leaf_ids).await?;
    let done = sqlx::query(
        "insert into leaves (node_id, object_id, name, acl_id) \
         select $1, object_id, name, $3 from leaves where id = any($2) \
         on conflict (node_id, object_id) do nothing",
    )
    .bind(target)
    .bind(leaf_ids)
    .bind(t.acl_id)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

/// A leaf the user may read, whether or not they may read its object.
pub async fn leaf(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Leaf> {
    let l: Option<Leaf> = sqlx::query_as(concat!(leaf_sql!("$2"), " where l.id = $1"))
        .bind(id)
        .bind(who.p())
        .fetch_optional(db)
        .await?;
    match l {
        Some(l) if has(&l.rights, READ) => Ok(l),
        _ => Err(AppError::NotFound("no such item".into())),
    }
}

/// The user's rights on an object; 404 unless they include read.
pub async fn object_rights(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Vec<String>> {
    let r: Option<Vec<String>> = sqlx::query_scalar(concat!(
        "select ",
        rights_obj!("x.acl_id", "$2", "x"),
        " from objects x where x.id = $1"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_optional(db)
    .await?;
    match r {
        Some(r) if has(&r, READ) => Ok(r),
        _ => Err(AppError::NotFound("no such object".into())),
    }
}

/// Links a filled form to the form definition it fills in. Needs write on
/// the data and read on the definition.
pub async fn set_form_schema(db: &PgPool, who: &Actor, id: Uuid, schema: Uuid) -> AppResult<()> {
    need(&object_rights(db, who, id).await?, WRITE, "change this")?;
    refuse_main_form(db, id).await?;
    refuse_run(db, id).await?;
    let kind: String = sqlx::query_scalar("select kind::text from objects where id = $1")
        .bind(id)
        .fetch_one(db)
        .await?;
    if kind != "form" {
        return Err(AppError::BadRequest(
            "only form data can fill in a form".into(),
        ));
    }
    object_rights(db, who, schema).await.map_err(|_| {
        AppError::BadRequest("there is no such form definition you may read".into())
    })?;
    let ty: String = sqlx::query_scalar("select type from objects where id = $1")
        .bind(schema)
        .fetch_one(db)
        .await?;
    if ty != "form-definition" {
        return Err(AppError::BadRequest(
            "that object is not a form definition".into(),
        ));
    }
    sqlx::query("update objects set form_schema = $2, updated_at = now() where id = $1")
        .bind(id)
        .bind(schema)
        .execute(db)
        .await?;
    Ok(())
}

/// Copies the object behind a leaf into the same folder, so editing can start
/// from an existing state. Needs read on the object and write on the folder.
/// The copy is named "<name> Copy", then "<name> Copy 1", "<name> Copy 2" and
/// so on, whichever is free in the folder. It gets the folder's policy and the
/// actor as owner, like a new object. Policies, groups and roles are not
/// copied.
pub async fn duplicate(db: &PgPool, who: &Actor, leaf_id: Uuid) -> AppResult<Leaf> {
    let l = leaf(db, who, leaf_id).await?;
    let n = node(db, who, l.node_id).await?;
    need(&n.rights, WRITE, "put things into this folder")?;
    object_rights(db, who, l.object_id).await?;
    let kind: String = sqlx::query_scalar("select kind::text from objects where id = $1")
        .bind(l.object_id)
        .fetch_one(db)
        .await?;
    if matches!(kind.as_str(), "acl" | "principal") {
        return Err(AppError::BadRequest(
            "access policies, groups and roles cannot be duplicated".into(),
        ));
    }
    let ty: String = sqlx::query_scalar("select type from objects where id = $1")
        .bind(l.object_id)
        .fetch_one(db)
        .await?;
    if ty == crate::relations::KIND_TYPE {
        return Err(AppError::BadRequest(
            "a relation kind cannot be duplicated: its name is its own; make a new one".into(),
        ));
    }
    if crate::runs::is_run(db, l.object_id).await? {
        return Err(AppError::BadRequest(
            "a workflow run cannot be duplicated; start a new one".into(),
        ));
    }
    let taken: Vec<String> = sqlx::query_scalar("select name from leaves where node_id = $1")
        .bind(l.node_id)
        .fetch_all(db)
        .await?;
    let base = format!("{} Copy", l.name);
    let mut name = base.clone();
    let mut i = 1;
    while taken.contains(&name) {
        name = format!("{base} {i}");
        i += 1;
    }
    let name = clean_name(&name)?;
    let mut tx = db.begin().await?;
    let object_id: Uuid = sqlx::query_scalar(
        "insert into objects (kind, type, name, owner_id, content_type, bytes, text_content, form_data, form_schema, acl_id) \
         select kind, type, $2, $3, content_type, bytes, text_content, form_data, form_schema, $4 \
         from objects where id = $1 returning id",
    )
    .bind(l.object_id)
    .bind(&name)
    .bind(who.user_id)
    .bind(n.acl_id)
    .fetch_one(&mut *tx)
    .await?;
    let new_leaf: Uuid = sqlx::query_scalar(
        "insert into leaves (node_id, object_id, name, acl_id) values ($1, $2, $3, $4) returning id",
    )
    .bind(l.node_id)
    .bind(object_id)
    .bind(&name)
    .bind(n.acl_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    leaf(db, who, new_leaf).await
}

/// A run changes only by its steps, never as data.
async fn refuse_run(db: &PgPool, id: Uuid) -> AppResult<()> {
    if crate::runs::is_run(db, id).await? {
        return Err(AppError::BadRequest(
            "a workflow run changes only by its steps".into(),
        ));
    }
    Ok(())
}

/// The main form of a run stays a filled form of the workflow's form.
async fn refuse_main_form(db: &PgPool, id: Uuid) -> AppResult<()> {
    let main: bool =
        sqlx::query_scalar("select exists (select 1 from workflow_runs where main_form = $1)")
            .bind(id)
            .fetch_one(db)
            .await?;
    if main {
        return Err(AppError::Conflict(
            "it is the main form of a workflow run, so its type and form stay".into(),
        ));
    }
    Ok(())
}

/// A run is started from its workflow, never made from data.
fn refuse_bare_run(ty: &str) -> AppResult<()> {
    if ty == "workflow-instance" {
        return Err(AppError::BadRequest(
            "a workflow run is started from its workflow".into(),
        ));
    }
    Ok(())
}

/// The storage kind a built-in type needs; custom types fit any kind of
/// content except policies and principals.
fn kinds_for(ty: &str) -> &'static [&'static str] {
    match ty {
        "note" | "markdown-note" | "workflow-script" | "workflow-test" => &["text"],
        "file" => &["file", "blob"],
        "form-definition"
        | "form-data"
        | "workflow-definition"
        | "workflow-action-form"
        | "workflow-instance"
        | "relation-kind" => &["form"],
        "acl" => &["acl"],
        "group" | "role" => &["principal"],
        _ => &["text", "file", "blob", "form"],
    }
}

/// Changes the type of an object. Needs write on the object. The new type
/// must fit how the content is stored: a note stays text, a filled form stays
/// form data. Policies, groups and roles keep their types.
pub async fn set_type(db: &PgPool, who: &Actor, id: Uuid, ty: &str) -> AppResult<()> {
    need(&object_rights(db, who, id).await?, WRITE, "change this")?;
    crate::types::need_type(db, ty).await?;
    refuse_main_form(db, id).await?;
    refuse_run(db, id).await?;
    let (kind, old): (String, String) =
        sqlx::query_as("select kind::text, type from objects where id = $1")
            .bind(id)
            .fetch_one(db)
            .await?;
    if old == ty {
        return Ok(());
    }
    if matches!(kind.as_str(), "acl" | "principal") {
        return Err(AppError::BadRequest(
            "access policies, groups and roles cannot change their type".into(),
        ));
    }
    if old == crate::relations::KIND_TYPE || ty == crate::relations::KIND_TYPE {
        return Err(AppError::BadRequest(
            "relation kinds are made as such and stay so; make a new relation kind instead".into(),
        ));
    }
    refuse_bare_run(ty)?;
    if crate::workflow::is_published(db, id).await? {
        return Err(AppError::BadRequest(
            "this workflow has published versions, so it stays a workflow".into(),
        ));
    }
    if kinds_for(ty).contains(&kind.as_str()) {
        if kind == "form" {
            let data: serde_json::Value =
                sqlx::query_scalar("select form_data from objects where id = $1")
                    .bind(id)
                    .fetch_one(db)
                    .await?;
            check_form_definition(ty, &data)?;
        }
        sqlx::query("update objects set type = $2, updated_at = now() where id = $1")
            .bind(id)
            .bind(ty)
            .execute(db)
            .await?;
        return Ok(());
    }
    // Text and form data convert into each other: a note made by mistake can
    // become a filled form. Text must be empty or JSON; form data becomes its
    // JSON text.
    match (
        kind.as_str(),
        kinds_for(ty).contains(&"form"),
        kinds_for(ty).contains(&"text"),
    ) {
        ("text", true, _) => {
            let text: String = sqlx::query_scalar("select text_content from objects where id = $1")
                .bind(id)
                .fetch_one(db)
                .await?;
            let data: serde_json::Value = if text.trim().is_empty() {
                serde_json::json!({})
            } else {
                serde_json::from_str(&text).map_err(|_| {
                    AppError::BadRequest(format!(
                        "the text is not JSON, so it cannot become {ty} data; empty it first or keep it as text"
                    ))
                })?
            };
            check_form_definition(ty, &data)?;
            sqlx::query(
                "update objects set kind = 'form', type = $2, form_data = $3, text_content = null, \
                 content_type = 'application/json', updated_at = now() where id = $1",
            )
            .bind(id)
            .bind(ty)
            .bind(data)
            .execute(db)
            .await?;
        }
        ("form", _, true) => {
            sqlx::query(
                "update objects set kind = 'text', type = $2, text_content = jsonb_pretty(form_data), \
                 form_data = null, form_schema = null, content_type = 'text/plain; charset=utf-8', \
                 updated_at = now() where id = $1",
            )
            .bind(id)
            .bind(ty)
            .execute(db)
            .await?;
        }
        _ => {
            return Err(AppError::BadRequest(format!(
                "a {kind} object cannot have the type {ty}"
            )));
        }
    }
    Ok(())
}

/// The form definition a filled form fills in. Reading the data is enough:
/// whoever may see the answers may see the questions.
pub async fn form_of(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<serde_json::Value> {
    object_rights(db, who, id).await?;
    let v: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        "select d.form_data from objects o join objects d on d.id = o.form_schema \
         where o.id = $1 and d.type = 'form-definition'",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    v.flatten()
        .ok_or_else(|| AppError::NotFound("this object fills in no form".into()))
}

/// The objects of one type the actor may read, to choose from.
pub async fn objects_of_type(db: &PgPool, who: &Actor, ty: &str) -> AppResult<Vec<ObjectRef>> {
    Ok(sqlx::query_as(concat!(
        "select x.id, x.name, (select n.name from leaves l join nodes n on n.id = l.node_id \
           where l.object_id = x.id order by n.name limit 1) as folder \
         from objects x where x.type = $1 and ",
        can_obj!("x.acl_id", "read", "$2", "x"),
        " order by lower(x.name), x.name, x.id"
    ))
    .bind(ty)
    .bind(who.p())
    .fetch_all(db)
    .await?)
}

#[derive(Debug, Serialize, FromRow)]
pub struct ObjectRef {
    pub id: Uuid,
    pub name: String,
    /// A folder it is placed in, to group a long list by.
    pub folder: Option<String>,
}

/// Every object has an owner, so a form cannot have a field keyed `owner`:
/// in form data that key would claim the Owner role.
pub fn check_form_definition(ty: &str, v: &serde_json::Value) -> AppResult<()> {
    if ty == "workflow-definition" {
        crate::workflow::parse(v)?;
    }
    if matches!(ty, "form-definition" | "workflow-action-form")
        && v.pointer("/properties/owner").is_some()
    {
        return Err(AppError::BadRequest(
            "a form cannot have a field with the key “owner”: every object has an owner already"
                .into(),
        ));
    }
    Ok(())
}

/// Replaces the content of a text or form object. Needs write on the object.
pub async fn set_content(
    db: &PgPool,
    who: &Actor,
    id: Uuid,
    value: serde_json::Value,
) -> AppResult<()> {
    need(&object_rights(db, who, id).await?, WRITE, "change this")?;
    refuse_run(db, id).await?;
    let kind: String = sqlx::query_scalar("select kind::text from objects where id = $1")
        .bind(id)
        .fetch_one(db)
        .await?;
    let q = match (kind.as_str(), &value) {
        ("text", serde_json::Value::String(t)) => {
            sqlx::query("update objects set text_content = $2, updated_at = now() where id = $1")
                .bind(id)
                .bind(t.clone())
        }
        ("text", _) => {
            return Err(AppError::BadRequest("text content must be a string".into()));
        }
        ("form", _) => {
            let ty: String = sqlx::query_scalar("select type from objects where id = $1")
                .bind(id)
                .fetch_one(db)
                .await?;
            check_form_definition(&ty, &value)?;
            let value = if ty == "form-data" {
                guard_technical_fields(db, who, id, value).await?
            } else {
                value
            };
            sqlx::query("update objects set form_data = $2, updated_at = now() where id = $1")
                .bind(id)
                .bind(value)
        }
        _ => {
            return Err(AppError::BadRequest(format!(
                "the content of a {kind} object cannot be replaced this way"
            )));
        }
    };
    let mut tx = db.begin().await?;
    crate::runs::lock_open_form(&mut tx, id).await?;
    q.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

/// The technical fields of a filled form. For a field `X`, at any level of
/// the form (sections, repeating sections and table rows too), the schema may
/// define next to it `X_visible` (X is shown only while it is true; workflows
/// set it) and `X_filled_by` (who last changed X). Saving the form cannot
/// change either, nor a hidden field; `X_filled_by` is written here, on every
/// change of X, with the name of who did it.
async fn guard_technical_fields(
    db: &PgPool,
    who: &Actor,
    id: Uuid,
    value: serde_json::Value,
) -> AppResult<serde_json::Value> {
    if !value.is_object() {
        return Err(AppError::BadRequest(
            "a filled form is a JSON object".into(),
        ));
    }
    let (old, schema): (Option<serde_json::Value>, Option<serde_json::Value>) = sqlx::query_as(
        "select o.form_data, d.form_data from objects o \
         left join objects d on d.id = o.form_schema where o.id = $1",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    let Some(schema) = schema else {
        return Ok(value);
    };
    let signature = who.signature(db).await?;
    let mut value = value;
    guard_level(&schema, old.as_ref(), &mut value, &signature);
    Ok(value)
}

/// [`guard_technical_fields`] for one object level: `schema` describes it,
/// `old` is its stored version (rows are matched by position), `new` is
/// changed in place.
pub fn guard_level(
    schema: &serde_json::Value,
    old: Option<&serde_json::Value>,
    new: &mut serde_json::Value,
    signature: &str,
) {
    use serde_json::Value;
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    let Value::Object(new) = new else { return };
    let old_obj = old.and_then(Value::as_object);
    let old_at = |k: &str| old_obj.and_then(|o| o.get(k)).cloned();
    let keep = |new: &mut serde_json::Map<String, Value>, k: &str| match old_at(k) {
        Some(v) => {
            new.insert(k.to_string(), v);
        }
        None => {
            new.remove(k);
        }
    };
    for (base, sub) in props {
        let vis = format!("{base}_visible");
        let by = format!("{base}_filled_by");
        if props.contains_key(&vis) {
            keep(new, &vis);
            if old_at(&vis) != Some(Value::Bool(true)) {
                // Hidden: its value stays as it was.
                keep(new, base);
            }
        }
        if props.contains_key(&by) {
            keep(new, &by);
            if new.get(base).cloned() != old_at(base) {
                new.insert(by, Value::String(signature.to_string()));
            }
        }
        // Deeper levels: a section, or the rows of a table or repeating section.
        let old_sub = old_obj.and_then(|o| o.get(base));
        match (sub.get("type").and_then(Value::as_str), new.get_mut(base)) {
            (Some("object"), Some(v)) => guard_level(sub, old_sub, v, signature),
            (Some("array"), Some(Value::Array(rows))) => {
                if let Some(items) = sub.get("items")
                    && items.get("type").and_then(Value::as_str) == Some("object")
                {
                    guard_rows(items, old_sub, rows, signature);
                }
            }
            _ => {}
        }
    }
}

/// The rows of a table or repeating section. Each row carries `_id`; a row is
/// matched with the stored row of the same id, wherever it moved. A row
/// without an id, or repeating an id already used in this save, is new and
/// gets a fresh id. Rows stored before ids existed are matched by position.
fn guard_rows(
    items: &serde_json::Value,
    old: Option<&serde_json::Value>,
    rows: &mut [serde_json::Value],
    signature: &str,
) {
    use serde_json::Value;
    let old_rows: &[Value] = old.and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let id_of = |r: &Value| r.get("_id").and_then(Value::as_str).map(str::to_string);
    let mut seen = std::collections::HashSet::new();
    for (i, row) in rows.iter_mut().enumerate() {
        let Value::Object(obj) = row else { continue };
        let id = id_of(&Value::Object(obj.clone())).filter(|id| seen.insert(id.clone()));
        let old_row = match &id {
            Some(id) => old_rows.iter().find(|r| id_of(r).as_deref() == Some(id)),
            // Stored before rows had ids: the row in the same place.
            None => old_rows.get(i).filter(|r| id_of(r).is_none()),
        };
        let id = id.unwrap_or_else(|| {
            let id = Uuid::new_v4().to_string();
            seen.insert(id.clone());
            id
        });
        obj.insert("_id".into(), Value::String(id));
        guard_level(items, old_row, row, signature);
    }
}

/// Shows or hides a field of a filled form: sets its `X_visible`. `field` is
/// a dotted path: `approved`, `supplier.vat`, or `items.0.price` for a row,
/// which may also be named by its id: `items.<_id>.price`.
/// Needs write on the form: scripts of workflows do this for their user.
pub async fn set_field_visible(
    db: &PgPool,
    who: &Actor,
    id: Uuid,
    field: &str,
    visible: bool,
) -> AppResult<()> {
    use serde_json::Value;
    need(&object_rights(db, who, id).await?, WRITE, "change this")?;
    let row: Option<(Option<Value>, Option<Value>)> = sqlx::query_as(
        "select o.form_data, d.form_data from objects o \
         left join objects d on d.id = o.form_schema where o.id = $1 and o.type = 'form-data'",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some((Some(mut data), Some(schema))) = row else {
        return Err(AppError::BadRequest(
            "this is not a filled form of a known form".into(),
        ));
    };
    let no = || AppError::BadRequest(format!("this filled form has no hideable field `{field}`"));
    let parts: Vec<&str> = field.split('.').collect();
    let (last, path) = parts.split_last().ok_or_else(no)?;
    // Walk schema and data together down to the level holding the field.
    let mut sch = &schema;
    let mut at = &mut data;
    for p in path {
        if let Ok(i) = p.parse::<usize>() {
            sch = sch.get("items").ok_or_else(no)?;
            at = at.get_mut(i).ok_or_else(no)?;
        } else if sch.get("type").and_then(Value::as_str) == Some("array") {
            // A row by its id.
            sch = sch.get("items").ok_or_else(no)?;
            at = at
                .as_array_mut()
                .and_then(|rows| {
                    rows.iter_mut()
                        .find(|r| r.get("_id").and_then(Value::as_str) == Some(*p))
                })
                .ok_or_else(no)?;
        } else {
            sch = sch
                .get("properties")
                .and_then(|x| x.get(*p))
                .ok_or_else(no)?;
            let o = at.as_object_mut().ok_or_else(no)?;
            at = o
                .entry(p.to_string())
                .or_insert_with(|| Value::Object(Default::default()));
        }
    }
    let vis = format!("{last}_visible");
    sch.get("properties")
        .and_then(|x| x.get(&vis))
        .ok_or_else(no)?;
    at.as_object_mut()
        .ok_or_else(no)?
        .insert(vis, Value::Bool(visible));
    let mut tx = db.begin().await?;
    crate::runs::lock_open_form(&mut tx, id).await?;
    sqlx::query("update objects set form_data = $2, updated_at = now() where id = $1")
        .bind(id)
        .bind(data)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Places an existing object into a node. The name defaults to the object's.
/// Needs write on the node and read on the object.
pub async fn link_object(
    db: &PgPool,
    who: &Actor,
    node_id: Uuid,
    object_id: Uuid,
    name: Option<&str>,
) -> AppResult<Leaf> {
    let n = node(db, who, node_id).await?;
    need(&n.rights, WRITE, "put things into this folder")?;
    object_rights(db, who, object_id).await?;
    let name = match name {
        Some(n) => clean_name(n)?,
        None => {
            sqlx::query_scalar("select name from objects where id = $1")
                .bind(object_id)
                .fetch_one(db)
                .await?
        }
    };
    let id: Uuid = sqlx::query_scalar(
        "insert into leaves (node_id, object_id, name, acl_id) values ($1, $2, $3, $4) returning id",
    )
    .bind(node_id)
    .bind(object_id)
    .bind(&name)
    .bind(n.acl_id)
    .fetch_one(db)
    .await?;
    leaf(db, who, id).await
}

/// Renames a leaf. Needs write on the leaf; the object is not renamed.
pub async fn rename_leaf(db: &PgPool, who: &Actor, id: Uuid, name: &str) -> AppResult<Leaf> {
    let name = clean_name(name)?;
    need(&leaf(db, who, id).await?.rights, WRITE, "rename this item")?;
    sqlx::query("update leaves set name = $2 where id = $1")
        .bind(id)
        .bind(&name)
        .execute(db)
        .await?;
    leaf(db, who, id).await
}

/// Removes a leaf from its node. An object with no other place goes into the
/// Trash. Needs delete on the leaf and write on the node.
pub async fn delete_leaf(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let l = leaf_checks(db, who, &[id]).await?.remove(0);
    need(&l.rights, DELETE, &format!("remove “{}”", l.name))?;
    need(&l.node_rights, WRITE, "remove items from this folder")?;
    let mut tx = db.begin().await?;
    let gone: Vec<crate::trash::Gone> =
        sqlx::query_as("delete from leaves where id = $1 returning object_id, name, node_id")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    crate::trash::collect(&mut tx, who, gone).await?;
    tx.commit().await?;
    Ok(())
}

/// Creates an object and places it into a node, in one transaction. Needs
/// write on the node; the object and its leaf both get the node's ACL.
pub async fn add_object(
    db: &PgPool,
    who: &Actor,
    node_id: Uuid,
    object_type: &str,
    name: &str,
    content: Content,
) -> AppResult<Leaf> {
    add_object_with_id(db, who, node_id, object_type, name, content, None).await
}

/// The same, with the object's id given; the sample data uses it, so that its
/// definitions have the same ids in every database.
pub async fn add_object_with_id(
    db: &PgPool,
    who: &Actor,
    node_id: Uuid,
    object_type: &str,
    name: &str,
    content: Content,
    id: Option<Uuid>,
) -> AppResult<Leaf> {
    let name = clean_name(name)?;
    let n = node(db, who, node_id).await?;
    need(&n.rights, WRITE, "put things into this folder")?;
    crate::types::need_type(db, object_type).await?;
    refuse_bare_run(object_type)?;
    let mut aces = None;
    if let Content::Group(members) = content {
        crate::groups::need_admin_for_role(who, object_type)?;
        let mut tx = db.begin().await?;
        let (object_id, principal_id) =
            crate::groups::insert_group(&mut tx, object_type, &name, n.acl_id, who.user_id).await?;
        crate::groups::write_members(&mut tx, principal_id, &members).await?;
        let leaf_id: Uuid = sqlx::query_scalar(
            "insert into leaves (node_id, object_id, name, acl_id) values ($1, $2, $3, $4) returning id",
        )
        .bind(node_id)
        .bind(object_id)
        .bind(&name)
        .bind(n.acl_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        return leaf(db, who, leaf_id).await;
    }
    let (kind, content_type, bytes, text, form) = match content {
        Content::Text(t) => (
            "text",
            Some("text/plain; charset=utf-8".to_string()),
            None,
            Some(t),
            None,
        ),
        Content::Form(v) => (
            {
                check_form_definition(object_type, &v)?;
                "form"
            },
            Some("application/json".to_string()),
            None,
            None,
            Some(v),
        ),
        Content::File {
            content_type,
            bytes,
        } => ("file", content_type, Some(bytes), None, None),
        Content::Acl(a) => {
            aces = Some(access::clean_aces(&a)?);
            ("acl", None, None, None, None)
        }
        Content::Group(_) => unreachable!("handled above"),
    };
    if (kind == "acl") != (object_type == "acl") {
        return Err(AppError::BadRequest(
            "access policies are made with kind \"acl\" and type \"acl\"".into(),
        ));
    }
    let mut tx = db.begin().await?;
    let object_id: Uuid = sqlx::query_scalar(
        "insert into objects (id, kind, type, name, owner_id, content_type, bytes, text_content, \
         form_data, acl_id) \
         values (coalesce($10, gen_random_uuid()), $1::object_kind, $2, $3, $4, $5, $6, $7, $8, $9) \
         returning id",
    )
    .bind(kind)
    .bind(object_type)
    .bind(&name)
    .bind(who.user_id)
    .bind(content_type)
    .bind(bytes)
    .bind(text)
    .bind(form)
    .bind(n.acl_id)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(aces) = aces {
        access::write_aces(&mut tx, object_id, &aces).await?;
    }
    let leaf_id: Uuid = sqlx::query_scalar(
        "insert into leaves (node_id, object_id, name, acl_id) values ($1, $2, $3, $4) returning id",
    )
    .bind(node_id)
    .bind(object_id)
    .bind(&name)
    .bind(n.acl_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    leaf(db, who, leaf_id).await
}

/// Every place, in every tree, where an object appears and the user may read
/// the leaf. Folders on the way the user may not read show as "…".
pub async fn placements(db: &PgPool, who: &Actor, object_id: Uuid) -> AppResult<Vec<Placement>> {
    Ok(sqlx::query_as(concat!(
        "with recursive up as ( \
             select l.id as leaf_id, n.id as node_id, n.parent_id, n.name, n.acl_id, n.tree_id, 0 as depth \
             from leaves l join nodes n on n.id = l.node_id where l.object_id = $1 and ",
        can!("l.acl_id", "read", "$2"),
        " union all \
             select up.leaf_id, p.id, p.parent_id, p.name, p.acl_id, up.tree_id, up.depth + 1 \
             from up join nodes p on p.id = up.parent_id \
         ), paths as ( \
             select leaf_id, tree_id, \
                    string_agg(case when ",
        can!("up.acl_id", "read", "$2"),
        " then name else '…' end, ' / ' order by depth desc) as path \
             from up group by leaf_id, tree_id \
         ) select l.id as leaf_id, l.name as leaf_name, l.node_id, p.tree_id, p.path \
           from paths p join leaves l on l.id = p.leaf_id order by p.path, l.name"
    ))
    .bind(object_id)
    .bind(who.p())
    .fetch_all(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::Target;
    use serde_json::json;

    async fn note(db: &PgPool, node: Uuid, name: &str) -> Leaf {
        add_object(
            db,
            &sys(),
            node,
            "note",
            name,
            Content::Text("hello".into()),
        )
        .await
        .unwrap()
    }

    fn sys() -> Actor {
        Actor::system()
    }

    fn is_conflict(r: AppResult<impl std::fmt::Debug>) -> bool {
        matches!(r, Err(AppError::Conflict(_)))
    }

    #[sqlx::test]
    async fn listing_sorts_by_name_and_counts(db: PgPool) {
        let t = create_tree(&db, &sys(), "Company").await.unwrap();
        let b = create_node(&db, &sys(), t.root_id, "beta").await.unwrap();
        create_node(&db, &sys(), t.root_id, "Alpha").await.unwrap();
        create_node(&db, &sys(), b.id, "inner").await.unwrap();
        note(&db, b.id, "x").await;
        note(&db, t.root_id, "readme").await;

        let l = listing(&db, &sys(), t.root_id, false).await.unwrap();
        let names: Vec<_> = l.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta"]);
        assert_eq!((l.nodes[1].child_count, l.nodes[1].leaf_count), (1, 1));
        assert_eq!(l.leaves.len(), 1);
        assert_eq!(l.path.len(), 1);

        let deep = leaves(&db, &sys(), t.root_id, true).await.unwrap();
        assert_eq!(deep.len(), 2);
        assert_eq!(deep[1].folder.as_deref(), Some("beta"));

        let p = path(&db, &sys(), b.id).await.unwrap();
        assert_eq!(
            p.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Company", "beta"]
        );
    }

    #[sqlx::test]
    async fn names_need_not_be_unique(db: PgPool) {
        let t = create_tree(&db, &sys(), "T").await.unwrap();
        create_node(&db, &sys(), t.root_id, "Same").await.unwrap();
        create_node(&db, &sys(), t.root_id, "Same").await.unwrap();
        note(&db, t.root_id, "same").await;
        note(&db, t.root_id, "same").await;
        let l = listing(&db, &sys(), t.root_id, false).await.unwrap();
        assert_eq!((l.nodes.len(), l.leaves.len()), (2, 2));
        assert!(matches!(
            create_node(&db, &sys(), t.root_id, "   ").await,
            Err(AppError::BadRequest(_))
        ));
    }

    #[sqlx::test]
    async fn cannot_move_a_folder_into_itself_or_below(db: PgPool) {
        let t = create_tree(&db, &sys(), "T").await.unwrap();
        let a = create_node(&db, &sys(), t.root_id, "a").await.unwrap();
        let b = create_node(&db, &sys(), a.id, "b").await.unwrap();
        let c = create_node(&db, &sys(), b.id, "c").await.unwrap();
        assert!(is_conflict(
            move_items(&db, &sys(), a.id, &[a.id], &[]).await
        ));
        assert!(is_conflict(
            move_items(&db, &sys(), c.id, &[a.id], &[]).await
        ));
        // Moving c up is fine.
        move_items(&db, &sys(), t.root_id, &[c.id], &[])
            .await
            .unwrap();
        assert_eq!(
            node(&db, &sys(), c.id).await.unwrap().parent_id,
            Some(t.root_id)
        );
        // The root cannot move.
        assert!(is_conflict(
            move_items(&db, &sys(), a.id, &[t.root_id], &[]).await
        ));
    }

    #[sqlx::test]
    async fn folders_stay_in_their_tree_but_leaves_can_travel(db: PgPool) {
        let t1 = create_tree(&db, &sys(), "One").await.unwrap();
        let t2 = create_tree(&db, &sys(), "Two").await.unwrap();
        let f = create_node(&db, &sys(), t1.root_id, "f").await.unwrap();
        let l = note(&db, f.id, "doc").await;
        assert!(is_conflict(
            move_items(&db, &sys(), t2.root_id, &[f.id], &[]).await
        ));
        move_items(&db, &sys(), t2.root_id, &[], &[l.id])
            .await
            .unwrap();
        assert_eq!(leaf(&db, &sys(), l.id).await.unwrap().node_id, t2.root_id);
    }

    #[sqlx::test]
    async fn a_failed_move_changes_nothing(db: PgPool) {
        let t = create_tree(&db, &sys(), "T").await.unwrap();
        let a = create_node(&db, &sys(), t.root_id, "a").await.unwrap();
        let b = create_node(&db, &sys(), t.root_id, "b").await.unwrap();
        let l = note(&db, t.root_id, "doc").await;
        // b moves fine, then a into its own child fails: nothing may change.
        let child = create_node(&db, &sys(), a.id, "child").await.unwrap();
        let r = move_items(&db, &sys(), child.id, &[b.id, a.id], &[l.id]).await;
        assert!(is_conflict(r));
        assert_eq!(
            node(&db, &sys(), b.id).await.unwrap().parent_id,
            Some(t.root_id)
        );
        assert_eq!(leaf(&db, &sys(), l.id).await.unwrap().node_id, t.root_id);
    }

    #[sqlx::test]
    async fn one_object_in_many_places(db: PgPool) {
        let t1 = create_tree(&db, &sys(), "Company").await.unwrap();
        let t2 = create_tree(&db, &sys(), "Customers").await.unwrap();
        let acme = create_node(&db, &sys(), t2.root_id, "ACME").await.unwrap();
        let l = note(&db, t1.root_id, "Offer").await;
        assert_eq!(link_leaves(&db, &sys(), acme.id, &[l.id]).await.unwrap(), 1);
        // Linking again into the same folder is skipped, moving there conflicts.
        assert_eq!(link_leaves(&db, &sys(), acme.id, &[l.id]).await.unwrap(), 0);
        assert!(is_conflict(
            move_items(&db, &sys(), acme.id, &[], &[l.id]).await
        ));

        let places = placements(&db, &sys(), l.object_id).await.unwrap();
        let paths: Vec<_> = places.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["Company", "Customers / ACME"]);
        assert_eq!(leaf(&db, &sys(), l.id).await.unwrap().link_count, 2);
    }

    #[sqlx::test]
    async fn deleting_removes_structure_but_keeps_objects(db: PgPool) {
        let t = create_tree(&db, &sys(), "T").await.unwrap();
        let a = create_node(&db, &sys(), t.root_id, "a").await.unwrap();
        let b = create_node(&db, &sys(), a.id, "b").await.unwrap();
        let l = note(&db, b.id, "doc").await;
        note(&db, a.id, "doc2").await;
        let s = stats(&db, &sys(), a.id).await.unwrap();
        assert_eq!((s.nodes, s.leaves), (1, 2));

        assert!(is_conflict(delete_node(&db, &sys(), t.root_id).await));
        delete_node(&db, &sys(), a.id).await.unwrap();
        assert!(matches!(
            node(&db, &sys(), b.id).await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            leaf(&db, &sys(), l.id).await,
            Err(AppError::NotFound(_))
        ));
        let objects: i64 = sqlx::query_scalar(
            "select count(*) from objects where kind not in ('acl', 'principal')",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(objects, 2);

        delete_tree(&db, &sys(), t.id).await.unwrap();
        let nodes: i64 = sqlx::query_scalar("select count(*) from nodes")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(nodes, 0);
    }

    // ---- access control, on the development sample data ----

    async fn seeded(db: &PgPool) {
        crate::dev::ensure_admin(db).await.unwrap();
        crate::dev::ensure_demo_users(db).await.unwrap();
        crate::dev::seed_trees(db).await.unwrap();
    }

    async fn as_user(db: &PgPool, name: &str) -> Actor {
        let id: Uuid = sqlx::query_scalar("select id from users where username = $1")
            .bind(name)
            .fetch_one(db)
            .await
            .unwrap();
        Actor::user(db, id).await.unwrap()
    }

    async fn tree_root(db: &PgPool, who: &Actor, name: &str) -> Uuid {
        list_trees(db, who)
            .await
            .unwrap()
            .into_iter()
            .find(|t| t.name == name)
            .unwrap()
            .root_id
    }

    fn names<T>(items: &[T], f: impl Fn(&T) -> &str) -> Vec<String> {
        items.iter().map(|i| f(i).to_string()).collect()
    }

    #[sqlx::test]
    async fn change_policy_goes_only_where_the_entry_allows(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let frank = as_user(&db, "frank").await;
        let paul = as_user(&db, "paul").await;
        let id = |name: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>("select id from objects where name = $1")
                    .bind(name)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let invoice = id("Invoice 2026-1042.txt").await;
        let (team, public, private, everyone) = (
            id("Finance team").await,
            id("Finance public").await,
            id("Finance private").await,
            id("Everyone reads").await,
        );

        // Under "Finance team", Finance may switch only to Finance's own
        // policies, in Access policies / Finance.
        let c = access::acl_choices(&db, &frank, Target::Object, invoice)
            .await
            .unwrap();
        assert!(c.limited);
        assert_eq!(c.current, team);
        let mut got: Vec<Uuid> = c.acls.iter().map(|a| a.id).collect();
        got.sort();
        let mut want = vec![team, public, private];
        want.sort();
        assert_eq!(got, want);
        assert!(matches!(
            access::set_acl(&db, &frank, Target::Object, invoice, everyone, false).await,
            Err(AppError::Forbidden(_))
        ));
        access::set_acl(&db, &frank, Target::Object, invoice, public, false)
            .await
            .unwrap();
        // Under "Finance public", Finance may switch to any policy.
        let c = access::acl_choices(&db, &frank, Target::Object, invoice)
            .await
            .unwrap();
        assert!(!c.limited);
        access::set_acl(&db, &frank, Target::Object, invoice, team, false)
            .await
            .unwrap();
        // Administrators may go anywhere; others have no change-policy here.
        assert!(
            !access::acl_choices(&db, &admin, Target::Object, invoice)
                .await
                .unwrap()
                .limited
        );
        assert!(
            access::acl_choices(&db, &paul, Target::Object, invoice)
                .await
                .is_err()
        );

        // A list is saved, shown with names, kept in the history, and
        // dropped from an entry without change-policy.
        let mut acl = access::acl(&db, &admin, team).await.unwrap();
        let fin = acl
            .aces
            .iter()
            .find(|a| a.principal_name.as_deref() == Some("Finance"))
            .unwrap();
        let folder = fin.policy_targets.clone().unwrap()[0];
        assert!(
            acl.targets
                .iter()
                .any(|t| t.id == folder && t.name == "Access policies / Finance")
        );
        for a in &mut acl.aces {
            if a.principal_name.as_deref() == Some("Finance") {
                a.policy_targets = Some(vec![public]);
            } else {
                a.policy_targets = Some(vec![private]);
            }
        }
        let saved = access::set_aces(&db, &admin, team, None, &acl.aces)
            .await
            .unwrap();
        for a in &saved.aces {
            let has_cp = a.rights.iter().any(|r| r == "change-policy");
            match a.principal_name.as_deref() {
                Some("Finance") => assert_eq!(a.policy_targets, Some(vec![public])),
                _ if has_cp => assert_eq!(a.policy_targets, Some(vec![private])),
                _ => assert_eq!(a.policy_targets, None),
            }
        }
        let kept: i64 = sqlx::query_scalar(
            "select count(*) from aces_history where acl_id = $1 and policy_targets = array[$2::uuid]",
        )
        .bind(team)
        .bind(folder)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(kept, 1);
        // An empty list, or one naming something that is no policy, is refused.
        let mut bad = saved.aces.clone();
        bad[0].rights.push("change-policy".into());
        bad[0].policy_targets = Some(vec![]);
        assert!(matches!(
            access::set_aces(&db, &admin, team, None, &bad).await,
            Err(AppError::BadRequest(_))
        ));
        bad[0].policy_targets = Some(vec![invoice]);
        assert!(matches!(
            access::set_aces(&db, &admin, team, None, &bad).await,
            Err(AppError::BadRequest(_))
        ));

        // The Approval authority holds Finance and Managers, so frank is in it.
        assert!(
            frank.p().unwrap().contains(
                &sqlx::query_scalar::<_, Uuid>(
                    "select id from principals where name = 'Approval authority'"
                )
                .fetch_one(&db)
                .await
                .unwrap()
            )
        );
    }

    #[sqlx::test]
    async fn users_see_only_what_they_may_read(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sophie = as_user(&db, "sophie").await;
        let mia = as_user(&db, "mia").await;

        let trees = list_trees(&db, &admin).await.unwrap();
        assert_eq!(
            names(&trees, |t| &t.name),
            ["Access policies", "Company", "Customers", "People"]
        );
        let trees = list_trees(&db, &sophie).await.unwrap();
        assert_eq!(
            names(&trees, |t| &t.name),
            ["Access policies", "Company", "Customers", "People"]
        );

        let company = tree_root(&db, &sophie, "Company").await;
        let l = listing(&db, &sophie, company, false).await.unwrap();
        assert_eq!(
            names(&l.nodes, |n| &n.name),
            [
                "AI briefs",
                "Forms",
                "Production",
                "Purchases",
                "Relation kinds",
                "Requests",
                "Sales",
                "Workflows"
            ]
        );
        assert_eq!(l.node.child_count, 8);
        let l = listing(&db, &mia, company, false).await.unwrap();
        assert_eq!(
            names(&l.nodes, |n| &n.name),
            [
                "AI briefs",
                "Finance",
                "Forms",
                "Production",
                "Purchases",
                "Relation kinds",
                "Requests",
                "Sales",
                "Workflows"
            ]
        );

        // HR is hidden from mia: asking for it by id is "not found".
        let all = listing(&db, &admin, company, false).await.unwrap();
        let hr = all.nodes.iter().find(|n| n.name == "HR").unwrap().id;
        assert!(matches!(
            listing(&db, &mia, hr, false).await,
            Err(AppError::NotFound(_))
        ));

        // A deep listing does not descend into folders the user may not read.
        let deep = leaves(&db, &sophie, company, true).await.unwrap();
        assert!(deep.iter().all(|l| l.name != "Invoice 2026-1042.txt"));
    }

    #[sqlx::test]
    async fn a_readable_leaf_can_hide_its_object(db: PgPool) {
        seeded(&db).await;
        let sophie = as_user(&db, "sophie").await;
        let frank = as_user(&db, "frank").await;
        let customers = tree_root(&db, &sophie, "Customers").await;
        let globex = children(&db, &sophie, customers)
            .await
            .unwrap()
            .into_iter()
            .find(|n| n.name == "Globex")
            .unwrap();
        let ls = leaves(&db, &sophie, globex.id, false).await.unwrap();
        let invoice = ls
            .iter()
            .find(|l| l.name == "Invoice 2026-1042.txt")
            .unwrap();
        assert!(!invoice.object_readable);
        assert_eq!((invoice.object_type.as_deref(), invoice.size), (None, None));
        assert!(matches!(
            object_rights(&db, &sophie, invoice.object_id).await,
            Err(AppError::NotFound(_))
        ));
        // Placements show only the leaves sophie can see.
        assert_eq!(
            placements(&db, &sophie, invoice.object_id)
                .await
                .unwrap()
                .len(),
            1
        );
        // frank reads the invoice but not the Customers tree.
        assert!(object_rights(&db, &frank, invoice.object_id).await.is_ok());
        assert_eq!(
            names(&list_trees(&db, &frank).await.unwrap(), |t| &t.name),
            ["Access policies", "Company", "People"]
        );
    }

    #[sqlx::test]
    async fn writing_and_deleting_need_their_rights(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sophie = as_user(&db, "sophie").await;
        let mia = as_user(&db, "mia").await;
        let company = tree_root(&db, &sophie, "Company").await;
        let forbidden = |r: AppResult<_>| matches!(r, Err(AppError::Forbidden(_)));

        // Everyone reads the root, only Administrators write it.
        assert!(forbidden(
            create_node(&db, &sophie, company, "Mine").await.map(|_| ())
        ));
        let readme = leaves(&db, &sophie, company, false)
            .await
            .unwrap()
            .remove(0);
        assert!(forbidden(
            rename_leaf(&db, &sophie, readme.id, "x").await.map(|_| ())
        ));
        assert!(forbidden(delete_leaf(&db, &sophie, readme.id).await));
        assert!(forbidden(
            create_tree(&db, &sophie, "Sophie's").await.map(|_| ())
        ));

        // sophie owns Sales; mia (Managers) only reads it.
        let sales = children(&db, &sophie, company)
            .await
            .unwrap()
            .into_iter()
            .find(|n| n.name == "Sales")
            .unwrap();
        let mine = create_node(&db, &sophie, sales.id, "Leads").await.unwrap();
        assert_eq!(mine.acl_name, "Sales team");
        assert!(forbidden(
            create_node(&db, &mia, sales.id, "x").await.map(|_| ())
        ));

        // Something inside sophie may not delete blocks deleting the folder.
        let locked = create_node(&db, &admin, mine.id, "Locked").await.unwrap();
        access::set_acl(
            &db,
            &admin,
            access::Target::Node,
            locked.id,
            access::SYSTEM_ACL,
            false,
        )
        .await
        .unwrap();
        assert_eq!(stats(&db, &sophie, mine.id).await.unwrap().undeletable, 1);
        assert!(forbidden(delete_node(&db, &sophie, mine.id).await));
        delete_node(&db, &admin, locked.id).await.unwrap();
        delete_node(&db, &sophie, mine.id).await.unwrap();

        // Moving out of Sales into the read-only root is refused.
        let offers = children(&db, &sophie, sales.id).await.unwrap().remove(1);
        assert!(forbidden(
            move_items(&db, &sophie, company, &[offers.id], &[]).await
        ));
    }

    #[sqlx::test]
    async fn access_policies_guard_themselves(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sophie = as_user(&db, "sophie").await;
        // "Everyone reads" controls every policy, itself included: removing
        // Administrators from it would lock admin out.
        let everyone_reads: Uuid = sqlx::query_scalar(
            "select id from objects where kind = 'acl' and name = 'Everyone reads'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let r = access::set_aces(
            &db,
            &admin,
            everyone_reads,
            None,
            &[Ace {
                principal_id: access::EVERYONE,
                principal_kind: None,
                principal_name: None,
                rights: vec!["read".into()],
                policy_targets: None,
            }],
        )
        .await;
        assert!(matches!(r, Err(AppError::Conflict(_))));
        // In the sample data everyone reads the policies, to choose from them.
        assert_eq!(access::list_acls(&db, &sophie).await.unwrap().len(), 18);
        assert_eq!(access::list_acls(&db, &admin).await.unwrap().len(), 18);
        // Only an ACL can control something.
        let company = tree_root(&db, &admin, "Company").await;
        let readme = leaves(&db, &admin, company, false).await.unwrap().remove(0);
        let r = sqlx::query("update nodes set acl_id = $1 where id = $2")
            .bind(readme.object_id)
            .bind(company)
            .execute(&db)
            .await;
        assert!(matches!(
            AppError::from(r.unwrap_err()),
            AppError::BadRequest(_)
        ));
    }

    #[sqlx::test]
    async fn changing_a_policy_needs_change_policy(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sophie = as_user(&db, "sophie").await;
        let company = tree_root(&db, &sophie, "Company").await;
        let sales = children(&db, &sophie, company)
            .await
            .unwrap()
            .into_iter()
            .find(|n| n.name == "Sales")
            .unwrap();
        // sophie writes in Sales but may not change its policy.
        assert!(has(&sales.rights, WRITE) && !has(&sales.rights, access::CHANGE_POLICY));
        let r = access::set_acl(
            &db,
            &sophie,
            access::Target::Node,
            sales.id,
            sales.acl_id,
            false,
        )
        .await;
        assert!(matches!(r, Err(AppError::Forbidden(_))));
        access::set_acl(
            &db,
            &admin,
            access::Target::Node,
            sales.id,
            sales.acl_id,
            false,
        )
        .await
        .unwrap();
    }

    #[sqlx::test]
    async fn custom_actions_are_granted_and_checked(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let mia = as_user(&db, "mia").await;
        let sophie = as_user(&db, "sophie").await;
        let company = tree_root(&db, &mia, "Company").await;
        let finance = children(&db, &mia, company)
            .await
            .unwrap()
            .into_iter()
            .find(|n| n.name == "Finance")
            .unwrap();
        // The seed grants Managers "approve" in the Finance team policy.
        assert!(has(&finance.rights, "approve"));

        let new = |name: &str| access::ActionIn {
            name: Some(name.into()),
            title: "Sign".into(),
            description: String::new(),
        };
        assert!(matches!(
            access::create_action(&db, &sophie, &new("sign")).await,
            Err(AppError::Forbidden(_))
        ));
        access::create_action(&db, &admin, &new("sign"))
            .await
            .unwrap();
        assert!(matches!(
            access::create_action(&db, &admin, &new("Bad Name")).await,
            Err(AppError::BadRequest(_))
        ));
        // Built-ins stay.
        assert!(matches!(
            access::delete_action(&db, &admin, "read").await,
            Err(AppError::Conflict(_))
        ));
        // An unknown action cannot be granted.
        let ace = |r: &str| Ace {
            principal_id: access::EVERYONE,
            principal_kind: None,
            principal_name: None,
            rights: vec![r.into()],
            policy_targets: None,
        };
        let mut aces = access::acl(&db, &admin, finance.acl_id).await.unwrap().aces;
        aces.push(ace("nonsense"));
        assert!(matches!(
            access::set_aces(&db, &admin, finance.acl_id, None, &aces).await,
            Err(AppError::BadRequest(_))
        ));
        // Removing an action removes its grants.
        access::delete_action(&db, &admin, "approve").await.unwrap();
        let finance = node(&db, &mia, finance.id).await.unwrap();
        assert!(!has(&finance.rights, "approve"));
    }

    #[sqlx::test]
    async fn groups_live_in_trees_and_change_rights(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sophie = as_user(&db, "sophie").await;
        let people = tree_root(&db, &sophie, "People").await;
        let groups_node = children(&db, &sophie, people).await.unwrap().remove(0);
        let ls = leaves(&db, &sophie, groups_node.id, false).await.unwrap();
        assert_eq!(
            names(&ls, |l| &l.name),
            [
                "Administrators",
                "Approval authority",
                "Everyone",
                "Finance",
                "Managers",
                "Production",
                "Sales"
            ]
        );

        // sophie can see Finance's members but not change them.
        let fin = ls.iter().find(|l| l.name == "Finance").unwrap().object_id;
        let g = crate::groups::group(&db, &sophie, fin).await.unwrap();
        assert_eq!(
            names(&g.members, |p| &p.name),
            ["fmungo", "francis", "frank"]
        );
        let sophie_id = sophie.user_id.unwrap();
        assert!(matches!(
            crate::groups::update_group(&db, &sophie, fin, None, Some(&[sophie_id])).await,
            Err(AppError::Forbidden(_))
        ));
        // Once admin adds her, she reads Finance in Company.
        let mut members: Vec<Uuid> = g.members.iter().map(|m| m.id).collect();
        members.push(sophie_id);
        crate::groups::update_group(&db, &admin, fin, None, Some(&members))
            .await
            .unwrap();
        let sophie = as_user(&db, "sophie").await;
        let company = tree_root(&db, &sophie, "Company").await;
        let l = listing(&db, &sophie, company, false).await.unwrap();
        assert!(l.nodes.iter().any(|n| n.name == "Finance"));

        // A new group made in a folder; deleting it removes its leaf.
        let auditors = add_object(
            &db,
            &admin,
            groups_node.id,
            "group",
            "Auditors",
            Content::Group(vec![sophie_id]),
        )
        .await
        .unwrap();
        assert!(matches!(
            add_object(
                &db,
                &admin,
                groups_node.id,
                "group",
                "Auditors",
                Content::Group(vec![])
            )
            .await,
            Err(AppError::Conflict(_))
        ));
        crate::groups::delete_group(&db, &admin, auditors.object_id)
            .await
            .unwrap();
        assert!(matches!(
            leaf(&db, &admin, auditors.id).await,
            Err(AppError::NotFound(_))
        ));

        // Built-ins stay, and Administrators is never left empty.
        let adm = ls
            .iter()
            .find(|l| l.name == "Administrators")
            .unwrap()
            .object_id;
        assert!(matches!(
            crate::groups::delete_group(&db, &admin, adm).await,
            Err(AppError::Conflict(_))
        ));
        assert!(matches!(
            crate::groups::update_group(&db, &admin, adm, None, Some(&[])).await,
            Err(AppError::Conflict(_))
        ));
    }

    #[sqlx::test]
    async fn object_types_list_their_actions(db: PgPool) {
        use crate::types::{self, TypeIn};
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let named = |name: &str| access::ActionIn {
            name: Some(name.into()),
            title: "Submit".into(),
            description: String::new(),
        };
        let a = access::create_action(&db, &admin, &named("submit_vacation_request"))
            .await
            .unwrap();
        assert_eq!(a.name, "submit_vacation_request");
        assert!(
            access::create_action(&db, &admin, &named("_x"))
                .await
                .is_err()
        );
        let sophie = as_user(&db, "sophie").await;
        let t = types::object_type(&db, "form-data").await.unwrap();
        assert!(t.builtin);
        assert_eq!(t.actions, ["approve"]);
        let input = |name: &str, actions: &[&str]| TypeIn {
            name: Some(name.into()),
            title: Some("Invoice".into()),
            description: None,
            actions: Some(actions.iter().map(|a| a.to_string()).collect()),
            openers: None,
        };

        // Only who may manage actions may manage types.
        assert!(matches!(
            types::create_type(&db, &sophie, &input("invoice", &[])).await,
            Err(AppError::Forbidden(_))
        ));
        // Built-in actions apply to every type and are not listed.
        assert!(matches!(
            types::create_type(&db, &admin, &input("invoice", &["read"])).await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            types::create_type(&db, &admin, &input("invoice", &["nonsense"])).await,
            Err(AppError::BadRequest(_))
        ));
        let t = types::create_type(&db, &admin, &input("invoice", &["approve"]))
            .await
            .unwrap();
        assert_eq!((t.title.as_str(), t.actions.len()), ("Invoice", 1));

        // Objects need a defined type.
        let root = tree_root(&db, &admin, "Company").await;
        let bill = || Content::Form(serde_json::json!({}));
        assert!(matches!(
            add_object(&db, &admin, root, "nosuch", "Bill", bill()).await,
            Err(AppError::BadRequest(_))
        ));
        add_object(&db, &admin, root, "invoice", "Bill", bill())
            .await
            .unwrap();

        // A type in use stays; a built-in one always stays, but its actions change.
        assert!(matches!(
            types::delete_type(&db, &admin, "invoice").await,
            Err(AppError::Conflict(_))
        ));
        assert!(matches!(
            types::delete_type(&db, &admin, "note").await,
            Err(AppError::Conflict(_))
        ));
        let note = TypeIn {
            name: None,
            title: Some("Renamed".into()),
            description: None,
            actions: Some(vec!["approve".into()]),
            openers: Some(vec![types::Opener {
                title: "Read aloud".into(),
                mode: "read".into(),
                handler: "text-view".into(),
            }]),
        };
        let t = types::update_type(&db, &admin, "note", &note)
            .await
            .unwrap();
        assert_eq!((t.title.as_str(), t.actions.len()), ("Note", 1));
        assert_eq!(t.openers.0.len(), 1);
        assert_eq!(
            types::object_type(&db, "form-definition")
                .await
                .unwrap()
                .openers
                .0[0]
                .handler,
            "form-designer"
        );
        // Removing an action takes it off every type.
        access::delete_action(&db, &admin, "approve").await.unwrap();
        assert!(
            types::object_type(&db, "note")
                .await
                .unwrap()
                .actions
                .is_empty()
        );
    }

    #[sqlx::test]
    async fn content_is_replaced_with_write(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let mia = as_user(&db, "mia").await;
        let root = tree_root(&db, &admin, "Company").await;
        let n = note(&db, root, "Memo").await;
        let f = add_object(
            &db,
            &admin,
            root,
            "form-data",
            "Data",
            Content::Form(serde_json::json!({})),
        )
        .await
        .unwrap();
        // mia reads Company but may not write the note.
        assert!(matches!(
            set_content(&db, &mia, n.object_id, "x".into()).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(
            set_content(&db, &admin, n.object_id, serde_json::json!({})).await,
            Err(AppError::BadRequest(_))
        ));
        set_content(&db, &admin, n.object_id, "new text".into())
            .await
            .unwrap();
        set_content(&db, &admin, f.object_id, serde_json::json!({"a": 1}))
            .await
            .unwrap();
        let (t, j): (Option<String>, Option<serde_json::Value>) = sqlx::query_as(
            "select (select text_content from objects where id = $1), \
                    (select form_data from objects where id = $2)",
        )
        .bind(n.object_id)
        .bind(f.object_id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(
            (t.as_deref(), j),
            (Some("new text"), Some(serde_json::json!({"a": 1})))
        );
    }

    #[sqlx::test]
    async fn group_users_follow_nesting(db: PgPool) {
        seeded(&db).await;
        let names = |v: Vec<access::Principal>| v.into_iter().map(|p| p.name).collect::<Vec<_>>();
        let id = |n: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>("select id from principals where name = $1")
                    .bind(n)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let (sales, finance) = (id("Sales").await, id("Finance").await);
        assert_eq!(
            names(access::group_users(&db, sales).await.unwrap()),
            ["sally", "saul", "smaug", "sophie"]
        );
        // Sales inside Finance: Finance now offers Sales as well.
        access::add_member(&db, finance, sales).await.unwrap();
        assert_eq!(
            names(access::group_users(&db, finance).await.unwrap()),
            [
                "fmungo", "francis", "frank", "sally", "saul", "smaug", "sophie"
            ]
        );
        let all = names(access::group_users(&db, access::EVERYONE).await.unwrap());
        assert_eq!(all.len(), 15);
        assert_eq!(all[0], "admin");
        let sophie = id("sophie").await;
        assert!(matches!(
            access::group_users(&db, sophie).await,
            Err(AppError::BadRequest(_))
        ));
    }

    #[sqlx::test]
    async fn filled_forms_know_their_form(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sophie = as_user(&db, "sophie").await;
        let defs = objects_of_type(&db, &sophie, "form-definition")
            .await
            .unwrap();
        assert!(defs.len() > 40, "the sample forms are listed");
        let offer = defs.iter().find(|d| d.name == "Offer").unwrap().id;
        assert_eq!(
            defs.iter()
                .find(|d| d.name == "Leave request")
                .unwrap()
                .folder
                .as_deref(),
            Some("Human resources")
        );

        // The seeded offers fill in Offer; their form is served with them.
        let company = tree_root(&db, &sophie, "Company").await;
        let ls = leaves(&db, &sophie, company, true).await.unwrap();
        let acme = ls.iter().find(|l| l.name == "Offer ACME 2026-114").unwrap();
        assert_eq!(acme.form_schema, Some(offer));
        let form = form_of(&db, &sophie, acme.object_id).await.unwrap();
        assert_eq!(form["title"], "Offer");

        // Only form data fills in a form, and only a form definition is one.
        let root = tree_root(&db, &admin, "Company").await;
        let n = note(&db, root, "Memo").await;
        assert!(matches!(
            set_form_schema(&db, &admin, n.object_id, offer).await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            set_form_schema(&db, &admin, acme.object_id, n.object_id).await,
            Err(AppError::BadRequest(_))
        ));
        let f = add_object(
            &db,
            &admin,
            root,
            "form-data",
            "Loose",
            Content::Form(serde_json::json!({})),
        )
        .await
        .unwrap();
        assert!(matches!(
            form_of(&db, &admin, f.object_id).await,
            Err(AppError::NotFound(_))
        ));
        // A definition someone cannot read is refused as if it did not exist.
        assert!(matches!(
            set_form_schema(&db, &sophie, acme.object_id, f.object_id).await,
            Err(AppError::BadRequest(_))
        ));
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn hidden_and_tracked_fields(db: PgPool) {
        use serde_json::json;
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let root = tree_root(&db, &admin, "Company").await;
        let def = add_object(
            &db,
            &admin,
            root,
            "form-definition",
            "Approval",
            Content::Form(json!({"type": "object", "properties": {
                "amount": {"type": "number"},
                "amount_filled_by": {"type": "string"},
                "approved": {"type": "boolean"},
                "approved_visible": {"type": "boolean"},
                "approved_filled_by": {"type": "string"}
            }})),
        )
        .await
        .unwrap();
        let data = add_object(
            &db,
            &admin,
            root,
            "form-data",
            "Request 1",
            Content::Form(json!({})),
        )
        .await
        .unwrap();
        set_form_schema(&db, &admin, data.object_id, def.object_id)
            .await
            .unwrap();
        let read = || async {
            sqlx::query_scalar::<_, serde_json::Value>(
                "select form_data from objects where id = $1",
            )
            .bind(data.object_id)
            .fetch_one(&db)
            .await
            .unwrap()
        };
        // Hidden: approving, showing it and signing by hand are all ignored.
        set_content(
            &db,
            &admin,
            data.object_id,
            json!({
                "amount": 10, "approved": true, "approved_visible": true,
                "amount_filled_by": "somebody else"
            }),
        )
        .await
        .unwrap();
        let v = read().await;
        assert_eq!(v["amount"], 10);
        assert_eq!(v["amount_filled_by"], "admin");
        assert!(v.get("approved").is_none());
        assert!(v.get("approved_visible").is_none());
        // The workflow (here admin) shows it; then it can be changed, and is signed.
        set_field_visible(&db, &admin, data.object_id, "approved", true)
            .await
            .unwrap();
        let mut as_sophie = as_user(&db, "sophie").await;
        as_sophie.on_behalf_of = Some("admin".into());
        set_content(
            &db,
            &admin,
            data.object_id,
            json!({"amount": 10, "approved": true}),
        )
        .await
        .unwrap();
        let v = read().await;
        assert_eq!(v["approved"], true);
        assert_eq!(v["approved_visible"], true);
        assert_eq!(v["approved_filled_by"], "admin");
        assert_eq!(v["amount_filled_by"], "admin");
        assert!(matches!(
            set_field_visible(
                &db,
                &as_user(&db, "sophie").await,
                data.object_id,
                "approved",
                false
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
        assert_eq!(as_sophie.signature(&db).await.unwrap(), "admin/sophie");

        // In table rows: each row has its own visibility and signature.
        let def2 = add_object(
            &db,
            &admin,
            root,
            "form-definition",
            "Order",
            Content::Form(json!({
            "type": "object", "properties": {"items": {"type": "array", "items": {
                "type": "object", "properties": {
                    "price": {"type": "number"},
                    "price_visible": {"type": "boolean"},
                    "price_filled_by": {"type": "string"}
                }}}}})),
        )
        .await
        .unwrap();
        let d2 = add_object(
            &db,
            &admin,
            root,
            "form-data",
            "Order 1",
            Content::Form(json!({})),
        )
        .await
        .unwrap();
        set_form_schema(&db, &admin, d2.object_id, def2.object_id)
            .await
            .unwrap();
        let rows = json!({"items": [{"price": 1}, {"price": 2}]});
        set_content(&db, &admin, d2.object_id, rows.clone())
            .await
            .unwrap();
        set_field_visible(&db, &admin, d2.object_id, "items.1.price", true)
            .await
            .unwrap();
        // Saved again as the page does: the rows come back with their ids.
        let mut stored: serde_json::Value =
            sqlx::query_scalar("select form_data from objects where id = $1")
                .bind(d2.object_id)
                .fetch_one(&db)
                .await
                .unwrap();
        stored["items"][0]["price"] = json!(1);
        stored["items"][1]["price"] = json!(2);
        set_content(&db, &admin, d2.object_id, stored)
            .await
            .unwrap();
        let v: serde_json::Value =
            sqlx::query_scalar("select form_data from objects where id = $1")
                .bind(d2.object_id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(v["items"][0].get("price").is_none());
        assert_eq!(v["items"][1]["price"], 2);
        assert_eq!(v["items"][1]["price_filled_by"], "admin");
        assert!(
            set_field_visible(&db, &admin, d2.object_id, "items.0.nope", true)
                .await
                .is_err()
        );
    }

    #[sqlx::test]
    async fn folders_limit_types(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sally = as_user(&db, "sally").await;
        let root = tree_root(&db, &admin, "Company").await;
        let sales: Uuid =
            sqlx::query_scalar("select id from nodes where name = 'Sales' and parent_id = $1")
                .bind(root)
                .fetch_one(&db)
                .await
                .unwrap();
        let only = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // sally may write in Sales, but not change its policy.
        assert!(matches!(
            set_types(&db, &sally, sales, &only(&["note"]), true, false).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(
            set_types(&db, &admin, sales, &only(&["nope"]), true, false)
                .await
                .is_err()
        );
        let text = || Content::Text("x".into());
        let old = add_object(&db, &sally, sales, "note", "Old", text())
            .await
            .unwrap();
        set_types(
            &db,
            &admin,
            sales,
            &only(&["markdown-note", "file"]),
            true,
            false,
        )
        .await
        .unwrap();
        let n = node(&db, &sally, sales).await.unwrap();
        assert_eq!((n.types.len(), n.types_only), (2, true));

        // Making, linking, copying, moving and retyping all obey the list.
        let refused = |r: AppResult<Leaf>| match r {
            Err(AppError::Conflict(m)) => assert!(m.contains("Markdown note, File"), "{m}"),
            r => panic!("{:?}", r.map(|l| l.name)),
        };
        refused(add_object(&db, &sally, sales, "note", "New", text()).await);
        refused(duplicate(&db, &sally, old.id).await);
        let other = note(&db, root, "Other").await;
        refused(link_object(&db, &admin, sales, other.object_id, None).await);
        assert!(
            move_items(&db, &admin, sales, &[], &[other.id])
                .await
                .is_err()
        );
        let md = add_object(&db, &sally, sales, "markdown-note", "M", text())
            .await
            .unwrap();
        assert!(matches!(
            set_type(&db, &sally, md.object_id, "note").await,
            Err(AppError::Conflict(_))
        ));
        // The old note stays, and may become what the folder takes.
        set_type(&db, &sally, old.object_id, "markdown-note")
            .await
            .unwrap();

        // A new folder inside starts the same; other folders are not affected.
        let sub = create_node(&db, &sally, sales, "Sub").await.unwrap();
        assert!(sub.types_only);
        assert!(!node(&db, &admin, root).await.unwrap().types_only);
        // An order alone limits nothing.
        set_types(&db, &admin, sales, &only(&["file"]), false, true)
            .await
            .unwrap();
        assert!(!node(&db, &admin, sub.id).await.unwrap().types_only);
        add_object(&db, &sally, sales, "note", "New", text())
            .await
            .unwrap();
    }

    /// A run of the seeded purchase approval, made by sally.
    /// The sample's "Purchase approval", as the user may start it.
    async fn purchase_workflow(db: &PgPool, who: &Actor) -> Uuid {
        crate::runs::startable(db, who)
            .await
            .unwrap()
            .into_iter()
            .find(|w| w.name == "Purchase approval")
            .unwrap()
            .id
    }

    async fn purchase(db: &PgPool) -> (Uuid, Uuid) {
        let sally = as_user(db, "sally").await;
        let folder: Uuid = sqlx::query_scalar("select id from nodes where name = 'Purchases'")
            .fetch_one(db)
            .await
            .unwrap();
        let wf = purchase_workflow(db, &sally).await;
        let l = crate::runs::start(db, &sally, folder, wf, "A lamp")
            .await
            .unwrap();
        let v = crate::runs::view(db, &sally, l.object_id).await.unwrap();
        (l.object_id, v.main_form)
    }

    #[sqlx::test]
    async fn a_run_goes_through_its_workflow(db: PgPool) {
        use crate::runs::{attach, detach, step, view};
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sally = as_user(&db, "sally").await;
        let peter = as_user(&db, "peter").await;
        let smaug = as_user(&db, "smaug").await;
        let smaug_id = smaug.user_id.unwrap();
        let (run, form) = purchase(&db).await;

        // It starts at step 0 with its own main form, next to it.
        let v = view(&db, &sally, run).await.unwrap();
        assert_eq!((v.state.as_str(), v.step, v.finished), ("draft", 0, false));
        assert_eq!((v.steps.len(), v.steps[0].by_name.as_str()), (1, "sally"));
        assert_eq!(v.owner.as_deref(), Some("sally"));
        set_content(&db, &sally, form, json!({ "amount": 20 }))
            .await
            .unwrap();

        // A run is not data, and is not copied; its form keeps its form.
        assert!(set_content(&db, &admin, run, json!({})).await.is_err());
        assert!(set_type(&db, &admin, run, "form-data").await.is_err());
        assert!(set_type(&db, &admin, form, "note").await.is_err());
        let purchases = placements(&db, &sally, run).await.unwrap()[0].node_id;
        let e = add_object(
            &db,
            &admin,
            purchases,
            "workflow-instance",
            "x",
            Content::Form(json!({})),
        );
        assert!(matches!(e.await, Err(AppError::BadRequest(_))));

        // Submitting hands it to a manager the user picks.
        let submit = &v.actions[0];
        assert!(submit.allowed && submit.group.as_deref() == Some("Approval authority"));
        assert!(submit.candidates.iter().any(|c| c.id == smaug_id));
        assert!(step(&db, &sally, run, "submit", None, None).await.is_err());
        assert!(
            step(&db, &sally, run, "submit", None, peter.user_id)
                .await
                .is_err()
        );
        assert!(step(&db, &sally, run, "approve", None, None).await.is_err());
        step(&db, &sally, run, "submit", None, Some(smaug_id))
            .await
            .unwrap();
        let v = view(&db, &smaug, run).await.unwrap();
        assert_eq!(
            (v.state.as_str(), v.step, v.offered_to_me),
            ("waiting", 1, true)
        );
        assert_eq!(crate::owners::inbox(&db, &smaug).await.unwrap().len(), 2);

        // sally sees the actions, but may not approve.
        let v = view(&db, &sally, run).await.unwrap();
        assert!(v.actions.iter().all(|a| !a.allowed && a.form.is_none()));
        assert!(matches!(
            step(&db, &sally, run, "approve", None, None).await,
            Err(AppError::Forbidden(_))
        ));

        // Rejecting asks for a reason, which is kept with the step.
        let bad = [
            None,
            Some(json!({})),
            Some(json!({ "reason": " " })),
            Some(json!({ "reason": "x", "y": 1 })),
        ];
        for i in bad {
            assert!(step(&db, &smaug, run, "send_back", i, None).await.is_err());
        }
        step(
            &db,
            &smaug,
            run,
            "send_back",
            Some(json!({ "reason": "Which lamp?" })),
            None,
        )
        .await
        .unwrap();
        let v = view(&db, &sally, run).await.unwrap();
        assert_eq!(
            (v.state.as_str(), v.proposed_owner.as_deref()),
            ("draft", None)
        );
        let s = v.steps.last().unwrap();
        assert_eq!(s.input.as_ref().unwrap()["reason"], "Which lamp?");
        assert!(s.input_form.as_ref().unwrap()["properties"]["reason"].is_object());

        // Attachments, until it is finished.
        let root = tree_root(&db, &admin, "Company").await;
        let doc = note(&db, root, "Lamp").await.object_id;
        attach(&db, &admin, run, doc).await.unwrap();
        assert!(attach(&db, &admin, run, form).await.is_err());
        step(&db, &sally, run, "submit", None, Some(smaug_id))
            .await
            .unwrap();
        step(&db, &smaug, run, "approve", None, None).await.unwrap();
        let v = view(&db, &admin, run).await.unwrap();
        assert!(v.finished && v.actions.is_empty() && v.attachments.len() == 1);
        assert!(detach(&db, &admin, run, doc).await.is_err());
        assert!(step(&db, &smaug, run, "approve", None, None).await.is_err());
        assert_eq!(
            v.steps.iter().map(|s| s.step).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        // History does not change.
        let e = sqlx::query("update workflow_steps set to_state = 'x'")
            .execute(&db)
            .await;
        assert!(e.is_err());
    }

    #[sqlx::test]
    async fn a_group_is_offered_a_run(db: PgPool) {
        use crate::{owners, runs, workflow};
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sally = as_user(&db, "sally").await;
        let smaug = as_user(&db, "smaug").await;
        let fmungo = as_user(&db, "fmungo").await;
        let peter = as_user(&db, "peter").await;
        let managers: Uuid =
            sqlx::query_scalar("select id from principals where name = 'Managers'")
                .fetch_one(&db)
                .await
                .unwrap();
        let wf = purchase_workflow(&db, &admin).await;
        let mut d = workflow::version(&db, &admin, wf, "1.0.0").await.unwrap();
        d["states"][1]["handover_all"] = json!(true);
        set_content(&db, &admin, wf, d).await.unwrap();
        workflow::publish(&db, &admin, wf, "1.1.0").await.unwrap();
        let (run, form) = purchase(&db).await;

        // Nobody is picked; everyone who may take it has it in the inbox.
        let v = runs::view(&db, &sally, run).await.unwrap();
        assert!(v.actions[0].to_all && !v.actions[0].candidates.is_empty());
        assert!(
            runs::step(&db, &sally, run, "submit", None, smaug.user_id)
                .await
                .is_err()
        );
        runs::step(&db, &sally, run, "submit", None, None)
            .await
            .unwrap();
        let v = runs::view(&db, &smaug, run).await.unwrap();
        assert_eq!(
            (v.proposed_group.as_deref(), v.offered_to_me),
            (Some("Approval authority"), true)
        );
        assert_eq!(v.steps[1].handed_to.as_deref(), Some("Approval authority"));
        for (who, n) in [(&smaug, 2), (&fmungo, 2), (&peter, 0), (&sally, 0)] {
            assert_eq!(owners::inbox(&db, who).await.unwrap().len(), n);
        }
        let i = owners::inbox(&db, &smaug).await.unwrap().remove(0);
        assert!(i.task == "group-handover" && i.pending && i.can_take);

        // Whoever joins the group sees it; whoever leaves does not.
        let member = "insert into memberships (group_id, member_id) values ($1, $2)";
        sqlx::query(member)
            .bind(managers)
            .bind(peter.user_id)
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(owners::inbox(&db, &peter).await.unwrap().len(), 2);
        sqlx::query("delete from memberships where member_id = $1 and group_id = $2")
            .bind(peter.user_id)
            .bind(managers)
            .execute(&db)
            .await
            .unwrap();
        assert!(owners::take_over(&db, &peter, run).await.is_err());

        // Removing it from one inbox leaves the others.
        owners::dismiss(&db, &fmungo, i.notice_id).await.unwrap();
        assert_eq!(owners::inbox(&db, &fmungo).await.unwrap().len(), 1);
        assert_eq!(owners::inbox(&db, &smaug).await.unwrap().len(), 2);

        // Two at once: one gets both the run and its form, the other nothing.
        let (a, b) = tokio::join!(
            owners::take_over(&db, &smaug, run),
            owners::take_over(&db, &fmungo, form)
        );
        assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
        let (won, lost) = if a.is_ok() {
            (&smaug, &fmungo)
        } else {
            (&fmungo, &smaug)
        };
        let owned: i64 =
            sqlx::query_scalar("select count(*) from objects where id = any($1) and owner_id = $2")
                .bind([run, form])
                .bind(won.user_id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(owned, 2);
        let mine = owners::inbox(&db, won).await.unwrap();
        assert!(mine.len() == 2 && mine.iter().all(|i| i.is_owner && !i.pending));
        assert!(owners::inbox(&db, lost).await.unwrap().is_empty());

        // An offer ends when the run moves on.
        let (run, _) = purchase(&db).await;
        runs::step(&db, &sally, run, "submit", None, None)
            .await
            .unwrap();
        runs::step(&db, lost, run, "approve", None, None)
            .await
            .unwrap();
        assert!(owners::inbox(&db, lost).await.unwrap().is_empty());
        assert!(owners::take_over(&db, lost, run).await.is_err());
    }

    #[sqlx::test]
    async fn anything_can_be_offered_to_a_group(db: PgPool) {
        use crate::owners;
        seeded(&db).await;
        let sophie = as_user(&db, "sophie").await;
        let saul = as_user(&db, "saul").await;
        let root = tree_root(&db, &sophie, "Company").await;
        let sales = children(&db, &sophie, root)
            .await
            .unwrap()
            .into_iter()
            .find(|n| n.name == "Sales")
            .unwrap();
        let l = add_object(
            &db,
            &sophie,
            sales.id,
            "note",
            "Deal",
            Content::Text("x".into()),
        )
        .await
        .unwrap();
        let r = owners::recipients(&db, &sophie, l.object_id).await.unwrap();
        let group = |n: &str| r.groups.iter().find(|g| g.name == n).map(|g| g.id);
        // fmungo is in Finance and may accept it as a manager; frank may not.
        owners::hand_to_group(&db, &sophie, l.object_id, group("Finance").unwrap())
            .await
            .unwrap();
        let frank = as_user(&db, "frank").await;
        let fmungo = as_user(&db, "fmungo").await;
        assert!(owners::inbox(&db, &frank).await.unwrap().is_empty());
        assert!(owners::take_over(&db, &frank, l.object_id).await.is_err());
        assert_eq!(owners::inbox(&db, &fmungo).await.unwrap().len(), 1);
        let to = group("Sales").unwrap();
        owners::hand_to_group(&db, &sophie, l.object_id, to)
            .await
            .unwrap();
        let seen = leaf(&db, &saul, l.id).await.unwrap();
        assert_eq!(seen.proposed_group_name.as_deref(), Some("Sales"));
        assert!(seen.offered_to_my_group);
        // sophie is in Sales too, but has it already.
        assert!(owners::take_over(&db, &sophie, l.object_id).await.is_err());
        // Handing it to a person ends the offer to the group, and back.
        owners::hand_over(&db, &sophie, l.object_id, saul.user_id.unwrap())
            .await
            .unwrap();
        assert!(
            leaf(&db, &saul, l.id)
                .await
                .unwrap()
                .proposed_group_name
                .is_none()
        );
        owners::hand_to_group(&db, &sophie, l.object_id, to)
            .await
            .unwrap();
        assert!(
            leaf(&db, &saul, l.id)
                .await
                .unwrap()
                .proposed_owner
                .is_none()
        );
        // A member does not cancel it for the others; who may hand over does.
        assert!(owners::cancel(&db, &saul, l.object_id).await.is_err());
        owners::cancel(&db, &sophie, l.object_id).await.unwrap();
        assert!(owners::take_over(&db, &saul, l.object_id).await.is_err());
    }

    #[sqlx::test]
    async fn relations_need_relate_on_both_objects(db: PgPool) {
        use crate::relations::{self, KindIn, NewRelation};
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sally = as_user(&db, "sally").await;
        let root = create_tree(&db, &sys(), "Lab").await.unwrap().root_id;
        let policy = |name: &'static str, aces: Vec<(Uuid, &'static [&'static str])>| {
            let db = db.clone();
            async move {
                add_object(
                    &db,
                    &sys(),
                    root,
                    "acl",
                    name,
                    Content::Acl(
                        aces.into_iter()
                            .map(|(p, r)| Ace {
                                principal_id: p,
                                principal_kind: None,
                                principal_name: None,
                                rights: r.iter().map(|x| x.to_string()).collect(),
                                policy_targets: None,
                            })
                            .collect(),
                    ),
                )
                .await
                .unwrap()
                .object_id
            }
        };
        let relating = policy(
            "Everyone relates",
            vec![(access::EVERYONE, &["read", "relate"])],
        )
        .await;
        let reading = policy(
            "Everyone reads",
            vec![
                (access::EVERYONE, &["read"]),
                (access::ADMINISTRATORS, &["read", "relate"]),
            ],
        )
        .await;
        let hidden = policy(
            "Nobody",
            vec![(access::ADMINISTRATORS, &["read", "relate"])],
        )
        .await;
        let note = |name: &'static str, acl: Uuid| {
            let db = db.clone();
            async move {
                let id = add_object(&db, &sys(), root, "note", name, Content::Text("x".into()))
                    .await
                    .unwrap()
                    .object_id;
                access::set_acl(&db, &sys(), Target::Object, id, acl, false)
                    .await
                    .unwrap();
                id
            }
        };
        let contract = note("Contract", relating).await;
        let invoice = note("Invoice", relating).await;
        let report = note("Report", reading).await;
        let secret = note("Secret", hidden).await;

        // Kinds are managed by administrators, with two names.
        let kin = |name: &str, title: &str, inverse: &str, to: Vec<String>| KindIn {
            name: Some(name.into()),
            title: Some(title.into()),
            inverse_title: Some(inverse.into()),
            description: None,
            from_types: None,
            to_types: Some(to),
            parallel: None,
        };
        // A kind is an object: making one needs write on the folder, and
        // using one needs read on it.
        assert!(matches!(
            relations::create_kind(&db, &sally, root, &kin("has", "has", "belongs to", vec![]))
                .await,
            Err(AppError::Forbidden(_) | AppError::NotFound(_))
        ));
        let has =
            relations::create_kind(&db, &admin, root, &kin("has", "has", "belongs to", vec![]))
                .await
                .unwrap();
        assert_eq!(has.name, "has / belongs to");
        let filled = relations::create_kind(
            &db,
            &admin,
            root,
            &kin("filled", "filled by", "fills", vec!["form-data".into()]),
        )
        .await
        .unwrap();
        let kinds_policy = policy(
            "Kinds",
            vec![
                (access::EVERYONE, &["read"]),
                (access::ADMINISTRATORS, &["read", "write", "delete"]),
            ],
        )
        .await;
        for leaf in [&has, &filled] {
            access::set_acl(
                &db,
                &sys(),
                Target::Object,
                leaf.object_id,
                kinds_policy,
                false,
            )
            .await
            .unwrap();
        }
        // The database checks the definition.
        for (bad, why) in [
            (kin("has", "has", "x", vec![]), "already"),
            (kin("Bad name", "x", "y", vec![]), "lower-case"),
            (kin("nt", "", "y", vec![]), "title"),
            (kin("nt", "x", "y", vec!["no-such".into()]), "no-such"),
        ] {
            let e = relations::create_kind(&db, &admin, root, &bad).await;
            assert!(
                matches!(&e, Err(AppError::BadRequest(m) | AppError::Conflict(m)) if m.contains(why)),
                "{why}: {e:?}"
            );
        }
        assert!(matches!(
            set_content(&db, &sys(), has.object_id, kin("own", "has", "belongs to", vec![]).to_json()).await,
            Err(AppError::BadRequest(m)) if m.contains("keeps its name")
        ));
        assert!(matches!(
            set_type(&db, &sys(), has.object_id, "form-data").await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            duplicate(&db, &sys(), has.id).await,
            Err(AppError::BadRequest(_))
        ));

        // Relate is needed on both sides, whatever the direction.
        let new = |kind: &str, from: Uuid, to: Uuid| NewRelation {
            kind: kind.into(),
            from_id: from,
            to_id: to,
        };
        for (from, to) in [(contract, report), (report, contract)] {
            assert!(matches!(
                relations::relate(&db, &sally, &new("has", from, to)).await,
                Err(AppError::Forbidden(_))
            ));
        }
        assert!(matches!(
            relations::relate(&db, &sally, &new("has", contract, secret)).await,
            Err(AppError::NotFound(_))
        ));
        let r = relations::relate(&db, &sally, &new("has", contract, invoice))
            .await
            .unwrap();
        assert_eq!(r.label, "has");
        assert!(matches!(
            relations::relate(&db, &sally, &new("has", contract, invoice)).await,
            Err(AppError::Conflict(_))
        ));
        // The kind's types are checked by the database.
        assert!(matches!(
            relations::relate(&db, &sally, &new("filled", contract, invoice)).await,
            Err(AppError::BadRequest(m)) if m.contains("Filled form")
        ));
        // Administrators relate what Everyone may not; sally does not see it.
        relations::relate(&db, &admin, &new("has", contract, secret))
            .await
            .unwrap();
        relations::relate(&db, &admin, &new("has", report, contract))
            .await
            .unwrap();

        // Each side sees it with its own name.
        let seen = relations::related(&db, &sally, contract).await.unwrap();
        let mut got: Vec<(String, String, bool)> = seen
            .relations
            .iter()
            .map(|r| (r.label.clone(), r.other.name.clone(), r.may_remove))
            .collect();
        got.sort();
        assert_eq!(
            got,
            [
                ("belongs to".into(), "Report".into(), false),
                ("has".into(), "Invoice".into(), true),
            ]
        );
        assert_eq!(seen.hidden, 1);
        assert!(seen.may_relate);
        let seen = relations::related(&db, &sally, invoice).await.unwrap();
        assert_eq!(seen.relations[0].label, "belongs to");
        assert_eq!(seen.relations[0].other.id, contract);

        // Removing needs relate on both too, and is kept in the history.
        let to_report = relations::related(&db, &admin, contract)
            .await
            .unwrap()
            .relations
            .into_iter()
            .find(|r| r.other.id == report)
            .unwrap();
        assert!(matches!(
            relations::unrelate(&db, &sally, to_report.id).await,
            Err(AppError::Forbidden(_))
        ));
        relations::unrelate(&db, &sally, r.id).await.unwrap();
        let kept: i64 = sqlx::query_scalar("select count(*) from relations_history where id = $1")
            .bind(r.id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(kept, 1);

        // Deleting a kind in use is refused unless its relations go too.
        assert!(matches!(
            relations::delete_kind(&db, &sally, "has", true).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(
            relations::delete_kind(&db, &admin, "has", false).await,
            Err(AppError::Conflict(m)) if m.contains("deletes those relations too")
        ));
        assert_eq!(
            relations::delete_kind(&db, &admin, "filled", false)
                .await
                .unwrap(),
            0
        );

        // A kind with the same name both ways relates two objects once,
        // either way round.
        let see = relations::create_kind(
            &db,
            &admin,
            root,
            &kin("see", "see also", "see also", vec![]),
        )
        .await
        .unwrap()
        .object_id;
        let update = |k: KindIn| {
            let (db, admin) = (db.clone(), admin.clone());
            async move { set_content(&db, &admin, see, k.to_json()).await }
        };
        relations::relate(&db, &admin, &new("see", contract, invoice))
            .await
            .unwrap();
        assert!(matches!(
            relations::relate(&db, &admin, &new("see", invoice, contract)).await,
            Err(AppError::Conflict(m)) if m.contains("see also")
        ));
        // A parallel kind relates them as often as asked; it cannot stop
        // being parallel while two are related twice.
        update(KindIn {
            parallel: Some(true),
            ..kin("see", "see also", "see also", vec![])
        })
        .await
        .unwrap();
        relations::relate(&db, &admin, &new("see", invoice, contract))
            .await
            .unwrap();
        let twice = relations::relate(&db, &admin, &new("see", contract, invoice))
            .await
            .unwrap();
        let once = || KindIn {
            parallel: Some(false),
            ..kin("see", "see also", "see also", vec![])
        };
        assert!(matches!(
            update(once()).await,
            Err(AppError::Conflict(m)) if m.contains("more than once")
        ));
        relations::unrelate(&db, &admin, twice.id).await.unwrap();
        // Still both ways round.
        assert!(matches!(
            update(once()).await,
            Err(AppError::Conflict(m)) if m.contains("both ways round")
        ));
        let other_way = relations::related(&db, &admin, invoice)
            .await
            .unwrap()
            .relations
            .into_iter()
            .find(|r| r.kind == "see" && r.outgoing)
            .unwrap();
        relations::unrelate(&db, &admin, other_way.id)
            .await
            .unwrap();
        update(once()).await.unwrap();
        assert!(!relations::kind(&db, &admin, "see").await.unwrap().parallel);
        assert!(matches!(
            relations::relate(&db, &admin, &new("see", contract, invoice)).await,
            Err(AppError::Conflict(_))
        ));

        // A kind in the Trash relates nothing new; its relations stay, and
        // it works again once it is put back.
        let see_leaf: Uuid = sqlx::query_scalar("select id from leaves where object_id = $1")
            .bind(see)
            .fetch_one(&db)
            .await
            .unwrap();
        delete_leaf(&db, &admin, see_leaf).await.unwrap();
        assert!(relations::kind(&db, &admin, "see").await.unwrap().in_trash);
        assert!(matches!(
            relations::relate(&db, &admin, &new("see", report, invoice)).await,
            Err(AppError::Conflict(m)) if m.contains("Trash")
        ));
        assert_eq!(
            relations::kind(&db, &admin, "see").await.unwrap().relations,
            1
        );
        crate::trash::put_back(&db, &admin, see, root)
            .await
            .unwrap();
        relations::relate(&db, &admin, &new("see", report, invoice))
            .await
            .unwrap();

        // Deleting it for good deletes its relations, which the history
        // keeps.
        assert_eq!(
            relations::delete_kind(&db, &admin, "see", true)
                .await
                .unwrap(),
            2
        );
        let left: (i64, i64) = sqlx::query_as(
            "select (select count(*) from relations where kind = 'see'), \
                    (select count(*) from relations_history where kind = 'see')",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(left.0, 0);
        assert!(left.1 >= 2);
        assert!(matches!(
            relations::kind(&db, &admin, "see").await,
            Err(AppError::NotFound(_))
        ));
        // A removed type leaves the kinds that named it, objects and all.
        sqlx::query("insert into object_types (name, title) values ('deal', 'Deal')")
            .execute(&db)
            .await
            .unwrap();
        let deal = relations::create_kind(
            &db,
            &admin,
            root,
            &kin(
                "closes",
                "closes",
                "closed by",
                vec!["deal".into(), "note".into()],
            ),
        )
        .await
        .unwrap();
        sqlx::query("delete from object_types where name = 'deal'")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            relations::kind(&db, &admin, "closes")
                .await
                .unwrap()
                .to_types,
            ["note"]
        );
        let data: serde_json::Value =
            sqlx::query_scalar("select form_data from objects where id = $1")
                .bind(deal.object_id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(data["to_types"], serde_json::json!(["note"]));
    }

    #[sqlx::test]
    async fn references_by_content_and_search(db: PgPool) {
        use crate::relations;
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let one = |sql: &'static str, name: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(sql)
                    .bind(name)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let script = one(
            "select id from objects where name = $1",
            "Leave request: approve",
        )
        .await;
        let leave = one(
            "select id from objects where type = 'workflow-definition' and name = $1",
            "Leave request",
        )
        .await;
        let form = one(
            "select id from objects where type = 'form-definition' and name = $1",
            "Leave",
        )
        .await;
        let labels = |r: &relations::Related| {
            let mut v: Vec<(String, Uuid)> = r
                .references
                .iter()
                .map(|x| (x.label.clone(), x.other.id))
                .collect();
            v.sort();
            v
        };
        // A workflow uses its scripts and forms; they are used by it.
        let w = relations::related(&db, &admin, leave).await.unwrap();
        assert!(
            labels(&w).contains(&("uses".into(), script)),
            "{:?}",
            labels(&w)
        );
        assert!(labels(&w).contains(&("uses".into(), form)));
        let s = relations::related(&db, &admin, script).await.unwrap();
        assert!(labels(&s).contains(&("used by".into(), leave)));
        // A filled form fills in its form; a run follows its workflow.
        let f = relations::related(&db, &admin, form).await.unwrap();
        assert!(f.references.iter().any(|r| r.label == "filled in by"));

        // A note that links to the script mentions it.
        let root = create_tree(&db, &sys(), "Notes").await.unwrap().root_id;
        let note = add_object(
            &db,
            &sys(),
            root,
            "markdown-note",
            "About leave",
            Content::Text(format!("See [the script](/o/{script}).")),
        )
        .await
        .unwrap()
        .object_id;
        let n = relations::related(&db, &admin, note).await.unwrap();
        assert_eq!(labels(&n), [("mentions".to_string(), script)]);
        let s = relations::related(&db, &admin, script).await.unwrap();
        assert!(labels(&s).contains(&("mentioned in".into(), note)));

        // Search: by a part of the name, by type, by id.
        let found = relations::search(&db, &admin, "request: APP", &[], 30)
            .await
            .unwrap();
        assert!(found.iter().any(|f| f.id == script));
        let found = relations::search(&db, &admin, "leave", &["workflow-definition".into()], 30)
            .await
            .unwrap();
        assert_eq!(found.iter().map(|f| f.id).collect::<Vec<_>>(), [leave]);
        assert_eq!(found[0].path.as_deref(), Some("Company / Workflows"));
        let found = relations::search(&db, &admin, &script.to_string(), &[], 30)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
        // Only what the user may read is found.
        access::set_acl(&db, &sys(), Target::Object, note, access::SYSTEM_ACL, false)
            .await
            .unwrap();
        let sally = as_user(&db, "sally").await;
        let found = relations::search(&db, &sally, "About leave", &[], 30)
            .await
            .unwrap();
        assert!(found.is_empty());
        assert_eq!(
            relations::search(&db, &admin, "About leave", &[], 30)
                .await
                .unwrap()
                .len(),
            1
        );

        // A script sees the relations of the run's form, with the data.
        let (run, main): (Uuid, Uuid) =
            sqlx::query_as("select run_id, main_form from workflow_runs order by run_id limit 1")
                .fetch_one(&db)
                .await
                .unwrap();
        let kinds: Uuid = sqlx::query_scalar("select id from nodes where name = 'Relation kinds'")
            .fetch_one(&db)
            .await
            .unwrap();
        relations::create_kind(
            &db,
            &admin,
            kinds,
            &relations::KindIn {
                name: Some("explained-by".into()),
                title: Some("explained by".into()),
                inverse_title: Some("explains".into()),
                description: None,
                from_types: None,
                to_types: None,
                parallel: None,
            },
        )
        .await
        .unwrap();
        relations::relate(
            &db,
            &admin,
            &relations::NewRelation {
                kind: "explained-by".into(),
                from_id: main,
                to_id: note,
            },
        )
        .await
        .unwrap();
        let seen = relations::for_script(&db, &admin, run, main).await.unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0]["relation"], "explained by");
        assert_eq!(seen[0]["name"], "About leave");
        assert!(seen[0]["data"].as_str().unwrap().contains("/o/"));
        // sally may not read the note, so her scripts do not see it.
        assert!(
            relations::for_script(&db, &sally, run, main)
                .await
                .unwrap()
                .is_empty()
        );

        // A test names its script by id, and still finds it after a move.
        let src = format!(
            "s = script(\"{script}\")\n\
             def test_it():\n    \"\"\"Peter does not approve his own.\"\"\"\n    \
             p = fake.user(\"peter\")\n    \
             expect(s.offered(fake.run(user = p, history = [fake.step(by = p)], form = {{}}))).to_be_false()\n"
        );
        let checked = crate::script_test::check(src.clone(), 100_000)
            .await
            .unwrap();
        assert!(checked.problems.is_empty(), "{:?}", checked.problems);
        assert_eq!(checked.scripts, [script.to_string()]);
        let out = crate::script_test::run_source(&db, &admin, src, None, None)
            .await
            .unwrap();
        assert!(out.green(), "{out:?}");
        assert_eq!(out.cases[0].status, crate::script_test::Status::Passed);
    }

    #[sqlx::test]
    async fn the_sample_script_tests_pass(db: PgPool) {
        use crate::script_test::{Status, run_tests, tests_for};
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let workflows: Uuid = sqlx::query_scalar("select id from nodes where name = 'Workflows'")
            .fetch_one(&db)
            .await
            .unwrap();
        let ids = tests_for(&db, &admin, workflows).await.unwrap();
        assert_eq!(ids.len(), crate::dev::SCRIPT_TESTS.len());
        let r = run_tests(&db, &admin, &ids).await.unwrap();
        let mut cases = 0;
        let mut not_passed = Vec::new();
        for t in &r.tests {
            assert_eq!(t.outcome.problem, None, "{}", t.name);
            assert!(!t.outcome.cases.is_empty(), "{}", t.name);
            for c in &t.outcome.cases {
                cases += 1;
                if c.status != Status::Passed {
                    not_passed.push((
                        t.name.as_str(),
                        c.name.as_str(),
                        c.status,
                        c.message.clone(),
                    ));
                }
            }
        }
        // Only the case that describes what is not built yet.
        assert_eq!(
            not_passed,
            [(
                "Leave request: approve, tests",
                "test_half_days",
                Status::Todo,
                Some("decide whether half days are allowed in the leave form".into())
            )]
        );
        assert!(cases > 60, "{cases}");
    }

    #[sqlx::test]
    async fn script_tests_run_and_can_hold_publishing_back(db: PgPool) {
        use crate::script_test::{Status, run_tests, tests_for};
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let one = |sql: &'static str, name: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(sql)
                    .bind(name)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let obj = "select id from objects where name = $1";
        let (script, leave, sample) = (
            one(obj, "Leave request: approve").await,
            one(
                "select id from objects where type = 'workflow-definition' and name = $1",
                "Leave request",
            )
            .await,
            one(obj, "Leave request: approve, tests").await,
        );
        let workflows = one("select id from nodes where name = $1", "Workflows").await;
        // The sample test belongs to its script, the workflow and the folder.
        for target in [script, sample] {
            assert_eq!(tests_for(&db, &admin, target).await.unwrap(), [sample]);
        }
        let of_leave = tests_for(&db, &admin, leave).await.unwrap();
        assert!(of_leave.contains(&sample), "{of_leave:?}");
        let in_folder = tests_for(&db, &admin, workflows).await.unwrap();
        assert!(in_folder.contains(&sample), "{in_folder:?}");
        let r = run_tests(&db, &admin, &[sample]).await.unwrap();
        let o = &r.tests[0].outcome;
        assert_eq!(o.problem, None);
        let bad: Vec<_> = o
            .cases
            .iter()
            .filter(|c| c.status != Status::Passed)
            .map(|c| (c.name.as_str(), c.status, c.message.clone()))
            .collect();
        assert_eq!(
            bad,
            [(
                "test_half_days",
                Status::Todo,
                Some("decide whether half days are allowed in the leave form".into())
            )]
        );
        assert!(o.green());
        assert_eq!(r.tests[0].scripts, [script]);

        // A test that fails, next to the script.
        let failing = add_object(
            &db,
            &admin,
            workflows,
            "workflow-test",
            "Failing",
            Content::Text(
                "s = script(\"Leave request: approve\")\n\
                 def test_wrong():\n    \"\"\"Everyone approves.\"\"\"\n    \
                 expect(s.offered(fake.run(user = fake.user(\"x\"), history = [fake.step(by = \"y\")], form = {}))).to_be(True)\n"
                    .into(),
            ),
        )
        .await
        .unwrap()
        .object_id;
        let set = |v: &'static str| {
            let db = db.clone();
            async move {
                crate::settings::set(
                    &db,
                    &Actor::system(),
                    crate::settings::TESTS_BEFORE_PUBLISH,
                    crate::settings::Level::System,
                    &json!(v),
                )
                .await
                .unwrap()
            }
        };
        let mut ids = tests_for(&db, &admin, leave).await.unwrap();
        ids.sort();
        let mut want = [of_leave, vec![failing]].concat();
        want.sort();
        assert_eq!(ids, want);
        // Each version needs a change.
        let touch = |title: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query(
                    "update objects set form_data = jsonb_set(form_data, '{title}', to_jsonb($2::text)) \
                     where id = $1",
                )
                .bind(leave)
                .bind(title)
                .execute(&db)
                .await
                .unwrap();
            }
        };
        // Warn: it publishes, and names the test.
        touch("Leave request 1").await;
        let w = crate::workflow::publish(&db, &admin, leave, "1.0.1")
            .await
            .unwrap();
        assert_eq!(w, ["“Failing”: Everyone approves."]);
        // Require: it does not.
        set("require").await;
        touch("Leave request 2").await;
        let e = crate::workflow::publish(&db, &admin, leave, "1.0.2")
            .await
            .unwrap_err()
            .to_string();
        assert!(
            e.contains("tests do not pass") && e.contains("Everyone approves"),
            "{e}"
        );
        // Off: the tests do not run.
        set("off").await;
        assert!(
            crate::workflow::publish(&db, &admin, leave, "1.0.2")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[sqlx::test]
    async fn publishing_freezes_scripts_and_forms(db: PgPool) {
        use crate::{runs, workflow};
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sally = as_user(&db, "sally").await;
        let smaug = as_user(&db, "smaug").await;
        let wf = purchase_workflow(&db, &admin).await;
        let folder = placements(&db, &admin, wf).await.unwrap()[0].node_id;
        let good = "def offered(run):\n    return True\n";
        let add = async |text: &str| {
            add_object(
                &db,
                &admin,
                folder,
                "workflow-script",
                "Limit",
                Content::Text(text.into()),
            )
            .await
            .unwrap()
            .object_id
        };
        let script = add("def offered(run):\n    return oops\n").await;
        let mut d = workflow::version(&db, &admin, wf, "1.0.0").await.unwrap();
        let ask: Uuid = d["actions"][2]["form"].as_str().unwrap().parse().unwrap();
        assert_eq!(d["forms"][ask.to_string()]["title"], "Reason");
        d["actions"][1]["script"] = json!(script);
        // A draft cannot bring its own copies.
        d["scripts"] = json!({ script.to_string(): { "name": "x", "source": "evil" } });
        set_content(&db, &admin, wf, d.clone()).await.unwrap();

        // A script that does not compile stops it, and says where.
        match workflow::publish(&db, &admin, wf, "1.1.0").await {
            Err(AppError::BadRequest(m)) => assert!(m.contains("“Limit” line 2"), "{m}"),
            r => panic!("{r:?}"),
        }
        set_content(&db, &admin, script, json!(good)).await.unwrap();

        // Write is not enough to publish; the right to publish is, without it.
        let acl: Uuid = sqlx::query_scalar("select acl_id from objects where id = $1")
            .bind(wf)
            .fetch_one(&db)
            .await
            .unwrap();
        let grant = "insert into aces (acl_id, position, principal_id, rights) \
                     values ($1, $2, $3, $4)";
        for (n, u, rights) in [
            (90, &sally, vec!["read", "write"]),
            (91, &smaug, vec!["publish"]),
        ] {
            sqlx::query(grant)
                .bind(acl)
                .bind(n)
                .bind(u.user_id)
                .bind(rights)
                .execute(&db)
                .await
                .unwrap();
        }
        assert!(matches!(
            workflow::publish(&db, &sally, wf, "1.1.0").await,
            Err(AppError::Forbidden(_))
        ));
        let (run, form) = purchase(&db).await;
        workflow::publish(&db, &smaug, wf, "1.1.0").await.unwrap();

        // The version keeps its copies when the originals change.
        set_content(
            &db,
            &admin,
            script,
            json!("def offered(run):\n    return False\n"),
        )
        .await
        .unwrap();
        set_content(
            &db,
            &admin,
            ask,
            json!({ "title": "Why", "type": "object", "properties": {} }),
        )
        .await
        .unwrap();
        let v = workflow::version(&db, &admin, wf, "1.1.0").await.unwrap();
        assert_eq!(v["scripts"][script.to_string()]["source"], good);
        runs::step(&db, &sally, run, "submit", None, smaug.user_id)
            .await
            .unwrap();
        let r = runs::view(&db, &smaug, run).await.unwrap();
        assert_eq!(r.version, "1.1.0");
        assert_eq!(r.actions[1].form.as_ref().unwrap()["title"], "Reason");
        // Who sees the run does not get the scripts with it.
        assert!(r.definition.get("scripts").is_none() && r.definition.get("forms").is_none());

        // Publishing again copies them anew, though the draft is the same.
        workflow::publish(&db, &admin, wf, "1.1.1").await.unwrap();
        let v = workflow::version(&db, &admin, wf, "1.1.1").await.unwrap();
        assert_ne!(v["scripts"][script.to_string()]["source"], good);
        assert_eq!(v["forms"][ask.to_string()]["title"], "Why");
        assert!(workflow::publish(&db, &admin, wf, "1.1.2").await.is_err());

        // The main form locks with the run, for administrators too.
        set_content(&db, &sally, form, json!({ "amount": 5 }))
            .await
            .unwrap();
        assert!(!runs::form_locked(&db, &sally, form).await.unwrap());

        // The version the run follows now does not offer approving.
        let offers = async |who| {
            let r = runs::view(&db, who, run).await.unwrap();
            r.actions.into_iter().find(|a| a.key == "approve")
        };
        assert!(offers(&smaug).await.is_none());
        match runs::step(&db, &smaug, run, "approve", None, None).await {
            Err(AppError::Conflict(m)) => assert!(m.contains("not offered"), "{m}"),
            r => panic!("{r:?}"),
        }
        let publish = async |text: &str, v: &str| {
            set_content(&db, &admin, script, json!(text)).await.unwrap();
            workflow::publish(&db, &admin, wf, v).await.unwrap();
        };
        // A script that fails shows the action, which cannot be done.
        publish("def offered(run):\n    return run.form['nope']\n", "1.2.0").await;
        let a = offers(&smaug).await.unwrap();
        assert!(
            !a.allowed && a.error.as_ref().unwrap().contains("line 2"),
            "{a:?}"
        );
        assert!(
            runs::step(&db, &smaug, run, "approve", None, None)
                .await
                .is_err()
        );
        // One that offers it to smaug only, chooses a result that does not
        // exist, and then one that does and changes the main form.
        let s = "def offered(run):\n    return run.user.name == 'smaug'\n\n\
                 def result(run, input):\n    run.form['amount'] = run.form['amount'] * 2\n    \
                 return 'RESULT'\n";
        publish(&s.replace("RESULT", "nope"), "1.3.0").await;
        assert!(offers(&sally).await.is_none() && offers(&smaug).await.unwrap().allowed);
        match runs::step(&db, &smaug, run, "approve", None, None).await {
            Err(AppError::Conflict(m)) => assert!(m.contains("“nope”"), "{m}"),
            r => panic!("{r:?}"),
        }
        publish(&s.replace("RESULT", "ok"), "1.4.0").await;
        runs::step(&db, &smaug, run, "approve", None, None)
            .await
            .unwrap();
        let amount: serde_json::Value =
            sqlx::query_scalar("select form_data->'amount' from objects where id = $1")
                .bind(form)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(amount, json!(10));
        assert!(runs::form_locked(&db, &sally, form).await.unwrap());
        for who in [&sally, &admin] {
            assert!(matches!(
                set_content(&db, who, form, json!({ "amount": 6 })).await,
                Err(AppError::Conflict(_))
            ));
        }
        // The right to publish cannot be deleted from the actions.
        assert!(
            sqlx::query("delete from actions where name = 'publish'")
                .execute(&db)
                .await
                .is_err()
        );
    }

    #[sqlx::test]
    async fn two_at_once_make_one_step(db: PgPool) {
        use crate::runs::{step, view};
        seeded(&db).await;
        let sally = as_user(&db, "sally").await;
        let smaug = as_user(&db, "smaug").await;
        let frank = as_user(&db, "fmungo").await;
        let (run, _) = purchase(&db).await;
        step(&db, &sally, run, "submit", None, smaug.user_id)
            .await
            .unwrap();
        let why = Some(json!({ "reason": "no" }));
        let (a, b) = tokio::join!(
            step(&db, &smaug, run, "approve", None, None),
            step(&db, &frank, run, "reject", why, None)
        );
        assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
        assert!(matches!(a.and(b), Err(AppError::Conflict(_))));
        assert_eq!(view(&db, &sally, run).await.unwrap().step, 2);
    }

    #[sqlx::test]
    async fn runs_follow_their_major_version(db: PgPool) {
        use crate::{
            runs::{step, view},
            workflow,
        };
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sally = as_user(&db, "sally").await;
        let smaug = as_user(&db, "smaug").await;
        let (run, _) = purchase(&db).await;
        step(&db, &sally, run, "submit", None, smaug.user_id)
            .await
            .unwrap();
        let wf = purchase_workflow(&db, &admin).await;

        // 1.1.0 retires "waiting": an epsilon action leads on to "review".
        let mut d = workflow::version(&db, &admin, wf, "1.0.0").await.unwrap();
        d["states"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "key": "review", "title": "Review" }));
        for a in d["actions"].as_array_mut().unwrap() {
            if a["states"] == json!(["waiting"]) {
                a["states"] = json!(["review"]);
            }
        }
        for t in d["transitions"].as_array_mut().unwrap() {
            if t["state"] == "waiting" {
                t["state"] = json!("review");
            }
            if t["to"] == "waiting" {
                t["to"] = json!("review");
            }
        }
        let ok = json!([{ "key": "ok", "title": "OK" }]);
        d["actions"].as_array_mut().unwrap().push(
            json!({ "key": "conv", "title": "Convert", "epsilon": true, "states": ["waiting"], "results": ok }),
        );
        d["transitions"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "state": "waiting", "action": "conv", "result": "ok", "to": "review" }));
        set_content(&db, &admin, wf, d.clone()).await.unwrap();
        workflow::publish(&db, &admin, wf, "1.1.0").await.unwrap();

        // Looking at the run converts it, once, as an automatic step.
        for _ in 0..2 {
            let v = view(&db, &sally, run).await.unwrap();
            assert_eq!(
                (v.state.as_str(), v.step, v.version.as_str()),
                ("review", 2, "1.1.0")
            );
            assert!(v.steps[2].automatic && v.steps[2].by_name == "sally");
        }
        // Nobody performs it by hand.
        assert!(step(&db, &admin, run, "conv", None, None).await.is_err());

        // A new major version leaves the run alone; new runs use it.
        d["title"] = json!("Purchase approval 2");
        set_content(&db, &admin, wf, d).await.unwrap();
        workflow::publish(&db, &admin, wf, "2.0.0").await.unwrap();
        assert_eq!(view(&db, &sally, run).await.unwrap().version, "1.1.0");
        step(&db, &smaug, run, "approve", None, None).await.unwrap();
        let (new, _) = purchase(&db).await;
        assert_eq!(view(&db, &sally, new).await.unwrap().version, "2.0.0");
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn workflows_are_published_and_frozen(db: PgPool) {
        use crate::workflow;
        use serde_json::json;
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sally = as_user(&db, "sally").await;
        let id: Uuid =
            sqlx::query_scalar("select id from objects where name = 'Purchase approval'")
                .fetch_one(&db)
                .await
                .unwrap();
        // The sample is published without a problem; the draft follows it.
        let o = workflow::overview(&db, &sally, id).await.unwrap();
        assert!(o.report.errors.is_empty() && o.report.warnings.is_empty());
        assert_eq!(o.versions[0].version, "1.0.0");
        assert_eq!(o.draft["based_on"], "1.0.0");
        assert_eq!(o.report.suggested, "1.0.1");
        assert!(matches!(
            workflow::publish(&db, &sally, id, "1.0.1").await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(
            workflow::publish(&db, &admin, id, "1.0.1").await,
            Err(AppError::Conflict(_))
        ));

        // A change is published; the older version stays as it was.
        let mut draft = o.draft;
        draft["states"][0]["title"] = json!("New");
        set_content(&db, &admin, id, draft.clone()).await.unwrap();
        workflow::publish(&db, &admin, id, "1.0.1").await.unwrap();
        let old = workflow::version(&db, &sally, id, "1.0.0").await.unwrap();
        let new = workflow::version(&db, &sally, id, "1.0.1").await.unwrap();
        assert_eq!(old["states"][0]["title"], "Draft");
        assert_eq!(new["states"][0]["title"], "New");
        assert!(new.get("based_on").is_none());
        assert!(
            sqlx::query("update workflow_versions set definition = '{}' where workflow_id = $1")
                .bind(id)
                .execute(&db)
                .await
                .is_err()
        );

        // An incomplete draft is saved but not published; a wrong shape is not saved.
        draft["start"] = json!(null);
        set_content(&db, &admin, id, draft).await.unwrap();
        assert!(matches!(
            workflow::publish(&db, &admin, id, "1.0.2").await,
            Err(AppError::BadRequest(_))
        ));
        assert!(
            set_content(&db, &admin, id, json!({"states": 7}))
                .await
                .is_err()
        );
        // It stays a workflow, and the publisher may be deleted.
        assert!(set_type(&db, &admin, id, "form-data").await.is_err());
        sqlx::query("update workflow_versions set published_by = null where workflow_id = $1")
            .bind(id)
            .execute(&db)
            .await
            .unwrap();

        // An action form is never filled in as an ordinary form.
        let (reason, offer): (Uuid, Uuid) = sqlx::query_as(
            "select (select id from objects where name = 'Reason for a decision'), \
                    (select id from objects where name = 'Offer ACME 2026-114')",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert!(set_form_schema(&db, &admin, offer, reason).await.is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn changes_keep_the_old_version(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let root = tree_root(&db, &admin, "Company").await;
        let leaf = add_object(
            &db,
            &admin,
            root,
            "note",
            "Diary",
            Content::Text("one".into()),
        )
        .await
        .unwrap();
        set_content(&db, &admin, leaf.object_id, serde_json::json!("two"))
            .await
            .unwrap();
        set_content(&db, &admin, leaf.object_id, serde_json::json!("three"))
            .await
            .unwrap();
        let old: Vec<String> = sqlx::query_scalar(
            "select text_content from object_history where id = $1 order by replaced_at, history_id",
        )
        .bind(leaf.object_id)
        .fetch_all(&db)
        .await
        .unwrap();
        assert_eq!(old, ["one", "two"]);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn group_and_policy_changes_keep_the_old_entries(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sales: Uuid =
            sqlx::query_scalar("select object_id from principals where name = 'Sales'")
                .fetch_one(&db)
                .await
                .unwrap();
        let sophie: Uuid = sqlx::query_scalar("select id from users where username = 'sophie'")
            .fetch_one(&db)
            .await
            .unwrap();
        crate::groups::update_group(&db, &admin, sales, None, Some(&[sophie]))
            .await
            .unwrap();
        let old: i64 = sqlx::query_scalar(
            "select count(*) from memberships_history h join principals p on p.id = h.group_id \
             where p.name = 'Sales'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(old, 4);
        let acl: Uuid = sqlx::query_scalar("select id from objects where name = 'Sales team'")
            .fetch_one(&db)
            .await
            .unwrap();
        let before: i64 = sqlx::query_scalar("select count(*) from aces where acl_id = $1")
            .bind(acl)
            .fetch_one(&db)
            .await
            .unwrap();
        sqlx::query("delete from aces where acl_id = $1 and position = 0")
            .bind(acl)
            .execute(&db)
            .await
            .unwrap();
        let kept: i64 = sqlx::query_scalar("select count(*) from aces_history where acl_id = $1")
            .bind(acl)
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(before > 0 && kept >= 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn objects_change_type(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let root = tree_root(&db, &admin, "Company").await;
        let n = note(&db, root, "Memo").await;
        crate::types::create_type(
            &db,
            &admin,
            &crate::types::TypeIn {
                name: Some("minutes".into()),
                title: Some("Minutes".into()),
                description: None,
                actions: None,
                openers: None,
            },
        )
        .await
        .unwrap();
        set_type(&db, &admin, n.object_id, "minutes").await.unwrap();
        let ty: String = sqlx::query_scalar("select type from objects where id = $1")
            .bind(n.object_id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(ty, "minutes");
        // Text cannot become form data, unknown types are refused, and a
        // policy keeps its type.
        // Text that is not JSON cannot become form data; empty text can.
        assert!(matches!(
            set_type(&db, &admin, n.object_id, "form-data").await,
            Err(AppError::BadRequest(_))
        ));
        set_content(&db, &admin, n.object_id, serde_json::json!(""))
            .await
            .unwrap();
        set_type(&db, &admin, n.object_id, "form-data")
            .await
            .unwrap();
        let k: String = sqlx::query_scalar("select kind::text from objects where id = $1")
            .bind(n.object_id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(k, "form");
        set_type(&db, &admin, n.object_id, "note").await.unwrap();
        assert!(set_type(&db, &admin, n.object_id, "nope").await.is_err());
        let acl: Uuid = sqlx::query_scalar("select id from objects where kind = 'acl' limit 1")
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(matches!(
            set_type(&db, &admin, acl, "note").await,
            Err(AppError::BadRequest(_))
        ));
        // Changing a type needs write.
        let sophie = as_user(&db, "sophie").await;
        assert!(set_type(&db, &sophie, n.object_id, "note").await.is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn duplicates_are_numbered(db: PgPool) {
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let root = tree_root(&db, &admin, "Company").await;
        let n = note(&db, root, "Memo").await;
        let a = duplicate(&db, &admin, n.id).await.unwrap();
        let b = duplicate(&db, &admin, n.id).await.unwrap();
        let c = duplicate(&db, &admin, n.id).await.unwrap();
        assert_eq!(
            [a.name.as_str(), b.name.as_str(), c.name.as_str()],
            ["Memo Copy", "Memo Copy 1", "Memo Copy 2"]
        );
        assert_ne!(a.object_id, n.object_id);
        let t: String = sqlx::query_scalar("select text_content from objects where id = $1")
            .bind(a.object_id)
            .fetch_one(&db)
            .await
            .unwrap();
        let o: String = sqlx::query_scalar("select text_content from objects where id = $1")
            .bind(n.object_id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(t, o);
        // Someone who may not write the folder cannot duplicate into it.
        let sophie = as_user(&db, "sophie").await;
        assert!(duplicate(&db, &sophie, n.id).await.is_err());
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn roles_and_owners(db: PgPool) {
        use crate::owners;
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sophie = as_user(&db, "sophie").await;
        let mia = as_user(&db, "mia").await;
        let frank = as_user(&db, "frank").await;
        let company = tree_root(&db, &admin, "Company").await;
        let ls = leaves(&db, &admin, company, true).await.unwrap();
        let acme = ls.iter().find(|l| l.name == "Offer ACME 2026-114").unwrap();
        let globex = ls
            .iter()
            .find(|l| l.name == "Offer Globex 2026-120")
            .unwrap();
        assert_eq!(acme.owner_name.as_deref(), Some("sophie"));

        // mia is the ACME offer's approver: the Approver role gives her
        // approve there, and not on the Globex offer.
        assert!(has(
            &object_rights(&db, &mia, acme.object_id).await.unwrap(),
            "approve"
        ));
        assert!(!has(
            &object_rights(&db, &mia, globex.object_id).await.unwrap(),
            "approve"
        ));
        // The owner may hand over; others in Sales may not.
        assert!(has(
            &object_rights(&db, &sophie, acme.object_id).await.unwrap(),
            "hand-over"
        ));

        // A role takes no members.
        let approver: Uuid =
            sqlx::query_scalar("select object_id from principals where role_key = 'approver'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(matches!(
            crate::groups::update_group(
                &db,
                &admin,
                approver,
                None,
                Some(&[sophie.user_id.unwrap()])
            )
            .await,
            Err(AppError::BadRequest(_))
        ));

        // Hand over: only users who may accept are offered.
        let c = owners::candidates(&db, &sophie, acme.object_id)
            .await
            .unwrap();
        let cn: Vec<&str> = c.iter().map(|u| u.name.as_str()).collect();
        assert!(cn.contains(&"mia") && !cn.contains(&"frank") && !cn.contains(&"sophie"));
        assert!(matches!(
            owners::hand_over(&db, &sophie, acme.object_id, frank.user_id.unwrap()).await,
            Err(AppError::BadRequest(_))
        ));
        owners::hand_over(&db, &sophie, acme.object_id, mia.user_id.unwrap())
            .await
            .unwrap();
        let inbox = owners::inbox(&db, &mia).await.unwrap();
        assert_eq!(inbox.len(), 1);
        assert!(inbox[0].can_take);
        assert!(
            owners::take_over(&db, &frank, acme.object_id)
                .await
                .is_err()
        );
        owners::take_over(&db, &mia, acme.object_id).await.unwrap();
        // The entry stays, now as something mia owns.
        let ib = owners::inbox(&db, &mia).await.unwrap();
        assert_eq!(ib.len(), 1);
        assert!(ib[0].is_owner && !ib[0].pending);
        let l = leaf(&db, &mia, acme.id).await.unwrap();
        assert_eq!(l.owner_name.as_deref(), Some("mia"));
        assert!(has(&l.object_rights, "hand-over"));
        assert!(!has(
            &object_rights(&db, &sophie, acme.object_id).await.unwrap(),
            "hand-over"
        ));

        // Only administrators set the owner directly.
        assert!(matches!(
            owners::set_owner(&db, &sophie, globex.object_id, sophie.user_id.unwrap()).await,
            Err(AppError::Forbidden(_))
        ));
        owners::set_owner(&db, &admin, globex.object_id, mia.user_id.unwrap())
            .await
            .unwrap();
        // The new owner finds it in their inbox, as a notice to dismiss.
        let ib = owners::inbox(&db, &mia).await.unwrap();
        assert_eq!(ib.len(), 2);
        assert_eq!(ib[0].task, "owner-set");
        // Removing an entry leaves the object alone.
        for e in &ib {
            owners::dismiss(&db, &mia, e.notice_id).await.unwrap();
        }
        assert!(owners::inbox(&db, &mia).await.unwrap().is_empty());
        assert!(object_rights(&db, &admin, globex.object_id).await.is_ok());

        // mia hands ACME back to sophie, who moves it from her inbox into a
        // Customers folder: it leaves Sales; its entry takes the folder's
        // policy, the document keeps its own.
        owners::hand_over(&db, &mia, acme.object_id, sophie.user_id.unwrap())
            .await
            .unwrap();
        let entry = owners::inbox(&db, &sophie).await.unwrap().remove(0);
        assert!(matches!(
            owners::move_from_inbox(&db, &sophie, entry.notice_id, company, false).await,
            Err(AppError::Forbidden(_))
        ));
        owners::take_over(&db, &sophie, acme.object_id)
            .await
            .unwrap();
        let customers = tree_root(&db, &sophie, "Customers").await;
        let target = children(&db, &sophie, customers).await.unwrap().remove(0);
        // She may not change its policy, so may not give it the folder's.
        assert!(!owners::inbox(&db, &sophie).await.unwrap()[0].can_change_policy);
        assert!(matches!(
            owners::move_from_inbox(&db, &sophie, entry.notice_id, target.id, true).await,
            Err(AppError::Forbidden(_))
        ));
        // The document has a policy other than the folder's.
        let before: Uuid = sqlx::query_scalar(
            "update objects set acl_id = (select id from objects \
             where kind = 'acl' and name = 'Everyone reads') where id = $1 returning acl_id",
        )
        .bind(acme.object_id)
        .fetch_one(&db)
        .await
        .unwrap();
        let moved = owners::move_from_inbox(&db, &sophie, entry.notice_id, target.id, false)
            .await
            .unwrap();
        assert_eq!(moved.node_id, target.id);
        let places: i64 = sqlx::query_scalar("select count(*) from leaves where object_id = $1")
            .bind(acme.object_id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(places, 1);
        assert_eq!(moved.acl_id, target.acl_id);
        assert_eq!(moved.object_acl_id, Some(before));
        assert_ne!(before, target.acl_id);
        // Once the owner may change its policy, she gives it the folder's.
        sqlx::query(
            "insert into aces (acl_id, position, principal_id, rights) \
             select $1, max(position) + 1, $2, array['change-policy'] from aces where acl_id = $1",
        )
        .bind(before)
        .bind(crate::access::OWNER_ROLE)
        .execute(&db)
        .await
        .unwrap();
        let entry = owners::inbox(&db, &sophie).await.unwrap().remove(0);
        assert!(entry.can_change_policy);
        let moved = owners::move_from_inbox(&db, &sophie, entry.notice_id, target.id, true)
            .await
            .unwrap();
        assert_eq!(moved.object_acl_id, Some(target.acl_id));
        // Policies, groups and roles have owners too.
        let sales_acl: Uuid =
            sqlx::query_scalar("select id from objects where kind = 'acl' and name = 'Sales team'")
                .fetch_one(&db)
                .await
                .unwrap();
        owners::set_owner(&db, &admin, sales_acl, mia.user_id.unwrap())
            .await
            .unwrap();

        // A form cannot have an owner field.
        let bad = add_object(
            &db,
            &admin,
            company,
            "form-definition",
            "Bad",
            Content::Form(serde_json::json!({ "type": "object", "properties": { "owner": {} } })),
        )
        .await;
        assert!(matches!(bad, Err(AppError::BadRequest(_))));
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn administrators_manage_users_and_roles(db: PgPool) {
        use crate::users;
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sophie = as_user(&db, "sophie").await;
        let mia = as_user(&db, "mia").await;

        // Only administrators add users; each user is a principal too.
        assert!(matches!(
            users::create(&db, &sophie, "tom", "password1").await,
            Err(AppError::Forbidden(_))
        ));
        let tom = users::create(&db, &admin, "tom", "password1")
            .await
            .unwrap();
        let p: i64 =
            sqlx::query_scalar("select count(*) from principals where id = $1 and kind = 'user'")
                .bind(tom)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(p, 1);

        // tom owns something: deleting him needs an heir.
        let root = tree_root(&db, &admin, "Company").await;
        let n = note(&db, root, "Tom's note").await;
        crate::owners::set_owner(&db, &admin, n.object_id, tom)
            .await
            .unwrap();
        assert!(matches!(
            users::delete(&db, &admin, tom, None).await,
            Err(AppError::Conflict(_))
        ));
        users::delete(&db, &admin, tom, admin.user_id)
            .await
            .unwrap();
        let left: i64 = sqlx::query_scalar("select count(*) from principals where id = $1")
            .bind(tom)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(left, 0, "the principal goes with the user");
        // Nobody deletes the last administrator.
        let admin_id = admin.user_id.unwrap();
        assert!(
            users::delete(&db, &as_user(&db, "admin").await, admin_id, None)
                .await
                .is_err()
        );

        // Roles are for administrators; mia manages the Sales group.
        let approver: Uuid =
            sqlx::query_scalar("select object_id from principals where role_key = 'approver'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert!(matches!(
            crate::groups::delete_group(&db, &mia, approver).await,
            Err(AppError::Forbidden(_)) | Err(AppError::NotFound(_))
        ));
        let sales: Uuid = sqlx::query_scalar(
            "select object_id from principals where kind = 'group' and name = 'Sales'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let members = [sophie.user_id.unwrap(), mia.user_id.unwrap()];
        crate::groups::update_group(&db, &mia, sales, None, Some(&members))
            .await
            .unwrap();
        assert!(matches!(
            crate::groups::update_group(&db, &sophie, sales, None, Some(&members[..1])).await,
            Err(AppError::Forbidden(_))
        ));
    }

    #[sqlx::test]
    async fn the_scripted_sample_workflows_work(db: PgPool) {
        use crate::runs::{attach, start, step, view};
        seeded(&db).await;
        let u = |n: &'static str| {
            let db = db.clone();
            async move { as_user(&db, n).await }
        };
        let (saul, mia, frank, francis, fmungo, peter, sally) = (
            u("saul").await,
            u("mia").await,
            u("frank").await,
            u("francis").await,
            u("fmungo").await,
            u("peter").await,
            u("sally").await,
        );
        let id_of = |sql: &'static str, name: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(sql)
                    .bind(name)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let node = "select id from nodes where name = $1";
        let wf = "select id from objects where type = 'workflow-definition' and name = $1";
        let (requests, invoices) = (
            id_of(node, "Requests").await,
            id_of(node, "Supplier invoices").await,
        );
        let main = |run: Uuid| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, Uuid>(
                    "select main_form from workflow_runs where run_id = $1",
                )
                .bind(run)
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };
        let data = |run: Uuid| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, serde_json::Value>(
                    "select o.form_data from workflow_runs r join objects o on o.id = r.main_form \
                     where r.run_id = $1",
                )
                .bind(run)
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };
        let state = |run: Uuid| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, String>("select state from workflow_runs where run_id = $1")
                    .bind(run)
                    .fetch_one(&db)
                    .await
                    .unwrap()
            }
        };
        let err = |r: AppResult<()>| match r {
            Err(e) => e.to_string(),
            Ok(()) => "it worked".into(),
        };
        let reason = Some(json!({ "reason": "the supplier sent a corrected invoice" }));

        // ---- Expense claim
        let expense = id_of(wf, "Expense claim").await;
        // Small, with a receipt: approved at once.
        let r = start(&db, &saul, requests, expense, "Taxi")
            .await
            .unwrap()
            .object_id;
        set_content(
            &db,
            &saul,
            main(r).await,
            json!({ "amount": 18.5, "description": "Taxi", "receipt": true }),
        )
        .await
        .unwrap();
        // Only who started it submits it.
        assert!(err(step(&db, &mia, r, "submit", None, None).await).contains("not offered"));
        step(&db, &saul, r, "submit", None, None).await.unwrap();
        assert_eq!(state(r).await, "approved");
        let d = data(r).await;
        assert_eq!(
            (d["employee"].as_str(), d["approvals_visible"].as_bool()),
            (saul.user_id.map(|u| u.to_string()).as_deref(), Some(true))
        );
        // Without a receipt above 25 EUR the script says why.
        let r = start(&db, &saul, requests, expense, "Hotel")
            .await
            .unwrap()
            .object_id;
        set_content(
            &db,
            &saul,
            main(r).await,
            json!({ "amount": 7200, "description": "Booth" }),
        )
        .await
        .unwrap();
        let e = err(step(&db, &saul, r, "submit", None, None).await);
        assert!(
            e.starts_with("Submit: Above 25 EUR a receipt is needed"),
            "{e}"
        );
        set_content(
            &db,
            &saul,
            main(r).await,
            json!({ "amount": 7200, "description": "Booth", "receipt": true }),
        )
        .await
        .unwrap();
        step(&db, &saul, r, "submit", None, None).await.unwrap();
        assert_eq!(state(r).await, "waiting");
        // Saul does not approve his own claim; the run's screen does not offer it.
        let v = view(&db, &saul, r).await.unwrap();
        let shown = serde_json::to_value(&v).unwrap();
        assert!(!shown["actions"].to_string().contains("approve"), "{shown}");
        // A manager: above 1,000 EUR it goes on to Finance.
        step(&db, &mia, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "finance");
        // Mia is not in Finance.
        assert!(err(step(&db, &mia, r, "approve", None, None).await).contains("not offered"));
        // Above 5,000 EUR two people of Finance.
        step(&db, &frank, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "finance");
        assert!(err(step(&db, &frank, r, "approve", None, None).await).contains("not offered"));
        step(&db, &francis, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "approved");
        assert_eq!(data(r).await["approvals"], "mia, frank, francis");
        // The sample run: 1,840 EUR, the manager, then one of Finance.
        // fmungo is both: who approved as the manager does not approve for
        // Finance too.
        let r = id_of(
            "select id from objects where name = $1",
            "Trade fair Vienna",
        )
        .await;
        step(&db, &saul, r, "submit", None, None).await.unwrap();
        step(&db, &fmungo, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "finance");
        assert!(err(step(&db, &fmungo, r, "approve", None, None).await).contains("not offered"));
        step(&db, &frank, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "approved");

        // ---- Leave request
        let mia_id = mia.user_id;
        let r = id_of(
            "select id from objects where name = $1",
            "Leave peter January",
        )
        .await;
        // Peter picks the manager.
        step(&db, &peter, r, "submit", None, mia_id).await.unwrap();
        assert_eq!(state(r).await, "manager");
        let d = data(r).await;
        assert_eq!(
            (d["days"].as_i64(), d["employee"].as_str()),
            (Some(10), peter.user_id.map(|u| u.to_string()).as_deref())
        );
        // Only managers approve, and the script says so; 10 days of annual
        // leave need no payroll check.
        let e = err(step(&db, &frank, r, "approve", None, None).await);
        assert!(
            e.contains("not offered now: A manager approves leave."),
            "{e}"
        );
        let v = view(&db, &frank, r).await.unwrap();
        assert_eq!(
            v.not_offered
                .iter()
                .map(|n| (n.key.as_str(), n.why.join(" ")))
                .collect::<Vec<_>>(),
            [("approve", "A manager approves leave.".to_string())]
        );
        step(&db, &mia, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "approved");
        // Unpaid: Finance too. Dates on a weekend, or the wrong way round, are refused.
        let leave = id_of(wf, "Leave request").await;
        let r = start(&db, &peter, requests, leave, "Unpaid")
            .await
            .unwrap()
            .object_id;
        let f = main(r).await;
        set_content(
            &db,
            &peter,
            f,
            json!({ "kind": "Unpaid", "first_day": "2027-02-06", "last_day": "2027-02-07" }),
        )
        .await
        .unwrap();
        assert!(
            err(step(&db, &peter, r, "submit", None, mia_id).await).contains("all on a weekend")
        );
        set_content(
            &db,
            &peter,
            f,
            json!({ "kind": "Unpaid", "first_day": "2027-02-10", "last_day": "2027-02-08" }),
        )
        .await
        .unwrap();
        assert!(
            err(step(&db, &peter, r, "submit", None, mia_id).await).contains("before the first")
        );
        // Over a leap day and a weekend: 2028-02-28 (Monday) to 2028-03-03 (Friday).
        set_content(
            &db,
            &peter,
            f,
            json!({ "kind": "Unpaid", "first_day": "2028-02-28", "last_day": "2028-03-03" }),
        )
        .await
        .unwrap();
        step(&db, &peter, r, "submit", None, mia_id).await.unwrap();
        assert_eq!(data(r).await["days"], 5);
        step(&db, &mia, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "payroll");
        // The step keeps what the script explained about its result.
        let steps = view(&db, &peter, r).await.unwrap().steps;
        assert!(steps.last().unwrap().explained[0].contains("goes to Finance for the payroll"));
        // "Payroll check" put the run and its form under Payroll, where only
        // Finance approves.
        let policy_of = |id: Uuid| {
            let db = db.clone();
            async move {
                sqlx::query_scalar::<_, String>(
                    "select a.name from objects o join objects a on a.id = o.acl_id where o.id = $1",
                )
                .bind(id)
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };
        assert_eq!(policy_of(r).await, "Payroll");
        assert_eq!(policy_of(f).await, "Payroll");
        assert!(err(step(&db, &mia, r, "approve", None, None).await).contains("may not do"));
        let steps = view(&db, &peter, r).await.unwrap().steps;
        let last = steps.last().unwrap();
        assert!(last.switched_policy);
        assert_eq!(last.policy.as_deref(), Some("Payroll"));
        step(&db, &frank, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "approved");
        // Four eyes: fmungo, a manager in Finance, approves as the manager
        // and then may not approve the payroll check as well.
        let r = start(&db, &peter, requests, leave, "Four eyes")
            .await
            .unwrap()
            .object_id;
        set_content(
            &db,
            &peter,
            main(r).await,
            json!({ "kind": "Unpaid", "first_day": "2027-03-29", "last_day": "2027-04-02" }),
        )
        .await
        .unwrap();
        step(&db, &peter, r, "submit", None, fmungo.user_id)
            .await
            .unwrap();
        // Easter Monday is a public holiday in the sample settings.
        assert_eq!(data(r).await["days"], 4);
        step(&db, &fmungo, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "payroll");
        assert!(err(step(&db, &fmungo, r, "approve", None, None).await).contains("not offered"));
        step(&db, &frank, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "approved");

        // Started elsewhere, a leave request is under Requests all the same,
        // as Production lets its people change policies; its place in the
        // folder keeps the folder's policy.
        let production = id_of(node, "Production").await;
        let r = start(&db, &peter, production, leave, "Elsewhere")
            .await
            .unwrap();
        assert_eq!(policy_of(r.object_id).await, "Requests");
        assert_eq!(policy_of(main(r.object_id).await).await, "Requests");
        let leaf_policy: String = sqlx::query_scalar(
            "select a.name from leaves l join objects a on a.id = l.acl_id where l.id = $1",
        )
        .bind(r.id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(leaf_policy, "Production public");
        assert!(view(&db, &peter, r.object_id).await.unwrap().steps[0].switched_policy);
        // Purchases lets nobody change policies: no leave request starts there.
        let purchases = id_of(node, "Purchases").await;
        let e = start(&db, &peter, purchases, leave, "Nope")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("starts under the policy “Requests”"), "{e}");

        // A step whose policy switch is not allowed is refused, whole.
        let r = r.object_id;
        set_content(
            &db,
            &peter,
            main(r).await,
            json!({ "kind": "Unpaid", "first_day": "2027-03-01", "last_day": "2027-03-02" }),
        )
        .await
        .unwrap();
        step(&db, &peter, r, "submit", None, mia_id).await.unwrap();
        sqlx::query(
            "update aces set rights = array_remove(rights, 'change-policy'), policy_targets = null \
             where acl_id = (select id from objects where name = 'Requests' and kind = 'acl') \
             and 'approve' = any(rights)",
        )
        .execute(&db)
        .await
        .unwrap();
        let e = err(step(&db, &mia, r, "approve", None, None).await);
        assert!(e.contains("puts the run under the policy “Payroll”"), "{e}");
        assert_eq!(state(r).await, "manager");
        assert_eq!(policy_of(r).await, "Requests");

        // ---- Supplier invoice
        let r = id_of(
            "select id from objects where name = $1",
            "Office Depot 2026-3317",
        )
        .await;
        step(&db, &frank, r, "match", None, None).await.unwrap();
        assert_eq!(state(r).await, "approval");
        // Matching relates the invoice to the order it bills, and the step
        // says so in the run's history.
        let desk = id_of(
            "select main_form from workflow_runs r join objects o on o.id = r.run_id where o.name = $1",
            "Desk for Sally",
        )
        .await;
        let office_depot = main(r).await;
        let rels = |of: Uuid| {
            let db = db.clone();
            async move {
                sqlx::query_as::<_, (String, Uuid)>(
                    "select kind, to_id from relations where from_id = $1 order by created_at",
                )
                .bind(of)
                .fetch_all(&db)
                .await
                .unwrap()
            }
        };
        assert_eq!(rels(office_depot).await, [("bills".to_string(), desk)]);
        let v = serde_json::to_value(view(&db, &frank, r).await.unwrap()).unwrap();
        let did = &v["steps"].as_array().unwrap().last().unwrap()["relations"];
        assert_eq!(did[0]["do"], "relate");
        assert_eq!(did[0]["title"], "bills");
        assert_eq!(did[0]["to"]["id"], desk.to_string());
        assert!(did[0]["to"]["name"].is_string(), "{did}");
        let note = data(r).await["match_note"].as_str().unwrap().to_string();
        assert!(
            note.starts_with("Invoiced 349.00 EUR; ordered 349.00 EUR in Desk for Sally"),
            "{note}"
        );
        // Who matched it does not approve it.
        assert!(err(step(&db, &frank, r, "approve", None, None).await).contains("not offered"));
        step(&db, &francis, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "approved");
        assert_eq!(data(r).await["approved_by"], "francis");
        // One that differs: clarified twice, escalated the third time.
        let invoice = id_of(wf, "Supplier invoice").await;
        let r = start(&db, &frank, invoices, invoice, "Big")
            .await
            .unwrap()
            .object_id;
        set_content(
            &db,
            &frank,
            main(r).await,
            json!({ "supplier": "X", "number": "1", "amount": 400 }),
        )
        .await
        .unwrap();
        // Nothing attached: nothing to match against.
        assert!(err(step(&db, &frank, r, "match", None, None).await).contains("not offered"));
        let order = id_of("select main_form from workflow_runs r join objects o on o.id = r.run_id where o.name = $1", "Desk for Sally").await;
        attach(&db, &frank, r, order).await.unwrap();
        let big = main(r).await;
        for round in 1..=3 {
            if round == 2 {
                // Another order in place of the first; what it belongs to,
                // the invoice belongs to as well. Frank may read the price
                // list but not relate it: the step is refused, and changes
                // nothing.
                crate::runs::detach(&db, &frank, r, order).await.unwrap();
                attach(&db, &frank, r, office_depot).await.unwrap();
                let price_list = id_of(
                    "select id from objects where name = $1",
                    "Price list 2026.csv",
                )
                .await;
                let sys = Actor::system();
                let to_list = crate::relations::relate(
                    &db,
                    &sys,
                    &crate::relations::NewRelation {
                        kind: "belongs-to".into(),
                        from_id: office_depot,
                        to_id: price_list,
                    },
                )
                .await
                .unwrap();
                let e = err(step(&db, &frank, r, "match", None, None).await);
                assert!(
                    e.contains("cannot change a relation") && e.contains("Relate"),
                    "{e}"
                );
                assert_eq!(state(r).await, "received");
                assert_eq!(rels(big).await, [("bills".to_string(), order)]);
                crate::relations::unrelate(&db, &sys, to_list.id)
                    .await
                    .unwrap();
            }
            step(&db, &frank, r, "match", None, None).await.unwrap();
            assert_eq!(state(r).await, "clarify");
            // It bills what is attached now, and nothing twice.
            let now = if round == 1 { order } else { office_depot };
            assert_eq!(rels(big).await, [("bills".to_string(), now)]);
            // Sally is not in Finance.
            assert!(
                step(&db, &sally, r, "clarified", reason.clone(), None)
                    .await
                    .is_err()
            );
            step(&db, &frank, r, "clarified", reason.clone(), None)
                .await
                .unwrap();
            let want = if round < 3 { "received" } else { "escalated" };
            assert_eq!(state(r).await, want);
        }
        assert!(
            data(r).await["match_note"]
                .as_str()
                .unwrap()
                .starts_with("Clarification 3 of 3")
        );
        // Escalated: managers only.
        assert!(err(step(&db, &francis, r, "approve", None, None).await).contains("not offered"));
        step(&db, &mia, r, "approve", None, None).await.unwrap();
        assert_eq!(state(r).await, "approved");
    }

    #[sqlx::test]
    async fn a_linked_directory_follows_changes(db: PgPool) {
        use crate::link::Link;
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let dir = std::env::temp_dir().join(format!("officia-link-{}", Uuid::new_v4()));
        let link = Link::start(&db, dir.clone(), "Company", false)
            .await
            .unwrap();
        let dir = dir.canonicalize().unwrap();
        let wf = dir.join("Workflows/Purchase approval.workflow.json");
        let reason = dir.join("Workflows/Reason for a decision.action-form.json");
        assert!(wf.exists() && reason.exists());
        assert!(dir.join("_folder.json").exists());
        // The sample's definitions have the same ids in every database.
        let meta = std::fs::read_to_string(dir.join("Forms/Purchase request.form.json.meta.json"))
            .unwrap();
        let id = crate::dev::sample_id("form-definition", "Purchase request");
        assert!(meta.contains(&id.to_string()), "{meta}");
        // Somebody's file that is not a definition is left alone.
        std::fs::write(dir.join("README.md"), "mine").unwrap();

        // A save is written out.
        let (leaf_id, form_id): (Uuid, Uuid) = sqlx::query_as(
            "select l.id, l.object_id from leaves l where l.name = 'Reason for a decision'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let form = |title: &str| {
            json!({ "title": title, "type": "object",
                    "properties": { "reason": { "title": "Reason", "type": "string" } } })
        };
        set_content(&db, &admin, form_id, form("Why"))
            .await
            .unwrap();
        assert!(link.write_out(&db).await.is_empty());
        assert!(
            std::fs::read_to_string(&reason)
                .unwrap()
                .contains("\"Why\"")
        );

        // Changed on disk, as by a git pull: a save does not overwrite it.
        let pulled = std::fs::read_to_string(&reason)
            .unwrap()
            .replace("\"Why\"", "\"Pulled\"");
        std::fs::write(&reason, &pulled).unwrap();
        set_content(&db, &admin, form_id, form("Mine"))
            .await
            .unwrap();
        let told = link.write_out(&db).await;
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(
            told[0].contains("import from the linked directory"),
            "{}",
            told[0]
        );
        assert_eq!(std::fs::read_to_string(&reason).unwrap(), pulled);
        // Said once; the state shows it until it is solved.
        assert!(link.write_out(&db).await.is_empty());
        assert_eq!(link.status().await.blocked.len(), 1);

        // Importing takes the file; then saves are written again.
        let r = link.import(&db, &admin, false).await.unwrap();
        let it = r.items.iter().find(|i| i.id == Some(form_id)).unwrap();
        assert!(it.changed_here && it.status == "changed", "{it:?}");
        let r = link.import(&db, &admin, true).await.unwrap();
        assert!(r.applied, "{:?}", r.items);
        assert!(link.write_out(&db).await.is_empty());
        assert!(link.status().await.blocked.is_empty());
        let title: String =
            sqlx::query_scalar("select form_data->>'title' from objects where id = $1")
                .bind(form_id)
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(title, "Pulled");
        set_content(&db, &admin, form_id, form("Again"))
            .await
            .unwrap();
        assert!(link.write_out(&db).await.is_empty());
        assert!(
            std::fs::read_to_string(&reason)
                .unwrap()
                .contains("\"Again\"")
        );

        // A rename moves the file; a removed item takes its files away.
        rename_leaf(&db, &admin, leaf_id, "Reason").await.unwrap();
        assert!(link.write_out(&db).await.is_empty());
        let renamed = dir.join("Workflows/Reason.action-form.json");
        assert!(renamed.exists() && !reason.exists());
        delete_leaf(&db, &admin, leaf_id).await.unwrap();
        assert!(link.write_out(&db).await.is_empty());
        assert!(!renamed.exists());
        assert!(
            !dir.join("Workflows/Reason.action-form.json.meta.json")
                .exists()
        );
        assert!(dir.join("README.md").exists());

        // A new database is filled from the directory: here, a folder that
        // does not exist yet.
        let copy = Link::start(&db, dir.clone(), "Mirror/Definitions", true)
            .await
            .unwrap();
        let mirror = copy.folder();
        let l = listing(&db, &admin, mirror, false).await.unwrap();
        let names = names(&l.nodes, |n| n.name.as_str());
        assert!(names.contains(&"Workflows".to_string()), "{names:?}");
        let placed: bool = sqlx::query_scalar(
            "select exists (select 1 from leaves l join nodes n on n.id = l.node_id \
             where n.parent_id = $1 and n.name = 'Forms' and l.object_id = $2)",
        )
        .bind(mirror)
        .bind(id)
        .fetch_one(&db)
        .await
        .unwrap();
        assert!(placed);
        // An existing database is not read at start.
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            Link::start(&db, dir.clone(), "Nowhere", false)
                .await
                .is_err()
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[sqlx::test]
    async fn definitions_go_out_and_come_back(db: PgPool) {
        use crate::exchange::{export, import, unzip};
        seeded(&db).await;
        let admin = as_user(&db, "admin").await;
        let sally = as_user(&db, "sally").await;
        let company = tree_root(&db, &admin, "Company").await;
        let (name, zip) = export(&db, &admin, company).await.unwrap();
        assert_eq!(name, "Company.zip");
        let mut files = unzip(&zip, crate::exchange::limits(&db).await.unwrap()).unwrap();
        let has = |files: &[(String, String)], p: &str| files.iter().any(|(f, _)| f == p);
        assert!(has(&files, "Workflows/Purchase approval.workflow.json"));
        assert!(has(
            &files,
            "Workflows/Purchase approval.workflow.json.meta.json"
        ));
        assert!(has(&files, "Forms/_folder.json"));
        assert!(has(&files, "Relation kinds/belongs to _ has.relation.json"));
        // Groups go by name.
        let wf = files
            .iter()
            .find(|(f, _)| f.ends_with(".workflow.json"))
            .unwrap();
        assert!(
            wf.1.contains("\"handover\": \"Approval authority\""),
            "{}",
            wf.1
        );

        // Back as it is: nothing changes.
        let r = import(&db, &admin, company, files.clone(), false)
            .await
            .unwrap();
        assert_eq!(r.errors, 0, "{:?}", r.items);
        assert!(
            r.items.iter().all(|i| i.status == "unchanged"),
            "{:?}",
            r.items
        );
        assert!(r.missing.is_empty());

        // A changed form, a new script; one object changed in Officia too.
        let form = files
            .iter_mut()
            .find(|(f, _)| f == "Forms/Purchase request.form.json")
            .unwrap();
        form.1 = form.1.replace("Requested by", "Asked by");
        let form_id: Uuid = {
            let m = &files
                .iter()
                .find(|(f, _)| f == "Forms/Purchase request.form.json.meta.json")
                .unwrap()
                .1;
            serde_json::from_str::<serde_json::Value>(m).unwrap()["id"]
                .as_str()
                .unwrap()
                .parse()
                .unwrap()
        };
        let script = Uuid::new_v4();
        files.push((
            "Workflows/Limit.star".into(),
            "def offered(run):\n    return True\n".into(),
        ));
        files.push((
            "Workflows/Limit.star.meta.json".into(),
            json!({"id": script, "type": "workflow-script", "name": "Limit", "policy": "Everyone reads"}).to_string(),
        ));
        set_content(
            &db,
            &admin,
            form_id,
            json!({"title": "Edited here", "type": "object", "properties": {}}),
        )
        .await
        .unwrap();
        // Without the right to import, nothing.
        assert!(matches!(
            import(&db, &sally, company, files.clone(), false).await,
            Err(AppError::Forbidden(_))
        ));
        let r = import(&db, &admin, company, files.clone(), false)
            .await
            .unwrap();
        let item = |p: &str| r.items.iter().find(|i| i.path == p).unwrap();
        assert_eq!(item("Workflows/Limit.star").status, "new");
        let f = item("Forms/Purchase request.form.json");
        assert!(f.status == "changed" && f.changed_here, "{f:?}");
        // A preview changes nothing.
        assert!(object_rights(&db, &admin, script).await.is_err());
        let r = import(&db, &admin, company, files.clone(), true)
            .await
            .unwrap();
        assert!(r.applied);
        let text: String = sqlx::query_scalar("select form_data::text from objects where id = $1")
            .bind(form_id)
            .fetch_one(&db)
            .await
            .unwrap();
        assert!(text.contains("Asked by"));
        assert_eq!(
            placements(&db, &admin, script).await.unwrap()[0].path,
            "Company / Workflows"
        );

        // A file gone is reported, never deleted; a broken file stops it all.
        files.retain(|(f, _)| !f.starts_with("Workflows/Limit.star"));
        files.push(("Forms/Bad.form.json".into(), "{".into()));
        files.push((
            "Forms/Bad.form.json.meta.json".into(),
            json!({"id": Uuid::new_v4(), "type": "form-definition", "name": "Bad"}).to_string(),
        ));
        let r = import(&db, &admin, company, files, true).await.unwrap();
        assert!(!r.applied && r.errors == 1);
        assert_eq!(r.missing.len(), 1);
        assert_eq!(r.missing[0].id, script);

        // Relation kinds go out and come back too, checked as they come.
        let (_, zip) = export(&db, &admin, company).await.unwrap();
        let mut files = unzip(&zip, crate::exchange::limits(&db).await.unwrap()).unwrap();
        let kind = files
            .iter_mut()
            .find(|(f, _)| f == "Relation kinds/belongs to _ has.relation.json")
            .unwrap();
        kind.1 = kind
            .1
            .replace("under a contract", "under a framework contract");
        let r = import(&db, &admin, company, files.clone(), true)
            .await
            .unwrap();
        assert_eq!(r.errors, 0, "{:?}", r.items);
        assert!(
            crate::relations::kind(&db, &admin, "belongs-to")
                .await
                .unwrap()
                .description
                .contains("framework contract")
        );
        let kind = files
            .iter_mut()
            .find(|(f, _)| f == "Relation kinds/belongs to _ has.relation.json")
            .unwrap();
        kind.1 = kind.1.replace("\"belongs-to\"", "\"belongs\"");
        let r = import(&db, &admin, company, files, false).await.unwrap();
        assert_eq!(r.errors, 1);
        let bad = r.items.iter().find(|i| i.status == "error").unwrap();
        assert!(
            bad.notes.iter().any(|n| n.contains("keeps its name")),
            "{bad:?}"
        );
    }

    #[sqlx::test]
    async fn the_trash_rolls_back_hand_overs(db: PgPool) {
        use crate::{owners, runs, trash};
        seeded(&db).await;
        let (peter, mia, admin) = (
            as_user(&db, "peter").await,
            as_user(&db, "mia").await,
            as_user(&db, "admin").await,
        );
        let requests: Uuid = sqlx::query_scalar("select id from nodes where name = 'Requests'")
            .fetch_one(&db)
            .await
            .unwrap();
        let leave: Uuid = sqlx::query_scalar(
            "select id from objects where type = 'workflow-definition' and name = 'Leave request'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let place = runs::start(&db, &peter, requests, leave, "Oops")
            .await
            .unwrap();
        let run = place.object_id;
        let form: Uuid =
            sqlx::query_scalar("select main_form from workflow_runs where run_id = $1")
                .bind(run)
                .fetch_one(&db)
                .await
                .unwrap();
        set_content(
            &db,
            &peter,
            form,
            serde_json::json!({ "kind": "Annual", "first_day": "2027-05-03", "last_day": "2027-05-04" }),
        )
        .await
        .unwrap();
        runs::step(&db, &peter, run, "submit", None, mia.user_id)
            .await
            .unwrap();
        assert_eq!(owners::inbox(&db, &mia).await.unwrap().len(), 2);

        // Deleting the run's only place puts it into the Trash and rolls
        // back the hand over of the run and of its form.
        delete_leaf(&db, &admin, place.id).await.unwrap();
        assert!(trash::contains(&db, run).await.unwrap());
        assert!(owners::inbox(&db, &mia).await.unwrap().is_empty());
        assert!(owners::take_over(&db, &mia, run).await.is_err());
        let t = trash::list(&db, &peter).await.unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!((t[0].name.as_str(), t[0].node_id), ("Oops", Some(requests)));
        assert!(t[0].can_put_back && t[0].is_owner);
        // Not in the Trash of someone who neither deleted nor owns it.
        assert!(trash::list(&db, &mia).await.unwrap().is_empty());
        assert!(trash::put_back(&db, &mia, run, requests).await.is_err());
        // What is in the Trash is not handed over.
        assert!(is_conflict(
            owners::hand_over(&db, &peter, run, mia.user_id.unwrap()).await
        ));

        // Put back, it can be handed over again; a hand over nobody took is
        // rolled back with Cancel and leaves the inbox.
        let back = trash::put_back(&db, &peter, run, requests).await.unwrap();
        assert!(!trash::contains(&db, run).await.unwrap());
        owners::hand_over(&db, &peter, run, mia.user_id.unwrap())
            .await
            .unwrap();
        assert_eq!(owners::inbox(&db, &mia).await.unwrap().len(), 1);
        owners::cancel(&db, &peter, run).await.unwrap();
        assert!(owners::inbox(&db, &mia).await.unwrap().is_empty());

        // Once taken over, deleting changes nothing about the owner.
        owners::hand_over(&db, &peter, run, mia.user_id.unwrap())
            .await
            .unwrap();
        owners::take_over(&db, &mia, run).await.unwrap();
        delete_leaf(&db, &admin, back.id).await.unwrap();
        let owner: Option<Uuid> = sqlx::query_scalar("select owner_id from objects where id = $1")
            .bind(run)
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(owner, mia.user_id);
        assert!(owners::inbox(&db, &mia).await.unwrap()[0].is_owner);
        // In the Trash of whoever deleted it and of the owner.
        assert_eq!(trash::list(&db, &mia).await.unwrap().len(), 1);
        assert_eq!(trash::list(&db, &admin).await.unwrap().len(), 1);
        assert!(trash::list(&db, &peter).await.unwrap().is_empty());

        // A deleted folder sends what had no other place into the Trash; an
        // object that has another place stays out of it.
        let scratch = create_tree(&db, &sys(), "Scratch").await.unwrap().root_id;
        let box_ = create_node(&db, &sys(), scratch, "Box").await.unwrap();
        let only = note(&db, box_.id, "only here").await;
        let twice = note(&db, box_.id, "also elsewhere").await;
        link_leaves(&db, &sys(), scratch, &[twice.id])
            .await
            .unwrap();
        delete_node(&db, &admin, box_.id).await.unwrap();
        assert!(trash::contains(&db, only.object_id).await.unwrap());
        assert!(!trash::contains(&db, twice.object_id).await.unwrap());
        let t = trash::list(&db, &admin).await.unwrap();
        let gone = t.iter().find(|i| i.object_id == only.object_id).unwrap();
        assert_eq!(gone.node_id, None);
        // Placed anywhere again, by any means, it leaves the Trash.
        link_object(&db, &admin, scratch, only.object_id, None)
            .await
            .unwrap();
        assert!(!trash::contains(&db, only.object_id).await.unwrap());
    }
}
