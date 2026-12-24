//! The activity log: one row for every request that changes something.
//!
//! A middleware around the data API writes it, so no handler can forget.
//! It records the logged-in user and the user acted as, the action (named
//! from the route), the result status, and the ids involved: those in the
//! path and, for creations, those in the response.

use std::collections::HashMap;

use axum::{
    body::{Body, to_bytes},
    extract::{MatchedPath, Request, State},
    http::Method,
    middleware::Next,
    response::Response,
};
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    access::{Actor, request_users},
    error::{AppError, AppResult},
};

/// A readable name for what a route does.
fn action(method: &Method, route: &str) -> String {
    let m = method.as_str();
    let a = match (m, route) {
        ("POST", "/api/trees") => "create tree",
        ("DELETE", "/api/trees/{id}") => "delete tree",
        ("POST", "/api/nodes") => "create folder",
        ("PATCH", "/api/nodes/{id}") => "rename folder",
        ("DELETE", "/api/nodes/{id}") => "delete folder",
        ("POST", "/api/nodes/{id}/objects") => "create item",
        ("POST", "/api/nodes/{id}/upload") => "upload files",
        ("POST", "/api/leaves") => "place item",
        ("PATCH", "/api/leaves/{id}") => "rename item",
        ("DELETE", "/api/leaves/{id}") => "remove item",
        ("POST", "/api/leaves/{id}/duplicate") => "duplicate item",
        ("POST", "/api/move") => "move",
        ("PUT", "/api/objects/{id}/content") => "change content",
        ("POST", "/api/nodes/{id}/runs") => "start workflow run",
        ("POST", "/api/objects/{id}/run/step") => "workflow step",
        ("PUT", "/api/objects/{id}/run/attachments/{object}") => "attach to run",
        ("DELETE", "/api/objects/{id}/run/attachments/{object}") => "detach from run",
        ("POST", "/api/objects/{id}/workflow/publish") => "publish workflow",
        ("PUT", "/api/objects/{id}/visible/{field}") => "show or hide field",
        ("PUT", "/api/objects/{id}/type") => "change type",
        ("PUT", "/api/objects/{id}/form") => "link form",
        ("PUT", "/api/objects/{id}/acl") => "change policy",
        ("PUT", "/api/nodes/{id}/types") => "change folder types",
        ("PUT", "/api/nodes/{id}/acl") => "change policy",
        ("PUT", "/api/leaves/{id}/acl") => "change policy",
        ("PUT", "/api/acls/{id}") => "edit policy",
        ("POST", "/api/objects/{id}/handover") => "hand over",
        ("DELETE", "/api/objects/{id}/handover") => "cancel or decline hand over",
        ("POST", "/api/objects/{id}/takeover") => "take over",
        ("PUT", "/api/objects/{id}/owner") => "set owner",
        ("DELETE", "/api/inbox/{id}") => "dismiss inbox notice",
        ("POST", "/api/inbox/{id}/move") => "move from inbox",
        ("POST", "/api/trash/{id}/restore") => "put back from the Trash",
        ("PUT", "/api/settings/system/{key}") => "change a system-wide setting",
        ("DELETE", "/api/settings/system/{key}") => "reset a system-wide setting",
        ("PUT", "/api/settings/mine/{key}") => "change a personal setting",
        ("DELETE", "/api/settings/mine/{key}") => "reset a personal setting",
        ("POST", "/api/nodes/{id}/export") => "export definitions",
        ("POST", "/api/nodes/{id}/import") => "import definitions",
        ("POST", "/api/link/import") => "import the linked directory",
        ("POST", "/api/users") => "add user",
        ("DELETE", "/api/users/{id}") => "delete user",
        ("PUT", "/api/users/{id}/password") => "set password",
        ("DELETE", "/api/users/{id}/totp") => "remove a user's 2FA",
        ("PUT", "/api/me/password") => "change own password",
        ("POST", "/api/oauth/approve") => "connect an AI agent",
        ("DELETE", "/api/me/agents/{id}") => "disconnect an AI agent",
        ("POST", "/api/me/totp") => "start setting up 2FA",
        ("POST", "/api/me/totp/confirm") => "set up 2FA",
        ("DELETE", "/api/me/totp") => "remove own 2FA",
        ("PUT", "/api/groups/{id}") => "edit group",
        ("DELETE", "/api/groups/{id}") => "delete group",
        ("POST", "/api/actions") => "add action",
        ("PUT", "/api/actions/{name}") => "edit action",
        ("DELETE", "/api/actions/{name}") => "delete action",
        ("POST", "/api/types") => "add type",
        ("PUT", "/api/types/{name}") => "edit type",
        ("DELETE", "/api/types/{name}") => "delete type",
        _ => "",
    };
    if a.is_empty() {
        format!("{m} {route}")
    } else {
        a.to_string()
    }
}

