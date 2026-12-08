//! The tree store: a forest of trees whose nodes hold leaves, and each leaf
//! points at an object.
//!
//! Nodes form an adjacency list (`parent_id`). Moving a node is one update;
//! paths and subtrees come from recursive queries. The database guards the
//! structure: a node's parent is in the same tree, each tree has one root, and
//! a node cannot move into its own subtree (trigger `nodes_check_move`).

use serde::Serialize;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::error::{AppError, AppResult};

/// Columns of a [`Node`], for a query over `nodes n`.
macro_rules! node_cols {
    () => {
        "n.id, n.tree_id, n.parent_id, n.name, n.created_at, \
         (select count(*) from nodes c where c.parent_id = n.id) as child_count, \
         (select count(*) from leaves x where x.node_id = n.id) as leaf_count"
    };
}

/// Columns of a [`Leaf`], for a query over `leaves l join objects o`.
macro_rules! leaf_cols {
    () => {
        "l.id, l.node_id, l.object_id, l.name, o.type as object_type, o.kind::text as kind, \
         o.content_type, \
         coalesce(octet_length(o.bytes), octet_length(o.text_content), \
                  octet_length(o.form_data::text))::bigint as size, \
         o.updated_at, \
         (select count(*) from leaves x where x.object_id = l.object_id) as link_count"
    };
}

