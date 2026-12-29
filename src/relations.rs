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
    access::{Actor, READ, has, need_actions_write, slug},
    can, can_obj,
    error::{AppError, AppResult},
    role_hit, tree,
};

/// The right, on both objects, to relate them and to remove their relation.
pub const RELATE: &str = "relate";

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
}

#[derive(Debug, Deserialize)]
pub struct KindIn {
    pub name: Option<String>,
    pub title: Option<String>,
    pub inverse_title: Option<String>,
    pub description: Option<String>,
    pub from_types: Option<Vec<String>>,
    pub to_types: Option<Vec<String>>,
    pub parallel: Option<bool>,
}

pub async fn kinds(db: &PgPool) -> AppResult<Vec<Kind>> {
    Ok(sqlx::query_as(concat!(
        "select k.name, k.title, k.inverse_title, k.description, k.from_types, k.to_types, k.parallel, \
         (select count(*) from relations r where r.kind = k.name) as relations from relation_kinds k",
        " order by lower(k.title), k.name"
    ))
    .fetch_all(db)
    .await?)
}

async fn kind(db: &PgPool, name: &str) -> AppResult<Kind> {
    sqlx::query_as(concat!(
        "select k.name, k.title, k.inverse_title, k.description, k.from_types, k.to_types, k.parallel, \
         (select count(*) from relations r where r.kind = k.name) as relations from relation_kinds k",
        " where k.name = $1"
    ))
    .bind(name)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("there is no relation kind `{name}`")))
}

async fn need_types(db: &PgPool, types: &[String]) -> AppResult<()> {
    let unknown: Option<String> = sqlx::query_scalar(
        "select t from unnest($1::text[]) t where not exists (select 1 from object_types o where o.name = t) limit 1",
    )
    .bind(types)
    .fetch_optional(db)
    .await?;
    match unknown {
        Some(t) => Err(AppError::BadRequest(format!("there is no type `{t}`"))),
        None => Ok(()),
    }
}