/// Uuids in a JSON response worth logging: ids of what was made.
fn response_ids(v: &Value, out: &mut Vec<Uuid>) {
    match v {
        Value::Array(a) => a.iter().for_each(|x| response_ids(x, out)),
        Value::Object(o) => {
            for k in ["id", "object_id", "node_id"] {
                if let Some(id) = o
                    .get(k)
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse().ok())
                    && !out.contains(&id)
                {
                    out.push(id);
                }
            }
        }
        _ => {}
    }
}

/// The middleware. Reads pass through unlogged.
pub async fn record(State(s): State<AppState>, req: Request, next: Next) -> Response {
    let method = req.method().clone();
    if method == Method::GET || method == Method::HEAD {
        return next.run(req).await;
    }
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| req.uri().path().to_string());
    // Checking a draft changes nothing; the editor does it while one types.
    if matches!(
        route.as_str(),
        "/api/objects/{id}/workflow/check"
            | "/api/scripts/check"
            | "/api/nodes/{id}/import/preview"
            | "/api/link/import/preview"
    ) {
        return next.run(req).await;
    }
    let mut ids: Vec<Uuid> = req
        .uri()
        .path()
        .split('/')
        .filter_map(|p| p.parse().ok())
        .collect();
    let (parts, body) = req.into_parts();
    let Some((login, user)) = request_users(&parts.headers, &parts.extensions) else {
        return next.run(Request::from_parts(parts, body)).await;
    };
    let god = crate::access::god_requested(&parts.headers);
    let agent = parts
        .extensions
        .get::<crate::oauth::Agent>()
        .map(|a| a.name.clone());
    let res = next.run(Request::from_parts(parts, body)).await;
    let status = res.status();
    let res = if method == Method::POST && status.is_success() {
        let (rp, rb) = res.into_parts();
        match to_bytes(rb, 4 * 1024 * 1024).await {
            Ok(bytes) => {
                if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                    response_ids(&v, &mut ids);
                }
                Response::from_parts(rp, Body::from(bytes))
            }
            Err(_) => Response::from_parts(rp, Body::empty()),
        }
    } else {
        res
    };
    let db = s.db.clone();
    let act = action(&method, &route);
    tokio::spawn(async move {
        let r = sqlx::query(
            "insert into activity_log (login_id, login_name, actor_id, actor_name, action, method, route, status, ids, god, agent) \
             values ((select id from users where username = $1), $1, \
                     (select id from users where username = $2), $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(&login)
        .bind(&user)
        .bind(&act)
        .bind(method.as_str())
        .bind(&route)
        .bind(i32::from(status.as_u16()))
        .bind(&ids)
        .bind(god && status.is_success())
        .bind(&agent)
        .execute(&db)
        .await;
        if let Err(e) = r {
            tracing::error!("cannot write the activity log: {e}");
        }
    });
    res
}

#[derive(Debug, Serialize, FromRow)]
pub struct Entry {
    pub id: i64,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub login_name: String,
    pub actor_name: String,
    pub action: String,
    pub route: String,
    pub status: i32,
    pub ids: Vec<Uuid>,
    /// Done in god mode, past every policy.
    pub god: bool,
    /// The AI agent that did it for its user, if one did.
    pub agent: Option<String>,
}

/// What an id in the log is, to show and to go to.
#[derive(Debug, Serialize, FromRow)]
pub struct Ref {
    pub id: Uuid,
    /// object, leaf, node, user, group or role.
    pub kind: String,
    pub name: String,
    /// Where to go to see it: a folder, and an entry to select in it.
    pub node_id: Option<Uuid>,
    pub leaf_id: Option<Uuid>,
}

