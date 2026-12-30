//! Relations between objects, and the references their content makes.
//!
//! A relation kind has two names, one for each side: the invoice "belongs
//! to" the contract, the contract "has" the invoice. Administrators manage
//! the kinds with the right that manages types and actions. A relation
//! connects two objects; making or removing one needs read and relate on
//! both, since it is shown on both.
//!
//! Besides the relations people make, objects refer to each other through
//! their content: a filled form fills in its form definition, a workflow
//! uses its scripts, a run has attachments, a note links to an object.
//! [`related`] lists both, and only what the user may read; the rest is
//! counted. See docs/forest.md.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use crate::{
    access::{Actor, READ, has},
    can, can_obj,
    error::{AppError, AppResult},
    role_hit, tree,
};

/// The right, on both objects, to relate them and to remove their relation.
pub const RELATE: &str = "relate";

/// A relation kind as the user sees it. The kind is an object of type
/// `relation-kind`; its form data defines it, and the trigger
/// relation_kind_sync keeps the table `relation_kinds` in step.
#[derive(Debug, Serialize, FromRow)]
pub struct Kind {
    pub name: String,
    /// What the first object is to the second: "contains".
    pub title: String,
    /// What the second is to the first: "contained by".
    pub inverse_title: String,
    pub description: String,
    /// The types the first object may have; none: any type.
    pub from_types: Vec<String>,
    /// The types the second object may have; none: any type.
    pub to_types: Vec<String>,
    /// Whether two objects may be related by the kind more than once.
    pub parallel: bool,
    /// How many relations of the kind there are.
    pub relations: i64,
    /// The object that defines the kind.
    pub object_id: Uuid,
    /// Its object has no place left: no new relations of the kind are made.
    pub in_trash: bool,
    /// The folder of its first place the user may see, as a path.
    pub path: Option<String>,
    pub may_write: bool,
    pub may_delete: bool,
}

/// The definition of a kind: the form data of its object.
#[derive(Debug, Default, Deserialize)]
pub struct KindIn {
    pub name: Option<String>,
    pub title: Option<String>,
    pub inverse_title: Option<String>,
    pub description: Option<String>,
    pub from_types: Option<Vec<String>>,
    pub to_types: Option<Vec<String>>,
    pub parallel: Option<bool>,
}

/// The kinds whose objects the user may read, by title; with `paths`,
/// where each is.
pub async fn kinds(db: &PgPool, who: &Actor, paths: bool) -> AppResult<Vec<Kind>> {
    let mut list: Vec<Kind> = sqlx::query_as(concat!(
        "select k.name, k.title, k.inverse_title, k.description, k.from_types, k.to_types, k.parallel, \
         (select count(*) from relations r where r.kind = k.name) as relations, k.object_id, \
         exists (select 1 from trash t where t.object_id = k.object_id) as in_trash, \
         null::text as path, ",
        can_obj!("o.acl_id", "write", "$1", "o"),
        " as may_write, ",
        can_obj!("o.acl_id", "delete", "$1", "o"),
        " as may_delete from relation_kinds k join objects o on o.id = k.object_id where ",
        can_obj!("o.acl_id", "read", "$1", "o"),
        " order by lower(k.title), k.name"
    ))
    .bind(who.p())
    .fetch_all(db)
    .await?;
    if paths {
        for k in &mut list {
            k.path = tree::placements(db, who, k.object_id)
                .await?
                .into_iter()
                .next()
                .map(|p| p.path);
        }
    }
    Ok(list)
}

/// A kind the user may read, by its name.
pub async fn kind(db: &PgPool, who: &Actor, name: &str) -> AppResult<Kind> {
    let none = || AppError::NotFound(format!("there is no relation kind `{name}` you may read"));
    let id: Uuid = sqlx::query_scalar("select object_id from relation_kinds where name = $1")
        .bind(name)
        .fetch_optional(db)
        .await?
        .ok_or_else(none)?;
    kinds(db, who, false)
        .await?
        .into_iter()
        .find(|k| k.object_id == id)
        .ok_or_else(none)
}

impl KindIn {
    /// The form data of a kind's object.
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name.as_deref().unwrap_or("").trim(),
            "title": self.title.as_deref().unwrap_or("").trim(),
            "inverse_title": self.inverse_title.as_deref().unwrap_or("").trim(),
            "description": self.description.as_deref().unwrap_or("").trim(),
            "from_types": self.from_types.clone().unwrap_or_default(),
            "to_types": self.to_types.clone().unwrap_or_default(),
            "parallel": self.parallel.unwrap_or(false),
        })
    }
}