#[derive(Debug, Serialize, FromRow)]
pub struct Tree {
    pub id: Uuid,
    pub root_id: Uuid,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Node {
    pub id: Uuid,
    pub tree_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub child_count: i64,
    pub leaf_count: i64,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Leaf {
    pub id: Uuid,
    pub node_id: Uuid,
    pub object_id: Uuid,
    pub name: String,
    pub object_type: String,
    pub kind: String,
    pub content_type: Option<String>,
    pub size: Option<i64>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    /// How many leaves, in any tree, point at the same object.
    pub link_count: i64,
    /// Path of the leaf's folder below the listed node, in deep listings.
    pub folder: Option<String>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct Crumb {
    pub id: Uuid,
    pub name: String,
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

/// What deleting a node would remove: its subfolders and the leaves in them.
#[derive(Debug, Serialize, FromRow)]
pub struct Stats {
    pub nodes: i64,
    pub leaves: i64,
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

pub async fn list_trees(db: &PgPool) -> AppResult<Vec<Tree>> {
    Ok(sqlx::query_as(
        "select t.id, r.id as root_id, r.name, t.created_at \
         from trees t join nodes r on r.tree_id = t.id and r.parent_id is null \
         order by lower(r.name), r.name, t.id",
    )
    .fetch_all(db)
    .await?)
}

pub async fn create_tree(db: &PgPool, name: &str) -> AppResult<Tree> {
    let name = clean_name(name)?;
    let mut tx = db.begin().await?;
    let (id, created_at): (Uuid, OffsetDateTime) =
        sqlx::query_as("insert into trees default values returning id, created_at")
            .fetch_one(&mut *tx)
            .await?;
    let root_id: Uuid =
        sqlx::query_scalar("insert into nodes (tree_id, name) values ($1, $2) returning id")
            .bind(id)
            .bind(&name)
            .fetch_one(&mut *tx)
            .await?;
    tx.commit().await?;
    Ok(Tree {
        id,
        root_id,
        name,
        created_at,
    })
}

/// Deletes a tree with all its nodes and leaves. Objects stay.
pub async fn delete_tree(db: &PgPool, id: Uuid) -> AppResult<()> {
    let done = sqlx::query("delete from trees where id = $1")
        .bind(id)
        .execute(db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound("no such tree".into()));
    }
    Ok(())
}

pub async fn node(db: &PgPool, id: Uuid) -> AppResult<Node> {
    sqlx::query_as(concat!(
        "select ",
        node_cols!(),
        " from nodes n where n.id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::NotFound("no such folder".into()))
}

/// The subfolders of a node, sorted by name.
pub async fn children(db: &PgPool, id: Uuid) -> AppResult<Vec<Node>> {
    Ok(sqlx::query_as(concat!(
        "select ",
        node_cols!(),
        " from nodes n where n.parent_id = $1 order by lower(n.name), n.name, n.id"
    ))
    .bind(id)
    .fetch_all(db)
    .await?)
}

/// Names from the root down to and including the node.
pub async fn path(db: &PgPool, id: Uuid) -> AppResult<Vec<Crumb>> {
    Ok(sqlx::query_as(
        "with recursive up as ( \
             select id, parent_id, name, 0 as depth from nodes where id = $1 \
             union all \
             select n.id, n.parent_id, n.name, up.depth + 1 from nodes n join up on n.id = up.parent_id \
         ) select id, name from up order by depth desc",
    )
    .bind(id)
    .fetch_all(db)
    .await?)
}

/// The leaves of a node; with `deep`, also those of all its subfolders.
pub async fn leaves(db: &PgPool, id: Uuid, deep: bool) -> AppResult<Vec<Leaf>> {
    let q = if deep {
        concat!(
            "with recursive sub as ( \
                 select id, null::text as folder from nodes where id = $1 \
                 union all \
                 select n.id, coalesce(sub.folder || ' / ', '') || n.name \
                 from nodes n join sub on n.parent_id = sub.id \
             ) select ",
            leaf_cols!(),
            ", sub.folder from leaves l join sub on sub.id = l.node_id \
             join objects o on o.id = l.object_id \
             order by sub.folder nulls first, lower(l.name), l.name, l.id"
        )
    } else {
        concat!(
            "select ",
            leaf_cols!(),
            ", null::text as folder from leaves l join objects o on o.id = l.object_id \
             where l.node_id = $1 order by lower(l.name), l.name, l.id"
        )
    };
    Ok(sqlx::query_as(q).bind(id).fetch_all(db).await?)
}

pub async fn listing(db: &PgPool, id: Uuid, deep: bool) -> AppResult<Listing> {
    let node = node(db, id).await?;
    Ok(Listing {
        path: path(db, id).await?,
        nodes: children(db, id).await?,
        leaves: leaves(db, id, deep).await?,
        node,
    })
}

pub async fn stats(db: &PgPool, id: Uuid) -> AppResult<Stats> {
    node(db, id).await?;
    Ok(sqlx::query_as(
        "with recursive sub as ( \
             select id from nodes where id = $1 \
             union all \
             select n.id from nodes n join sub on n.parent_id = sub.id \
         ) select (select count(*) from sub) - 1 as nodes, \
                  (select count(*) from leaves where node_id in (select id from sub)) as leaves",
    )
    .bind(id)
    .fetch_one(db)
    .await?)
}

pub async fn create_node(db: &PgPool, parent_id: Uuid, name: &str) -> AppResult<Node> {
    let name = clean_name(name)?;
    let parent = node(db, parent_id).await?;
    let id: Uuid = sqlx::query_scalar(
        "insert into nodes (tree_id, parent_id, name) values ($1, $2, $3) returning id",
    )
    .bind(parent.tree_id)
    .bind(parent_id)
    .bind(&name)
    .fetch_one(db)
    .await?;
    node(db, id).await
}

/// Renames a node. Renaming a root renames its tree.
pub async fn rename_node(db: &PgPool, id: Uuid, name: &str) -> AppResult<Node> {
    let name = clean_name(name)?;
    let done = sqlx::query("update nodes set name = $2 where id = $1")
        .bind(id)
        .bind(&name)
        .execute(db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound("no such folder".into()));
    }
    node(db, id).await
}

/// Deletes a node with its subtree and leaves. Objects stay.
pub async fn delete_node(db: &PgPool, id: Uuid) -> AppResult<()> {
    let n = node(db, id).await?;
    if n.parent_id.is_none() {
        return Err(AppError::Conflict(
            "the root of a tree cannot be deleted; delete the tree instead".into(),
        ));
    }
    sqlx::query("delete from nodes where id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// Moves nodes and leaves into `target`, all or nothing.
///
/// Leaves can move to any tree. Nodes move only within their own tree.
pub async fn move_items(
    db: &PgPool,
    target: Uuid,
    node_ids: &[Uuid],
    leaf_ids: &[Uuid],
) -> AppResult<()> {
    let target_tree = node(db, target).await?.tree_id;
    let mut tx = db.begin().await?;
    for id in node_ids {
        let tree: Option<Uuid> = sqlx::query_scalar("select tree_id from nodes where id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
        match tree {
            None => {
                return Err(AppError::NotFound(
                    "a folder to move no longer exists".into(),
                ));
            }
            Some(t) if t != target_tree => {
                return Err(AppError::Conflict(
                    "folders can only be moved within their own tree".into(),
                ));
            }
            Some(_) => {}
        }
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
/// same names. Objects already in `target` are skipped. Returns how many new
/// leaves were made.
pub async fn link_leaves(db: &PgPool, target: Uuid, leaf_ids: &[Uuid]) -> AppResult<u64> {
    node(db, target).await?;
    let done = sqlx::query(
        "insert into leaves (node_id, object_id, name) \
         select $1, object_id, name from leaves where id = any($2) \
         on conflict (node_id, object_id) do nothing",
    )
    .bind(target)
    .bind(leaf_ids)
    .execute(db)
    .await?;
    Ok(done.rows_affected())
}

pub async fn leaf(db: &PgPool, id: Uuid) -> AppResult<Leaf> {
    sqlx::query_as(concat!(
        "select ",
        leaf_cols!(),
        ", null::text as folder from leaves l join objects o on o.id = l.object_id where l.id = $1"
    ))
    .bind(id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::NotFound("no such item".into()))
}

/// Places an existing object into a node. The name defaults to the object's.
pub async fn link_object(
    db: &PgPool,
    node_id: Uuid,
    object_id: Uuid,
    name: Option<&str>,
) -> AppResult<Leaf> {
    node(db, node_id).await?;
    let name = match name {
        Some(n) => clean_name(n)?,
        None => sqlx::query_scalar("select name from objects where id = $1")
            .bind(object_id)
            .fetch_optional(db)
            .await?
            .ok_or_else(|| AppError::NotFound("no such object".into()))?,
    };
    let id: Uuid = sqlx::query_scalar(
        "insert into leaves (node_id, object_id, name) values ($1, $2, $3) returning id",
    )
    .bind(node_id)
    .bind(object_id)
    .bind(&name)
    .fetch_one(db)
    .await?;
    leaf(db, id).await
}

pub async fn rename_leaf(db: &PgPool, id: Uuid, name: &str) -> AppResult<Leaf> {
    let name = clean_name(name)?;
    let done = sqlx::query("update leaves set name = $2 where id = $1")
        .bind(id)
        .bind(&name)
        .execute(db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound("no such item".into()));
    }
    leaf(db, id).await
}

/// Removes a leaf. The object stays, even if no other leaf points at it.
pub async fn delete_leaf(db: &PgPool, id: Uuid) -> AppResult<()> {
    let done = sqlx::query("delete from leaves where id = $1")
        .bind(id)
        .execute(db)
        .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::NotFound("no such item".into()));
    }
    Ok(())
}

/// Creates an object and places it into a node, in one transaction.
pub async fn add_object(
    db: &PgPool,
    node_id: Uuid,
    owner_id: Uuid,
    object_type: &str,
    name: &str,
    content: Content,
) -> AppResult<Leaf> {
    let name = clean_name(name)?;
    node(db, node_id).await?;
    let (kind, content_type, bytes, text, form) = match content {
        Content::Text(t) => (
            "text",
            Some("text/plain; charset=utf-8".to_string()),
            None,
            Some(t),
            None,
        ),
        Content::Form(v) => (
            "form",
            Some("application/json".to_string()),
            None,
            None,
            Some(v),
        ),
        Content::File {
            content_type,
            bytes,
        } => ("file", content_type, Some(bytes), None, None),
    };
    let mut tx = db.begin().await?;
    let object_id: Uuid = sqlx::query_scalar(
        "insert into objects (kind, type, name, owner_id, content_type, bytes, text_content, form_data) \
         values ($1::object_kind, $2, $3, $4, $5, $6, $7, $8) returning id",
    )
    .bind(kind)
    .bind(object_type)
    .bind(&name)
    .bind(owner_id)
    .bind(content_type)
    .bind(bytes)
    .bind(text)
    .bind(form)
    .fetch_one(&mut *tx)
    .await?;
    let leaf_id: Uuid = sqlx::query_scalar(
        "insert into leaves (node_id, object_id, name) values ($1, $2, $3) returning id",
    )
    .bind(node_id)
    .bind(object_id)
    .bind(&name)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    leaf(db, leaf_id).await
}

/// Every place, in every tree, where an object appears.
pub async fn placements(db: &PgPool, object_id: Uuid) -> AppResult<Vec<Placement>> {
    Ok(sqlx::query_as(
        "with recursive up as ( \
             select l.id as leaf_id, n.id as node_id, n.parent_id, n.name, n.tree_id, 0 as depth \
             from leaves l join nodes n on n.id = l.node_id where l.object_id = $1 \
             union all \
             select up.leaf_id, p.id, p.parent_id, p.name, up.tree_id, up.depth + 1 \
             from up join nodes p on p.id = up.parent_id \
         ), paths as ( \
             select leaf_id, tree_id, string_agg(name, ' / ' order by depth desc) as path \
             from up group by leaf_id, tree_id \
         ) select l.id as leaf_id, l.name as leaf_name, l.node_id, p.tree_id, p.path \
           from paths p join leaves l on l.id = p.leaf_id order by p.path, l.name",
    )
    .bind(object_id)
    .fetch_all(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn owner(db: &PgPool) -> Uuid {
        sqlx::query_scalar(
            "insert into users (username, password_hash) values ('tester', 'x') returning id",
        )
        .fetch_one(db)
        .await
        .unwrap()
    }

    async fn note(db: &PgPool, node: Uuid, name: &str) -> Leaf {
        let me = owner_or_existing(db).await;
        add_object(db, node, me, "note", name, Content::Text("hello".into()))
            .await
            .unwrap()
    }

    async fn owner_or_existing(db: &PgPool) -> Uuid {
        let existing: Option<Uuid> = sqlx::query_scalar("select id from users limit 1")
            .fetch_optional(db)
            .await
            .unwrap();
        match existing {
            Some(id) => id,
            None => owner(db).await,
        }
    }

    fn is_conflict(r: AppResult<impl std::fmt::Debug>) -> bool {
        matches!(r, Err(AppError::Conflict(_)))
    }

    #[sqlx::test]
    async fn listing_sorts_by_name_and_counts(db: PgPool) {
        let t = create_tree(&db, "Company").await.unwrap();
        let b = create_node(&db, t.root_id, "beta").await.unwrap();
        create_node(&db, t.root_id, "Alpha").await.unwrap();
        create_node(&db, b.id, "inner").await.unwrap();
        note(&db, b.id, "x").await;
        note(&db, t.root_id, "readme").await;

        let l = listing(&db, t.root_id, false).await.unwrap();
        let names: Vec<_> = l.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Alpha", "beta"]);
        assert_eq!((l.nodes[1].child_count, l.nodes[1].leaf_count), (1, 1));
        assert_eq!(l.leaves.len(), 1);
        assert_eq!(l.path.len(), 1);

        let deep = leaves(&db, t.root_id, true).await.unwrap();
        assert_eq!(deep.len(), 2);
        assert_eq!(deep[1].folder.as_deref(), Some("beta"));

        let p = path(&db, b.id).await.unwrap();
        assert_eq!(
            p.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["Company", "beta"]
        );
    }

    #[sqlx::test]
    async fn names_need_not_be_unique(db: PgPool) {
        let t = create_tree(&db, "T").await.unwrap();
        create_node(&db, t.root_id, "Same").await.unwrap();
        create_node(&db, t.root_id, "Same").await.unwrap();
        note(&db, t.root_id, "same").await;
        note(&db, t.root_id, "same").await;
        let l = listing(&db, t.root_id, false).await.unwrap();
        assert_eq!((l.nodes.len(), l.leaves.len()), (2, 2));
        assert!(matches!(
            create_node(&db, t.root_id, "   ").await,
            Err(AppError::BadRequest(_))
        ));
    }

    #[sqlx::test]
    async fn cannot_move_a_folder_into_itself_or_below(db: PgPool) {
        let t = create_tree(&db, "T").await.unwrap();
        let a = create_node(&db, t.root_id, "a").await.unwrap();
        let b = create_node(&db, a.id, "b").await.unwrap();
        let c = create_node(&db, b.id, "c").await.unwrap();
        assert!(is_conflict(move_items(&db, a.id, &[a.id], &[]).await));
        assert!(is_conflict(move_items(&db, c.id, &[a.id], &[]).await));
        // Moving c up is fine.
        move_items(&db, t.root_id, &[c.id], &[]).await.unwrap();
        assert_eq!(node(&db, c.id).await.unwrap().parent_id, Some(t.root_id));
        // The root cannot move.
        assert!(is_conflict(move_items(&db, a.id, &[t.root_id], &[]).await));
    }

    #[sqlx::test]
    async fn folders_stay_in_their_tree_but_leaves_can_travel(db: PgPool) {
        let t1 = create_tree(&db, "One").await.unwrap();
        let t2 = create_tree(&db, "Two").await.unwrap();
        let f = create_node(&db, t1.root_id, "f").await.unwrap();
        let l = note(&db, f.id, "doc").await;
        assert!(is_conflict(move_items(&db, t2.root_id, &[f.id], &[]).await));
        move_items(&db, t2.root_id, &[], &[l.id]).await.unwrap();
        assert_eq!(leaf(&db, l.id).await.unwrap().node_id, t2.root_id);
    }

    #[sqlx::test]
    async fn a_failed_move_changes_nothing(db: PgPool) {
        let t = create_tree(&db, "T").await.unwrap();
        let a = create_node(&db, t.root_id, "a").await.unwrap();
        let b = create_node(&db, t.root_id, "b").await.unwrap();
        let l = note(&db, t.root_id, "doc").await;
        // b moves fine, then a into its own child fails: nothing may change.
        let child = create_node(&db, a.id, "child").await.unwrap();
        let r = move_items(&db, child.id, &[b.id, a.id], &[l.id]).await;
        assert!(is_conflict(r));
        assert_eq!(node(&db, b.id).await.unwrap().parent_id, Some(t.root_id));
        assert_eq!(leaf(&db, l.id).await.unwrap().node_id, t.root_id);
    }

    #[sqlx::test]
    async fn one_object_in_many_places(db: PgPool) {
        let t1 = create_tree(&db, "Company").await.unwrap();
        let t2 = create_tree(&db, "Customers").await.unwrap();
        let acme = create_node(&db, t2.root_id, "ACME").await.unwrap();
        let l = note(&db, t1.root_id, "Offer").await;
        assert_eq!(link_leaves(&db, acme.id, &[l.id]).await.unwrap(), 1);
        // Linking again into the same folder is skipped, moving there conflicts.
        assert_eq!(link_leaves(&db, acme.id, &[l.id]).await.unwrap(), 0);
        assert!(is_conflict(move_items(&db, acme.id, &[], &[l.id]).await));

        let places = placements(&db, l.object_id).await.unwrap();
        let paths: Vec<_> = places.iter().map(|p| p.path.as_str()).collect();
        assert_eq!(paths, ["Company", "Customers / ACME"]);
        assert_eq!(leaf(&db, l.id).await.unwrap().link_count, 2);
    }

    #[sqlx::test]
    async fn deleting_removes_structure_but_keeps_objects(db: PgPool) {
        let t = create_tree(&db, "T").await.unwrap();
        let a = create_node(&db, t.root_id, "a").await.unwrap();
        let b = create_node(&db, a.id, "b").await.unwrap();
        let l = note(&db, b.id, "doc").await;
        note(&db, a.id, "doc2").await;
        let s = stats(&db, a.id).await.unwrap();
        assert_eq!((s.nodes, s.leaves), (1, 2));

        assert!(is_conflict(delete_node(&db, t.root_id).await));
        delete_node(&db, a.id).await.unwrap();
        assert!(matches!(node(&db, b.id).await, Err(AppError::NotFound(_))));
        assert!(matches!(leaf(&db, l.id).await, Err(AppError::NotFound(_))));
        let objects: i64 = sqlx::query_scalar("select count(*) from objects")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(objects, 2);

        delete_tree(&db, t.id).await.unwrap();
        let nodes: i64 = sqlx::query_scalar("select count(*) from nodes")
            .fetch_one(&db)
            .await
            .unwrap();
        assert_eq!(nodes, 0);
    }
}