#[derive(Debug, Serialize)]
pub struct Page {
    pub entries: Vec<Entry>,
    pub refs: HashMap<Uuid, Ref>,
}

/// A page of the log, newest first. Administrators only.
pub async fn page(
    db: &PgPool,
    who: &Actor,
    before: Option<i64>,
    limit: i64,
    user: Option<&str>,
    object: Option<Uuid>,
) -> AppResult<Page> {
    if !who.is_admin() {
        return Err(AppError::Forbidden(
            "only administrators read the activity log".into(),
        ));
    }
    let entries: Vec<Entry> = sqlx::query_as(
        "select id, at, login_name, actor_name, action, route, status, ids, god, agent from activity_log \
         where ($1::bigint is null or id < $1) \
           and ($2::text is null or actor_name = $2 or login_name = $2) \
           and ($3::uuid is null or $3 = any(ids)) \
         order by id desc limit $4",
    )
    .bind(before)
    .bind(user)
    .bind(object)
    .bind(limit.clamp(1, 1000))
    .fetch_all(db)
    .await?;
    let all: Vec<Uuid> = entries.iter().flat_map(|e| e.ids.iter().copied()).collect();
    let refs: Vec<Ref> = sqlx::query_as(
        "select o.id, 'object' as kind, o.name, \
           (select l.node_id from leaves l where l.object_id = o.id order by l.id limit 1) as node_id, \
           (select l.id from leaves l where l.object_id = o.id order by l.id limit 1) as leaf_id \
         from objects o where o.id = any($1) \
         union all select l.id, 'leaf', l.name, l.node_id, l.id from leaves l where l.id = any($1) \
         union all select n.id, 'node', n.name, n.id, null from nodes n where n.id = any($1) \
         union all select p.id, p.kind::text, p.name, null, null from principals p \
           where p.id = any($1) and p.object_id is null",
    )
    .bind(&all)
    .fetch_all(db)
    .await?;
    Ok(Page {
        entries,
        refs: refs.into_iter().map(|r| (r.id, r)).collect(),
    })
}

/// One side of a change: what an object looked like.
#[derive(Debug, Serialize, FromRow)]
pub struct Version {
    pub name: String,
    #[sqlx(rename = "type")]
    #[serde(rename = "type")]
    pub object_type: String,
    pub owner: Option<String>,
    pub policy: Option<String>,
    pub text_content: Option<String>,
    pub form_data: Option<Value>,
    pub size: Option<i32>,
}

#[derive(Debug, Serialize)]
pub struct Change {
    pub id: Uuid,
    /// The object's name, for changes that are only in entries or members.
    pub name: String,
    /// A policy's entries or a group's members, before and after, readable.
    pub entries_before: Option<Vec<String>>,
    pub entries_after: Option<Vec<String>>,
    /// None when the object was made by this action.
    pub before: Option<Version>,
    /// None when the object was deleted by this action.
    pub after: Option<Version>,
}

macro_rules! version_cols {
    () => {
        "o.name, o.type, (select username from users u where u.id = o.owner_id) as owner, \
     (select a.name from objects a where a.id = o.acl_id) as policy, o.text_content, o.form_data, \
     octet_length(o.bytes) as size"
    };
}