/// Makes a relation kind: an object of type `relation-kind` in a folder,
/// which needs write on the folder, as any new item. Its name is the
/// object's name too.
pub async fn create_kind(
    db: &PgPool,
    who: &Actor,
    node_id: Uuid,
    k: &KindIn,
) -> AppResult<tree::Leaf> {
    let title = k.title.as_deref().unwrap_or("").trim();
    let inverse = k.inverse_title.as_deref().unwrap_or("").trim();
    let shown = if inverse.is_empty() || inverse == title {
        title.to_string()
    } else {
        format!("{title} / {inverse}")
    };
    tree::add_object(
        db,
        who,
        node_id,
        KIND_TYPE,
        if shown.is_empty() {
            "Relation kind"
        } else {
            &shown
        },
        tree::Content::Form(k.to_json()),
    )
    .await
}

/// The type of the objects that define relation kinds.
pub const KIND_TYPE: &str = "relation-kind";

/// Deletes a kind for good, and with it every relation of the kind; they
/// are kept in the relations' history. Needs delete on its object. A kind
/// in use is deleted only when `with_relations` says so: the user has been
/// told how many relations go.
pub async fn delete_kind(
    db: &PgPool,
    who: &Actor,
    name: &str,
    with_relations: bool,
) -> AppResult<i64> {
    let k = kind(db, who, name).await?;
    if !k.may_delete {
        return Err(AppError::Forbidden(format!(
            "you may not delete “{}”: its access policy does not give you Delete",
            k.title
        )));
    }
    if k.relations > 0 && !with_relations {
        return Err(AppError::Conflict(format!(
            "“{}” relates {} pair{} of objects; deleting it deletes {} too",
            k.title,
            k.relations,
            if k.relations == 1 { "" } else { "s" },
            if k.relations == 1 {
                "that relation"
            } else {
                "those relations"
            },
        )));
    }
    sqlx::query("delete from objects where id = $1")
        .bind(k.object_id)
        .execute(db)
        .await?;
    Ok(k.relations)
}

/// The other object of a relation or a reference, as the user may see it.
#[derive(Debug, Serialize, FromRow, Clone)]
pub struct Other {
    pub id: Uuid,
    pub name: String,
    #[serde(rename = "type")]
    #[sqlx(rename = "type")]
    pub object_type: String,
}

/// A relation as seen from one of its objects.
#[derive(Debug, Serialize)]
pub struct Relation {
    pub id: Uuid,
    pub kind: String,
    /// What this object is to the other: the kind's title when this object
    /// is the first, its inverse title when it is the second.
    pub label: String,
    /// Whether this object is the first of the relation.
    pub outgoing: bool,
    pub other: Other,
    pub created_by_name: String,
    pub created_at: time::OffsetDateTime,
    /// Whether the user may remove it: relate on both objects.
    pub may_remove: bool,
}

/// A reference made by content: what this object is to the other.
#[derive(Debug, Serialize, Clone)]
pub struct Reference {
    pub label: String,
    pub outgoing: bool,
    /// Where it comes from: form (a filled form and its definition), run
    /// (a run, its form, workflow and attachments) or content (an id
    /// written in the content).
    pub source: &'static str,
    pub other: Other,
}

#[derive(Debug, Serialize)]
pub struct Related {
    pub relations: Vec<Relation>,
    pub references: Vec<Reference>,
    /// Relations and references to objects the user may not read.
    pub hidden: i64,
    /// Some lists were cut at [`MAX`]: there are more references.
    pub more: bool,
    /// Whether the user may relate this object to others.
    pub may_relate: bool,
}

/// At most this many references of one sort are listed.
const MAX: i64 = 100;