fn dedup(types: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in types {
        let t = t.trim().to_string();
        if !t.is_empty() && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

pub async fn create_kind(db: &PgPool, who: &Actor, k: &KindIn) -> AppResult<Kind> {
    need_actions_write(db, who).await?;
    let name = slug(k.name.as_deref().unwrap_or(""), "a relation kind")?;
    let title = tree::clean_name(k.title.as_deref().unwrap_or(""))?;
    let inverse = tree::clean_name(k.inverse_title.as_deref().unwrap_or(&title))?;
    let from = dedup(k.from_types.as_deref().unwrap_or_default());
    let to = dedup(k.to_types.as_deref().unwrap_or_default());
    need_types(db, &from).await?;
    need_types(db, &to).await?;
    let done = sqlx::query(
        "insert into relation_kinds (name, title, inverse_title, description, from_types, to_types, parallel) \
         values ($1, $2, $3, $4, $5, $6, $7) on conflict do nothing",
    )
    .bind(name)
    .bind(&title)
    .bind(&inverse)
    .bind(k.description.as_deref().unwrap_or("").trim())
    .bind(&from)
    .bind(&to)
    .bind(k.parallel.unwrap_or(false))
    .execute(db)
    .await?;
    if done.rows_affected() == 0 {
        return Err(AppError::Conflict(format!(
            "there is already a relation kind `{name}`"
        )));
    }
    kind(db, name).await
}

/// Changes the names, description and types of a kind. Its name stays.
/// Relations made before keep their place even if their types are no longer
/// allowed; only new ones are checked.
pub async fn update_kind(db: &PgPool, who: &Actor, name: &str, k: &KindIn) -> AppResult<Kind> {
    need_actions_write(db, who).await?;
    let old = kind(db, name).await?;
    if k.name.as_deref().is_some_and(|n| n.trim() != name) {
        return Err(AppError::BadRequest(
            "a relation kind keeps its name; its titles, description and types change".into(),
        ));
    }
    let title = match &k.title {
        Some(t) => tree::clean_name(t)?,
        None => old.title.clone(),
    };
    let inverse = match &k.inverse_title {
        Some(t) => tree::clean_name(t)?,
        None => old.inverse_title.clone(),
    };
    let from = k.from_types.as_deref().map_or(old.from_types, dedup);
    let to = k.to_types.as_deref().map_or(old.to_types, dedup);
    need_types(db, &from).await?;
    need_types(db, &to).await?;
    let parallel = k.parallel.unwrap_or(old.parallel);
    let symmetric = title == inverse;
    let was_symmetric = old.title == old.inverse_title;
    if !parallel && (old.parallel || symmetric && !was_symmetric) {
        let twice = related_twice(db, name, symmetric).await?;
        if twice > 0 {
            return Err(AppError::Conflict(format!(
                "{twice} pair{} of objects {} related as “{title}” more than once{}; \
                 remove the extra relations first",
                if twice == 1 { "" } else { "s" },
                if twice == 1 { "is" } else { "are" },
                if symmetric {
                    ", counting both ways round"
                } else {
                    ""
                },
            )));
        }
    }
    sqlx::query(
        "update relation_kinds set title = $2, inverse_title = $3, description = $4, \
         from_types = $5, to_types = $6, parallel = $7 where name = $1",
    )
    .bind(name)
    .bind(&title)
    .bind(&inverse)
    .bind(
        k.description
            .as_deref()
            .map_or(old.description, |d| d.trim().to_string()),
    )
    .bind(&from)
    .bind(&to)
    .bind(parallel)
    .execute(db)
    .await?;
    kind(db, name).await
}

/// How many pairs of objects a kind relates more than once; `either_way`
/// counts a relation and its reverse as the same.
async fn related_twice(db: &PgPool, kind: &str, either_way: bool) -> AppResult<i64> {
    Ok(sqlx::query_scalar(concat!(
        "select count(*) from (select 1 from relations where kind = $1 ",
        "group by case when $2 then least(from_id, to_id) else from_id end, ",
        "case when $2 then greatest(from_id, to_id) else to_id end having count(*) > 1) t"
    ))
    .bind(kind)
    .bind(either_way)
    .fetch_one(db)
    .await?)
}

pub async fn delete_kind(db: &PgPool, who: &Actor, name: &str) -> AppResult<()> {
    need_actions_write(db, who).await?;
    let k = kind(db, name).await?;
    if k.relations > 0 {
        return Err(AppError::Conflict(format!(
            "“{}” relates {} pair{} of objects; remove those relations first",
            k.title,
            k.relations,
            if k.relations == 1 { "" } else { "s" }
        )));
    }
    sqlx::query("delete from relation_kinds where name = $1")
        .bind(name)
        .execute(db)
        .await?;
    Ok(())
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

/// Relates two objects. Needs read and relate on both.
pub async fn relate(db: &PgPool, who: &Actor, r: &NewRelation) -> AppResult<Relation> {
    let k = kind(db, &r.kind)
        .await
        .map_err(|_| AppError::BadRequest(format!("there is no relation kind `{}`", r.kind)))?;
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
    type Row = (
        String,
        String,
        bool,
        Uuid,
        String,
        String,
        Option<Value>,
        Option<String>,
        bool,
    );
    let rows: Vec<Row> = sqlx::query_as(concat!(
        "select r.kind, case when r.from_id = any($1) then k.title else k.inverse_title end, \
                r.from_id = any($1), o.id, o.name, o.type, o.form_data, o.text_content, ",
        can_obj!("o.acl_id", "read", "$2", "o"),
        " from relations r join relation_kinds k on k.name = r.kind \
           join objects o on o.id = case when r.from_id = any($1) then r.to_id else r.from_id end \
         where (r.from_id = any($1) or r.to_id = any($1)) and not o.id = any($1) \
         order by r.created_at, r.id"
    ))
    .bind([run, form])
    .bind(who.p())
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|r| r.8)
        .map(|(kind, label, outgoing, id, name, ty, data, text, _)| {
            json!({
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