/// What a logged action changed in each object it involved: the version saved
/// in `object_history` by that action, and the one after it.
pub async fn changes(db: &PgPool, who: &Actor, entry: i64) -> AppResult<Vec<Change>> {
    if !who.is_admin() {
        return Err(AppError::Forbidden(
            "only administrators read the activity log".into(),
        ));
    }
    let (at, ids): (OffsetDateTime, Vec<Uuid>) =
        sqlx::query_as("select at, ids from activity_log where id = $1")
            .bind(entry)
            .fetch_optional(db)
            .await?
            .ok_or_else(|| AppError::NotFound("no such log entry".into()))?;
    let mut out = Vec::new();
    for id in ids {
        // The version this action replaced: saved just before it was logged.
        let before: Option<(i64, OffsetDateTime)> = sqlx::query_as(
            "select history_id, replaced_at from object_history where id = $1 \
             and replaced_at <= $2 and replaced_at > $2 - interval '30 seconds' \
             order by replaced_at desc, history_id desc limit 1",
        )
        .bind(id)
        .bind(at)
        .fetch_optional(db)
        .await?;
        let entries = entry_sets(db, id, at).await?;
        let Some((hid, replaced)) = before else {
            if let Some((b, a)) = entries {
                let name: String = sqlx::query_scalar("select name from objects where id = $1")
                    .bind(id)
                    .fetch_optional(db)
                    .await?
                    .unwrap_or_default();
                out.push(Change {
                    id,
                    name,
                    entries_before: Some(b),
                    entries_after: Some(a),
                    before: None,
                    after: None,
                });
            }
            continue;
        };
        let old: Version = sqlx::query_as(concat!(
            "select ",
            version_cols!(),
            " from object_history o where history_id = $1"
        ))
        .bind(hid)
        .fetch_one(db)
        .await?;
        // The next saved version, or the object as it is now.
        let next: Option<Version> = sqlx::query_as(concat!(
            "select ",
            version_cols!(),
            " from object_history o where id = $1 and replaced_at > $2 \
             order by replaced_at, history_id limit 1"
        ))
        .bind(id)
        .bind(replaced)
        .fetch_optional(db)
        .await?;
        let after = match next {
            Some(v) => Some(v),
            None => {
                sqlx::query_as(concat!(
                    "select ",
                    version_cols!(),
                    " from objects o where id = $1"
                ))
                .bind(id)
                .fetch_optional(db)
                .await?
            }
        };
        let (entries_before, entries_after) = entries.unzip();
        out.push(Change {
            id,
            name: old.name.clone(),
            entries_before,
            entries_after,
            before: Some(old),
            after,
        });
    }
    Ok(out)
}

/// The targets of an entry's change-policy right, as text to append.
macro_rules! targets {
    ($e:literal) => {
        concat!(
            "coalesce(' (change policy only to ' || (select string_agg(coalesce(o_.name, n_.name, '?'), ', ') \
             from unnest(", $e, ".policy_targets) t_(id) left join objects o_ on o_.id = t_.id \
             left join nodes n_ on n_.id = t_.id) || ')', '')"
        )
    };
}

/// A policy's entries or a group's members as they were before the action
/// logged at `at` and after it, when the action replaced them.
async fn entry_sets(
    db: &PgPool,
    object: Uuid,
    at: OffsetDateTime,
) -> AppResult<Option<(Vec<String>, Vec<String>)>> {
    // An access policy: its entries, "who: rights".
    let t: Option<OffsetDateTime> = sqlx::query_scalar(
        "select max(replaced_at) from aces_history where acl_id = $1 \
         and replaced_at <= $2 and replaced_at > $2 - interval '30 seconds'",
    )
    .bind(object)
    .bind(at)
    .fetch_one(db)
    .await?;
    if let Some(t) = t {
        let before: Vec<String> = sqlx::query_scalar(concat!(
            "select coalesce(p.name, '(deleted)') || ': ' || array_to_string(h.rights, ', ') || ",
            targets!("h"),
            " from aces_history h left join principals p on p.id = h.principal_id \
             where h.acl_id = $1 and h.replaced_at = $2 order by h.position"
        ))
        .bind(object)
        .bind(t)
        .fetch_all(db)
        .await?;
        let next: Option<OffsetDateTime> = sqlx::query_scalar(
            "select min(replaced_at) from aces_history where acl_id = $1 and replaced_at > $2",
        )
        .bind(object)
        .bind(t)
        .fetch_one(db)
        .await?;
        let after: Vec<String> = match next {
            Some(n) => sqlx::query_scalar(
                concat!("select coalesce(p.name, '(deleted)') || ': ' || array_to_string(h.rights, ', ') || ",
                targets!("h"),
                " from aces_history h left join principals p on p.id = h.principal_id \
                 where h.acl_id = $1 and h.replaced_at = $2 order by h.position"),
            )
            .bind(object)
            .bind(n)
            .fetch_all(db)
            .await?,
            None => {
                sqlx::query_scalar(
                    concat!("select p.name || ': ' || array_to_string(a.rights, ', ') || ",
                    targets!("a"),
                    " from aces a join principals p on p.id = a.principal_id \
                 where a.acl_id = $1 order by a.position"),
                )
                .bind(object)
                .fetch_all(db)
                .await?
            }
        };
        return Ok(Some((before, after)));
    }
    // A group or role: its members, by name.
    let group: Option<Uuid> = sqlx::query_scalar("select id from principals where object_id = $1")
        .bind(object)
        .fetch_optional(db)
        .await?;
    let Some(group) = group else { return Ok(None) };
    let t: Option<OffsetDateTime> = sqlx::query_scalar(
        "select max(replaced_at) from memberships_history where group_id = $1 \
         and replaced_at <= $2 and replaced_at > $2 - interval '30 seconds'",
    )
    .bind(group)
    .bind(at)
    .fetch_one(db)
    .await?;
    let Some(t) = t else { return Ok(None) };
    let before: Vec<String> = sqlx::query_scalar(
        "select coalesce(p.name, '(deleted)') from memberships_history h \
         left join principals p on p.id = h.member_id \
         where h.group_id = $1 and h.replaced_at = $2 order by 1",
    )
    .bind(group)
    .bind(t)
    .fetch_all(db)
    .await?;
    let next: Option<OffsetDateTime> = sqlx::query_scalar(
        "select min(replaced_at) from memberships_history where group_id = $1 and replaced_at > $2",
    )
    .bind(group)
    .bind(t)
    .fetch_one(db)
    .await?;
    let after: Vec<String> = match next {
        Some(n) => {
            sqlx::query_scalar(
                "select coalesce(p.name, '(deleted)') from memberships_history h \
             left join principals p on p.id = h.member_id \
             where h.group_id = $1 and h.replaced_at = $2 order by 1",
            )
            .bind(group)
            .bind(n)
            .fetch_all(db)
            .await?
        }
        None => {
            sqlx::query_scalar(
                "select p.name from memberships m join principals p on p.id = m.member_id \
             where m.group_id = $1 order by 1",
            )
            .bind(group)
            .fetch_all(db)
            .await?
        }
    };
    Ok(Some((before, after)))
}