/// Relations and references of an object, both ways.
pub async fn related(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Related> {
    let rights = tree::object_rights(db, who, id).await?;
    let may_relate = has(&rights, RELATE);

    type RelRow = (
        Uuid,
        String,
        String,
        bool,
        Uuid,
        String,
        String,
        String,
        time::OffsetDateTime,
        bool,
        bool,
    );
    let rows: Vec<RelRow> = sqlx::query_as(concat!(
        "select r.id, r.kind, case when r.from_id = $1 then k.title else k.inverse_title end, \
                r.from_id = $1, o.id, o.name, o.type, r.created_by_name, r.created_at, ",
        can_obj!("o.acl_id", "read", "$2", "o"),
        ", ",
        can_obj!("o.acl_id", "relate", "$2", "o"),
        " from relations r join relation_kinds k on k.name = r.kind \
           join objects o on o.id = case when r.from_id = $1 then r.to_id else r.from_id end \
         where r.from_id = $1 or r.to_id = $1 \
         order by 3, lower(o.name), o.name, r.created_at"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_all(db)
    .await?;
    let mut hidden = 0;
    let mut relations = Vec::new();
    for (rid, kind, label, outgoing, oid, name, ty, by, at, readable, relate) in rows {
        if !readable {
            hidden += 1;
            continue;
        }
        relations.push(Relation {
            id: rid,
            kind,
            label,
            outgoing,
            other: Other {
                id: oid,
                name,
                object_type: ty,
            },
            created_by_name: by,
            created_at: at,
            may_remove: may_relate && relate,
        });
    }

    let (me_type, me_kind): (String, String) =
        sqlx::query_as("select type, kind::text from objects where id = $1")
            .bind(id)
            .fetch_one(db)
            .await?;
    let mut more = false;
    let mut references: Vec<Reference> = Vec::new();
    // Each sort: the SQL that gives the other objects, with $1 this object,
    // and how this object relates to them. In order: the first label found
    // for an object and a direction is the one kept.
    struct Sort {
        sql: &'static str,
        outgoing: bool,
        source: &'static str,
        label: fn(&str, &str, &str) -> &'static str,
    }
    macro_rules! readable {
        ($from:literal) => {
            concat!(
                "select o.id, o.name, o.type, ",
                can_obj!("o.acl_id", "read", "$2", "o"),
                " as readable from ",
                $from,
                " order by lower(o.name), o.name limit 101"
            )
        };
    }
    let sorts = [
        Sort {
            sql: readable!("objects me join objects o on o.id = me.form_schema where me.id = $1"),
            outgoing: true,
            source: "form",
            label: |me, _, _| {
                if me == "workflow-instance" {
                    "follows"
                } else {
                    "fills in"
                }
            },
        },
        Sort {
            sql: readable!("objects o where o.form_schema = $1"),
            outgoing: false,
            source: "form",
            label: |_, _, other| {
                if other == "workflow-instance" {
                    "followed by"
                } else {
                    "filled in by"
                }
            },
        },
        Sort {
            sql: readable!(
                "workflow_runs w join objects o on o.id = w.main_form where w.run_id = $1"
            ),
            outgoing: true,
            source: "run",
            label: |_, _, _| "has the form",
        },
        Sort {
            sql: readable!(
                "workflow_runs w join objects o on o.id = w.run_id where w.main_form = $1"
            ),
            outgoing: false,
            source: "run",
            label: |_, _, _| "the form of",
        },
        Sort {
            sql: readable!(
                "workflow_runs w join objects o on o.id = w.workflow_id where w.run_id = $1"
            ),
            outgoing: true,
            source: "run",
            label: |_, _, _| "follows",
        },
        Sort {
            sql: readable!(
                "workflow_attachments a join objects o on o.id = a.object_id where a.run_id = $1"
            ),
            outgoing: true,
            source: "run",
            label: |_, _, _| "has attached",
        },
        Sort {
            sql: readable!(
                "workflow_attachments a join objects o on o.id = a.run_id where a.object_id = $1"
            ),
            outgoing: false,
            source: "run",
            label: |_, _, _| "attached to",
        },
        Sort {
            sql: readable!(
                "objects me join objects o on o.id = any (me.refs) and o.id <> me.id where me.id = $1"
            ),
            outgoing: true,
            source: "content",
            label: |me, kind, _| {
                if me == "workflow-definition" {
                    "uses"
                } else if kind == "text" {
                    "mentions"
                } else {
                    "refers to"
                }
            },
        },
        Sort {
            sql: readable!("objects o where o.refs @> array[$1::uuid] and o.id <> $1"),
            outgoing: false,
            source: "content",
            label: |_, _, other| {
                if other == "workflow-definition" {
                    "used by"
                } else {
                    "referred to by"
                }
            },
        },
    ];
    let mut seen = std::collections::HashSet::new();
    for s in sorts {
        let rows: Vec<(Uuid, String, String, bool)> = sqlx::query_as(s.sql)
            .bind(id)
            .bind(who.p())
            .fetch_all(db)
            .await?;
        if rows.len() as i64 > MAX {
            more = true;
        }
        for (oid, name, ty, readable) in rows.into_iter().take(MAX as usize) {
            if !seen.insert((oid, s.outgoing)) {
                continue;
            }
            if !readable {
                hidden += 1;
                continue;
            }
            // "mentions" for a text: a note or a test names it.
            let label = (s.label)(&me_type, &me_kind, &ty);
            let label = if !s.outgoing && s.source == "content" && label == "referred to by" {
                match kind_of(db, oid).await?.as_str() {
                    "text" => "mentioned in",
                    _ => label,
                }
            } else {
                label
            };
            references.push(Reference {
                label: label.into(),
                outgoing: s.outgoing,
                source: s.source,
                other: Other {
                    id: oid,
                    name,
                    object_type: ty,
                },
            });
        }
    }
    Ok(Related {
        relations,
        references,
        hidden,
        more,
        may_relate,
    })
}

async fn kind_of(db: &PgPool, id: Uuid) -> AppResult<String> {
    Ok(
        sqlx::query_scalar("select kind::text from objects where id = $1")
            .bind(id)
            .fetch_one(db)
            .await?,
    )
}

/// The name of an object for a message, when the user may read it.
async fn named(db: &PgPool, id: Uuid, rights: &[String]) -> AppResult<String> {
    if !has(rights, READ) {
        return Ok("it".into());
    }
    let name: String = sqlx::query_scalar("select name from objects where id = $1")
        .bind(id)
        .fetch_one(db)
        .await?;
    Ok(format!("“{name}”"))
}

/// Read and relate on an object, or why not.
async fn need_relate(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let rights = match tree::object_rights(db, who, id).await {
        Err(AppError::NotFound(_)) => {
            return Err(AppError::NotFound(
                "no such object, or you may not read it".into(),
            ));
        }
        r => r?,
    };
    if !has(&rights, RELATE) {
        return Err(AppError::Forbidden(format!(
            "you may not relate {} to other objects: its access policy does not give you Relate",
            named(db, id, &rights).await?
        )));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct NewRelation {
    pub kind: String,
    pub from_id: Uuid,
    pub to_id: Uuid,
}

/// Relates two objects. Needs read and relate on both, and read on the
/// kind's object, which must not be in the Trash.
pub async fn relate(db: &PgPool, who: &Actor, r: &NewRelation) -> AppResult<Relation> {
    let k = kind(db, who, &r.kind).await.map_err(|_| {
        AppError::BadRequest(format!(
            "there is no relation kind `{}` you may read",
            r.kind
        ))
    })?;
    if k.in_trash {
        return Err(AppError::Conflict(format!(
            "“{}” is in the Trash: put it back into a folder to relate objects by it again",
            k.title
        )));
    }
    if r.from_id == r.to_id {
        return Err(AppError::BadRequest(
            "an object is not related to itself".into(),
        ));
    }
    need_relate(db, who, r.from_id).await?;
    need_relate(db, who, r.to_id).await?;
    let by = who.signature(db).await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "insert into relations (kind, from_id, to_id, created_by, created_by_name) \
         values ($1, $2, $3, $4, $5) on conflict do nothing returning id",
    )
    .bind(&k.name)
    .bind(r.from_id)
    .bind(r.to_id)
    .bind(who.user_id)
    .bind(&by)
    .fetch_optional(db)
    .await?;
    let Some(id) = id else {
        return Err(AppError::Conflict(format!(
            "these two are related as “{}” already",
            k.title
        )));
    };
    let other: Other = sqlx::query_as("select id, name, type from objects where id = $1")
        .bind(r.to_id)
        .fetch_one(db)
        .await?;
    let at: time::OffsetDateTime =
        sqlx::query_scalar("select created_at from relations where id = $1")
            .bind(id)
            .fetch_one(db)
            .await?;
    Ok(Relation {
        id,
        kind: k.name,
        label: k.title,
        outgoing: true,
        other,
        created_by_name: by,
        created_at: at,
        may_remove: true,
    })
}

/// Removes a relation. Needs read and relate on both objects.
pub async fn unrelate(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<()> {
    let ends: Option<(Uuid, Uuid)> =
        sqlx::query_as("select from_id, to_id from relations where id = $1")
            .bind(id)
            .fetch_optional(db)
            .await?;
    let Some((from, to)) = ends else {
        return Err(AppError::NotFound("no such relation".into()));
    };
    need_relate(db, who, from).await?;
    need_relate(db, who, to).await?;
    sqlx::query("delete from relations where id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// What a workflow script sees as `run.related`: the relations of the run
/// and of its main form, to objects the user may read, with their data.
pub async fn for_script(db: &PgPool, who: &Actor, run: Uuid, form: Uuid) -> AppResult<Vec<Value>> {
    script_items(db, who, &[run, form], None).await
}

/// What a script's `related(object, kind)` gives: the relations of an
/// object the user may read, as [`for_script`] has them; none when the user
/// may not read it, or it does not exist.
pub async fn of_object(
    db: &PgPool,
    who: &Actor,
    id: Uuid,
    kind: Option<&str>,
) -> AppResult<Vec<Value>> {
    match tree::object_rights(db, who, id).await {
        Ok(r) if has(&r, READ) => script_items(db, who, &[id], kind).await,
        Ok(_) | Err(AppError::NotFound(_)) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// The relations of some objects to others the user may read, oldest first,
/// at most [`crate::script::MAX_RELATED`]: as scripts see them.
async fn script_items(
    db: &PgPool,
    who: &Actor,
    ids: &[Uuid],
    kind: Option<&str>,
) -> AppResult<Vec<Value>> {
    type Row = (
        Uuid,
        String,
        String,
        bool,
        Uuid,
        String,
        String,
        Option<Value>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(concat!(
        "select r.id, r.kind, case when r.from_id = any($1) then k.title else k.inverse_title end, \
                r.from_id = any($1), o.id, o.name, o.type, o.form_data, o.text_content \
         from relations r join relation_kinds k on k.name = r.kind \
           join objects o on o.id = case when r.from_id = any($1) then r.to_id else r.from_id end \
         where (r.from_id = any($1) or r.to_id = any($1)) and not o.id = any($1) \
           and ($3::text is null or r.kind = $3) and ",
        can_obj!("o.acl_id", "read", "$2", "o"),
        " order by r.created_at, r.id limit $4"
    ))
    .bind(ids)
    .bind(who.p())
    .bind(kind)
    .bind(crate::script::MAX_RELATED)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(rid, kind, label, outgoing, id, name, ty, data, text)| {
            json!({
                "relation_id": rid,
                "kind": kind,
                "relation": label,
                "outgoing": outgoing,
                "id": id,
                "name": name,
                "type": ty,
                "data": data.or(text.map(Value::String)),
            })
        })
        .collect())
}

/// A relation a script makes or removes, checked: what it will do, and
/// what the step's history keeps of it.
#[derive(Debug, Clone)]
pub enum Planned {
    Relate {
        kind: String,
        title: String,
        from: Uuid,
        to: Uuid,
    },
    Unrelate {
        id: Uuid,
        kind: String,
        title: String,
        from: Uuid,
        to: Uuid,
    },
}

impl Planned {
    /// As a step's history keeps it: ids, so that each reader sees only
    /// the names of the objects they may read.
    pub fn record(&self) -> Value {
        match self {
            Planned::Relate {
                kind,
                title,
                from,
                to,
            } => json!({"do": "relate", "kind": kind, "title": title, "from": from, "to": to}),
            Planned::Unrelate {
                id,
                kind,
                title,
                from,
                to,
            } => json!({"do": "unrelate", "relation": id, "kind": kind, "title": title,
                         "from": from, "to": to}),
        }
    }
}

/// Checks what a script wants to relate and to unrelate, with the rights
/// of the user the step is for: the same as by hand. Nothing happens yet.
pub async fn plan(
    db: &PgPool,
    who: &Actor,
    changes: &[crate::script::Change],
) -> AppResult<Vec<Planned>> {
    use crate::script::Change;
    let mut out = Vec::new();
    for c in changes {
        match c {
            Change::Relate {
                kind: name,
                from,
                to,
            } => {
                let k = kind(db, who, name).await.map_err(|_| {
                    AppError::BadRequest(format!("there is no relation kind `{name}` you may read"))
                })?;
                if k.in_trash {
                    return Err(AppError::Conflict(format!(
                        "“{}” is in the Trash: put it back into a folder to relate objects by it again",
                        k.title
                    )));
                }
                need_relate(db, who, *from).await?;
                need_relate(db, who, *to).await?;
                out.push(Planned::Relate {
                    kind: k.name,
                    title: k.title,
                    from: *from,
                    to: *to,
                });
            }
            Change::Unrelate { relation } => {
                let found: Option<(String, String, Uuid, Uuid)> = sqlx::query_as(
                    "select r.kind, k.title, r.from_id, r.to_id from relations r \
                     join relation_kinds k on k.name = r.kind where r.id = $1",
                )
                .bind(relation)
                .fetch_optional(db)
                .await?;
                let Some((kind, title, from, to)) = found else {
                    return Err(AppError::Conflict(
                        "it removes a relation that is gone already".into(),
                    ));
                };
                need_relate(db, who, from).await?;
                need_relate(db, who, to).await?;
                out.push(Planned::Unrelate {
                    id: *relation,
                    kind,
                    title,
                    from,
                    to,
                });
            }
        }
    }
    Ok(out)
}

/// Names the objects of relations a step's history keeps: `from` and `to`
/// become `{"id", "name"}`, the name none when the user may not read it.
pub async fn name_ends(db: &PgPool, who: &Actor, records: &mut Value) -> AppResult<()> {
    let Some(all) = records.as_array_mut() else {
        return Ok(());
    };
    for r in all {
        for end in ["from", "to"] {
            let Some(id) = r[end].as_str().and_then(|s| Uuid::parse_str(s).ok()) else {
                continue;
            };
            let name: Option<String> = sqlx::query_scalar(concat!(
                "select o.name from objects o where o.id = $1 and ",
                can_obj!("o.acl_id", "read", "$2", "o")
            ))
            .bind(id)
            .bind(who.p())
            .fetch_optional(db)
            .await?;
            r[end] = json!({"id": id, "name": name});
        }
    }
    Ok(())
}

/// Makes and removes the relations [`plan`] checked, in the step's
/// transaction, in the order the script asked for them.
pub async fn apply(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    who: &Actor,
    by: &str,
    planned: &[Planned],
) -> AppResult<()> {
    for p in planned {
        match p {
            Planned::Relate {
                kind,
                title,
                from,
                to,
            } => {
                let id: Option<Uuid> = sqlx::query_scalar(
                    "insert into relations (kind, from_id, to_id, created_by, created_by_name) \
                     values ($1, $2, $3, $4, $5) on conflict do nothing returning id",
                )
                .bind(kind)
                .bind(from)
                .bind(to)
                .bind(who.user_id)
                .bind(by)
                .fetch_optional(&mut **tx)
                .await?;
                if id.is_none() {
                    return Err(AppError::Conflict(format!(
                        "these two are related as “{title}” already"
                    )));
                }
            }
            Planned::Unrelate { id, .. } => {
                let gone = sqlx::query("delete from relations where id = $1")
                    .bind(id)
                    .execute(&mut **tx)
                    .await?
                    .rows_affected();
                if gone == 0 {
                    return Err(AppError::Conflict(
                        "it removes a relation that is gone already".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// One object found by [`search`].
#[derive(Debug, Serialize)]
pub struct Found {
    pub id: Uuid,
    pub name: String,
    #[serde(rename = "type")]
    pub object_type: String,
    /// The folder of a place it has, from the tree's name; none when it is in
    /// no folder the user may see.
    pub path: Option<String>,
}

/// Objects the user may read whose name, or the name of one of their
/// places, contains `q`; an id finds its object. `types`, when not empty,
/// limits the types.
pub async fn search(
    db: &PgPool,
    who: &Actor,
    q: &str,
    types: &[String],
    limit: i64,
) -> AppResult<Vec<Found>> {
    let q = q.trim();
    let by_id = Uuid::parse_str(q).ok();
    let like = format!(
        "%{}%",
        q.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let rows: Vec<Other> = sqlx::query_as(concat!(
        "select o.id, o.name, o.type from objects o \
         where (o.id = $3 or ($3 is null and (o.name ilike $4 or exists ( \
                select 1 from leaves l where l.object_id = o.id and l.name ilike $4)))) \
           and (cardinality($5::text[]) = 0 or o.type = any($5)) and ",
        can_obj!("o.acl_id", "read", "$2", "o"),
        " order by lower(o.name) = lower($1) desc, lower(o.name), o.name, o.id limit $6"
    ))
    .bind(q)
    .bind(who.p())
    .bind(by_id)
    .bind(&like)
    .bind(types)
    .bind(limit.clamp(1, 200))
    .fetch_all(db)
    .await?;
    let mut out = Vec::new();
    for o in rows {
        let path = tree::placements(db, who, o.id)
            .await?
            .into_iter()
            .next()
            .map(|p| p.path);
        out.push(Found {
            id: o.id,
            name: o.name,
            object_type: o.object_type,
            path,
        });
    }
    Ok(out)
}