/// One version of an object's content, numbered from 1, oldest first.
#[derive(Debug, Serialize)]
pub struct VersionInfo {
    pub number: usize,
    /// The saved version's id in `object_history`; none for the current one.
    pub history_id: Option<i64>,
    /// When this version was made.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub current: bool,
}

/// A history id (none for the current row), when it was made, and content.
type VersionRow = (Option<i64>, OffsetDateTime, Option<Value>, Option<String>);

/// Only an administrator acting as themselves sees old versions.
fn need_own_admin(who: &Actor) -> AppResult<()> {
    if !who.is_admin() || who.on_behalf_of.is_some() {
        return Err(AppError::Forbidden(
            "only administrators, acting as themselves, see earlier versions".into(),
        ));
    }
    Ok(())
}

/// The versions of an object's content: its history rows whose content
/// differs from the one before, and the current one.
pub async fn versions(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Vec<VersionInfo>> {
    need_own_admin(who)?;
    let rows: Vec<VersionRow> = sqlx::query_as(
        "select history_id, updated_at, form_data, text_content from object_history where id = $1 \
         union all select null, updated_at, form_data, text_content from objects where id = $1 \
         order by 1 nulls last",
    )
    .bind(id)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Err(AppError::NotFound("no such object".into()));
    }
    let mut out: Vec<VersionInfo> = Vec::new();
    let mut last: Option<(Option<Value>, Option<String>)> = None;
    let n = rows.len();
    for (i, (hid, at, fd, tx)) in rows.into_iter().enumerate() {
        let content = (fd, tx);
        let current = i + 1 == n;
        if last.as_ref() == Some(&content) {
            // Only the name, owner or policy changed: the same content.
            if current && let Some(v) = out.last_mut() {
                v.history_id = None;
                v.current = true;
            }
            continue;
        }
        last = Some(content);
        out.push(VersionInfo {
            number: out.len() + 1,
            history_id: hid,
            at,
            current,
        });
    }
    Ok(out)
}

/// One saved version's form data.
pub async fn version(db: &PgPool, who: &Actor, id: Uuid, history_id: i64) -> AppResult<Value> {
    need_own_admin(who)?;
    let v: Option<Option<Value>> = sqlx::query_scalar(
        "select form_data from object_history where id = $1 and history_id = $2",
    )
    .bind(id)
    .bind(history_id)
    .fetch_optional(db)
    .await?;
    v.flatten()
        .ok_or_else(|| AppError::NotFound("no such version".into()))
}
