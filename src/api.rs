//! JSON API for trees, nodes, leaves and object content.
//!
//! There is no login yet: requests act as the user named in the
//! `X-Officia-User` header, `admin` by default (see [`Actor`]), and `main`
//! mounts this API only in development mode.

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    AppState,
    access::{self, Ace, ActionIn, Actor, Target},
    auth,
    error::{AppError, AppResult},
    exchange, groups, owners, relations, runs, script,
    tree::{self, Content},
    types, users, workflow,
};

/// The most an upload request may carry; the setting `files.max_upload_mib`
/// sets the limit below it.
const HARD_UPLOAD: usize = 1024 * 1024 * 1024;

/// The upload limit of the settings, in bytes.
async fn max_upload(db: &sqlx::PgPool) -> AppResult<usize> {
    let mib = crate::settings::int(db, crate::settings::UPLOAD_MIB).await?;
    Ok((mib.max(1) as usize * 1024 * 1024).min(HARD_UPLOAD))
}

/// Logging in and out: the routes that work without a session.
pub fn public() -> Router<AppState> {
    Router::new()
        .route("/api/login", post(log_in))
        .route("/api/login/code", post(log_in_code))
        .route("/api/logout", post(log_out))
        .route("/api/session", get(session_state))
        .route("/o/{id}", get(permalink))
}

/// The permanent link of an object: `/o/<id>` opens it wherever it is now.
/// The trees page finds a place of it the user may see, and opens it there.
async fn permalink(Path(id): Path<Uuid>) -> impl IntoResponse {
    axum::response::Redirect::to(&format!("/trees/?open={id}"))
}

/// The data API: every route needs a verified session.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/me/password", axum::routing::put(change_password))
        .route("/api/me/totp", post(totp_start).delete(totp_remove))
        .route("/api/me/totp/confirm", post(totp_confirm))
        .route(
            "/api/users/{id}/totp",
            axum::routing::delete(remove_user_totp),
        )
        .route("/api/trees", get(list_trees).post(create_tree))
        .route("/api/trees/{id}", axum::routing::delete(delete_tree))
        .route("/api/nodes", post(create_node))
        .route(
            "/api/nodes/{id}",
            get(listing).patch(rename_node).delete(delete_node),
        )
        .route("/api/nodes/{id}/children", get(children))
        .route("/api/nodes/{id}/stats", get(stats))
        .route("/api/nodes/{id}/objects", post(add_object))
        .route(
            "/api/nodes/{id}/upload",
            post(upload).layer(DefaultBodyLimit::max(HARD_UPLOAD)),
        )
        .route("/api/leaves", post(link_object))
        .route(
            "/api/leaves/{id}",
            get(get_leaf).patch(rename_leaf).delete(delete_leaf),
        )
        .route("/api/leaves/{id}/duplicate", post(duplicate_leaf))
        .route("/api/move", post(move_items))
        .route("/api/link", post(link_leaves))
        .route("/api/objects/{id}/content", get(content).put(put_content))
        .route("/api/objects", get(list_objects))
        .route("/api/objects/{id}/form", get(get_form).put(put_form))
        .route("/api/objects/{id}/type", axum::routing::put(put_type))
        .route(
            "/api/objects/{id}/handover",
            get(handover_candidates)
                .post(start_handover)
                .delete(cancel_handover),
        )
        .route("/api/objects/{id}/takeover", post(take_over))
        .route("/api/objects/{id}/owner", axum::routing::put(put_owner))
        .route("/api/inbox", get(inbox))
        .route("/api/log", get(activity_log))
        .route("/api/objects/{id}/versions", get(object_versions))
        .route("/api/objects/{id}/versions/{hid}", get(object_version))
        .route(
            "/api/objects/{id}/visible/{field}",
            axum::routing::put(put_visible),
        )
        .route("/api/log/{id}/changes", get(log_changes))
        .route("/api/users", get(list_users).post(create_user))
        .route("/api/users/{id}", axum::routing::delete(delete_user))
        .route("/api/users/{id}/password", axum::routing::put(set_password))
        .route("/api/inbox/{id}", axum::routing::delete(dismiss_notice))
        .route("/api/inbox/{id}/move", post(move_from_inbox))
        .route("/api/settings", get(settings_list))
        .route("/api/settings/ui", get(settings_ui))
        .route(
            "/api/settings/system/{key}",
            axum::routing::put(settings_put_system).delete(settings_reset_system),
        )
        .route(
            "/api/settings/mine/{key}",
            axum::routing::put(settings_put_mine).delete(settings_reset_mine),
        )
        .route("/api/trash", get(trash_list))
        .route("/api/trash/{id}/restore", post(trash_restore))
        .route("/api/scripts/check", post(check_script))
        .route("/api/tests/check", post(check_test))
        .route("/api/tests/run", post(run_tests))
        .route("/api/tests/run-source", post(run_test_source))
        .route("/api/nodes/{id}/export", post(export_folder))
        .route("/api/link", get(link_status))
        .route("/api/link/import/preview", post(link_preview))
        .route("/api/link/import", post(link_import))
        .route(
            "/api/nodes/{id}/import/preview",
            post(preview_import).layer(DefaultBodyLimit::max(exchange::HARD_MAX)),
        )
        .route(
            "/api/nodes/{id}/import",
            post(run_import).layer(DefaultBodyLimit::max(exchange::HARD_MAX)),
        )
        .route("/api/objects/{id}/locked", get(form_locked))
        .route("/api/workflows", get(startable_workflows))
        .route("/api/nodes/{id}/runs", post(start_run))
        .route("/api/objects/{id}/run", get(get_run))
        .route("/api/objects/{id}/run/step", post(run_step))
        .route(
            "/api/objects/{id}/run/attachments/{object}",
            axum::routing::put(attach).delete(detach),
        )
        .route("/api/objects/{id}/workflow", get(get_workflow))
        .route("/api/objects/{id}/workflow/check", post(check_workflow))
        .route("/api/objects/{id}/workflow/publish", post(publish_workflow))
        .route(
            "/api/objects/{id}/workflow/versions/{version}",
            get(workflow_version),
        )
        .route("/api/limits", get(limits))
        .route("/api/objects/{id}/placements", get(placements))
        .route("/api/objects/{id}/related", get(related))
        .route("/api/relations", post(relate))
        .route("/api/relations/{id}", axum::routing::delete(unrelate))
        .route("/api/relation-kinds", get(relation_kinds))
        .route(
            "/api/relation-kinds/{name}",
            get(relation_kind).delete(delete_relation_kind),
        )
        .route("/api/search", get(search))
        .route("/api/me", get(me))
        .route("/api/actions", get(list_actions).post(create_action))
        .route(
            "/api/actions/{name}",
            axum::routing::put(update_action).delete(delete_action),
        )
        .route(
            "/api/groups/{id}",
            get(get_group).put(put_group).delete(delete_group),
        )
        .route("/api/types", get(list_types).post(create_type))
        .route(
            "/api/types/{name}",
            get(get_type).put(update_type).delete(delete_type),
        )
        .route("/api/objects/{id}/rights", get(object_rights))
        .route("/api/principals", get(principals))
        .route("/api/principals/{id}/users", get(group_users))
        .route("/api/acls", get(list_acls))
        .route("/api/acl-folders", get(acl_folders))
        .route("/api/acls/{id}", get(get_acl).put(put_acl))
        .route(
            "/api/nodes/{id}/acl",
            get(node_acl_choices).put(set_node_acl),
        )
        .route("/api/nodes/{id}/types", axum::routing::put(set_node_types))
        .route(
            "/api/leaves/{id}/acl",
            get(leaf_acl_choices).put(set_leaf_acl),
        )
        .route(
            "/api/objects/{id}/acl",
            get(object_acl_choices).put(set_object_acl),
        )
}

#[derive(Deserialize)]
struct NameBody {
    name: String,
}

#[derive(Deserialize)]
struct NewNode {
    parent_id: Uuid,
    name: String,
}

#[derive(Deserialize, Default)]
struct ListQuery {
    #[serde(default)]
    deep: bool,
}

#[derive(Deserialize)]
struct MoveBody {
    target_id: Uuid,
    #[serde(default)]
    node_ids: Vec<Uuid>,
    #[serde(default)]
    leaf_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
struct LinkBody {
    target_id: Uuid,
    leaf_ids: Vec<Uuid>,
}

#[derive(Deserialize)]
struct LinkObject {
    node_id: Uuid,
    object_id: Uuid,
    name: Option<String>,
}

#[derive(Deserialize)]
struct NewObject {
    #[serde(rename = "type")]
    object_type: String,
    name: String,
    /// "text", "form", "acl", or "group" (with type "group" or "role").
    kind: String,
    /// A string for text, any JSON value for form data, a list of entries
    /// `{principal_id, rights}` for an access policy, a list of principal
    /// ids for the members of a group.
    content: Value,
    /// For form data: the form definition it fills in.
    #[serde(default)]
    form_schema: Option<Uuid>,
}

async fn list_trees(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::list_trees(&s.db, &who).await?))
}

async fn create_tree(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<NameBody>,
) -> AppResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        Json(tree::create_tree(&s.db, &who, &b.name).await?),
    ))
}

async fn delete_tree(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    tree::delete_tree(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn listing(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::listing(&s.db, &who, id, q.deep).await?))
}

async fn children(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::children(&s.db, &who, id).await?))
}

async fn stats(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::stats(&s.db, &who, id).await?))
}

async fn create_node(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<NewNode>,
) -> AppResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        Json(tree::create_node(&s.db, &who, b.parent_id, &b.name).await?),
    ))
}

async fn rename_node(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<NameBody>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::rename_node(&s.db, &who, id, &b.name).await?))
}

async fn delete_node(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    tree::delete_node(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn move_items(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<MoveBody>,
) -> AppResult<StatusCode> {
    tree::move_items(&s.db, &who, b.target_id, &b.node_ids, &b.leaf_ids).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn link_leaves(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<LinkBody>,
) -> AppResult<impl IntoResponse> {
    let created = tree::link_leaves(&s.db, &who, b.target_id, &b.leaf_ids).await?;
    Ok(Json(
        json!({ "created": created, "skipped": b.leaf_ids.len() as u64 - created }),
    ))
}

async fn link_object(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<LinkObject>,
) -> AppResult<impl IntoResponse> {
    let leaf = tree::link_object(&s.db, &who, b.node_id, b.object_id, b.name.as_deref()).await?;
    Ok((StatusCode::CREATED, Json(leaf)))
}

async fn get_leaf(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::leaf(&s.db, &who, id).await?))
}

/// Copies the object behind a leaf into the same folder.
async fn duplicate_leaf(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        Json(tree::duplicate(&s.db, &who, id).await?),
    ))
}

async fn rename_leaf(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<NameBody>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::rename_leaf(&s.db, &who, id, &b.name).await?))
}

async fn delete_leaf(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    tree::delete_leaf(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_object(
    State(s): State<AppState>,
    who: Actor,
    Path(node_id): Path<Uuid>,
    Json(b): Json<NewObject>,
) -> AppResult<impl IntoResponse> {
    let content = match (b.kind.as_str(), b.content) {
        ("text", Value::String(t)) => Content::Text(t),
        ("text", _) => return Err(AppError::BadRequest("text content must be a string".into())),
        ("form", v) => Content::Form(v),
        ("group", v) => Content::Group(
            serde_json::from_value(v)
                .map_err(|e| AppError::BadRequest(format!("bad members: {e}")))?,
        ),
        ("acl", v) => Content::Acl(
            serde_json::from_value(v)
                .map_err(|e| AppError::BadRequest(format!("bad access entries: {e}")))?,
        ),
        _ => {
            return Err(AppError::BadRequest(
                "kind must be \"text\", \"form\", \"acl\" or \"group\"".into(),
            ));
        }
    };
    let mut leaf = tree::add_object(&s.db, &who, node_id, &b.object_type, &b.name, content).await?;
    if let Some(schema) = b.form_schema {
        tree::set_form_schema(&s.db, &who, leaf.object_id, schema).await?;
        leaf.form_schema = Some(schema);
    }
    Ok((StatusCode::CREATED, Json(leaf)))
}

/// Stores each uploaded file as a `file` object placed into the node.
async fn upload(
    State(s): State<AppState>,
    who: Actor,
    Path(node_id): Path<Uuid>,
    headers: axum::http::HeaderMap,
    mut form: Multipart,
) -> AppResult<impl IntoResponse> {
    let max = max_upload(&s.db).await?;
    let too_large = || {
        AppError::TooLarge(format!(
            "the upload is too large: at most {} MiB can be uploaded at once",
            max / (1024 * 1024)
        ))
    };
    // Refused before reading when the browser says how much comes.
    let said = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok());
    if said.is_some_and(|n| n > max) {
        return Err(too_large());
    }
    let upload_error = |e| upload_error(e, max);
    let mut created = Vec::new();
    let mut total = 0usize;
    while let Some(field) = form.next_field().await.map_err(upload_error)? {
        let Some(name) = field.file_name().map(str::to_string) else {
            continue;
        };
        let content_type = field.content_type().map(str::to_string);
        let bytes = field.bytes().await.map_err(upload_error)?.to_vec();
        total += bytes.len();
        if total > max {
            return Err(too_large());
        }
        let content = Content::File {
            content_type,
            bytes,
        };
        created.push(tree::add_object(&s.db, &who, node_id, "file", &name, content).await?);
    }
    if created.is_empty() {
        return Err(AppError::BadRequest("the upload contained no files".into()));
    }
    Ok((StatusCode::CREATED, Json(created)))
}

/// Serves an object's content. Uploaded files are untrusted, so the response
/// is sandboxed: an HTML file cannot run script with the application's origin.
async fn content(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    tree::object_rights(&s.db, &who, id).await?;
    type Row = (
        String,
        String,
        Option<String>,
        Option<Vec<u8>>,
        Option<String>,
        Option<Value>,
    );
    let (kind, name, content_type, bytes, text, form): Row = sqlx::query_as(
        "select kind::text, name, content_type, bytes, text_content, form_data from objects where id = $1",
    )
    .bind(id)
    .fetch_optional(&s.db)
    .await?
    .ok_or_else(|| AppError::NotFound("no such object".into()))?;

    let (body, ctype) = match kind.as_str() {
        "principal" => (
            serde_json::to_vec_pretty(&groups::group(&s.db, &who, id).await?)
                .map_err(anyhow::Error::from)?,
            "application/json".to_string(),
        ),
        "acl" => (
            serde_json::to_vec_pretty(&access::acl(&s.db, &who, id).await?)
                .map_err(anyhow::Error::from)?,
            "application/json".to_string(),
        ),
        "text" => (
            text.unwrap_or_default().into_bytes(),
            "text/plain; charset=utf-8".to_string(),
        ),
        "form" => (
            serde_json::to_vec_pretty(&form.unwrap_or(Value::Null)).map_err(anyhow::Error::from)?,
            "application/json".to_string(),
        ),
        _ => (
            bytes.unwrap_or_default(),
            content_type.unwrap_or_else(|| "application/octet-stream".into()),
        ),
    };
    Response::builder()
        .header(header::CONTENT_TYPE, ctype)
        .header(
            header::CONTENT_DISPOSITION,
            format!("inline; filename*=UTF-8''{}", percent_encode(&name)),
        )
        .header(header::CONTENT_SECURITY_POLICY, "sandbox")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(body))
        .map_err(|e| AppError::Internal(e.into()))
}

async fn placements(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::placements(&s.db, &who, id).await?))
}

async fn related(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(relations::related(&s.db, &who, id).await?))
}

async fn relate(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<relations::NewRelation>,
) -> AppResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        Json(relations::relate(&s.db, &who, &b).await?),
    ))
}

async fn unrelate(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    relations::unrelate(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct KindsQuery {
    /// Also where each kind is.
    #[serde(default)]
    paths: bool,
}

/// The relation kinds the user may read. Kinds are objects of type
/// `relation-kind`: they are made and changed like other objects.
async fn relation_kinds(
    State(s): State<AppState>,
    who: Actor,
    Query(q): Query<KindsQuery>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(relations::kinds(&s.db, &who, q.paths).await?))
}

async fn relation_kind(
    State(s): State<AppState>,
    who: Actor,
    Path(name): Path<String>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(relations::kind(&s.db, &who, &name).await?))
}

#[derive(Deserialize)]
struct DeleteKindQuery {
    /// Delete the kind also when objects are related by it, and those
    /// relations with it.
    #[serde(default)]
    with_relations: bool,
}

async fn delete_relation_kind(
    State(s): State<AppState>,
    who: Actor,
    Path(name): Path<String>,
    Query(q): Query<DeleteKindQuery>,
) -> AppResult<impl IntoResponse> {
    let n = relations::delete_kind(&s.db, &who, &name, q.with_relations).await?;
    Ok(Json(serde_json::json!({ "relations_deleted": n })))
}

#[derive(Deserialize)]
struct SearchQuery {
    #[serde(default)]
    q: String,
    /// Types, separated by commas.
    #[serde(default)]
    types: String,
    limit: Option<i64>,
}

/// Objects by name or id, for pickers.
async fn search(
    State(s): State<AppState>,
    who: Actor,
    Query(q): Query<SearchQuery>,
) -> AppResult<impl IntoResponse> {
    let types: Vec<String> = q
        .types
        .split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect();
    Ok(Json(
        relations::search(&s.db, &who, &q.q, &types, q.limit.unwrap_or(30)).await?,
    ))
}

/// The acting user and whether they may create trees.
async fn me(
    State(s): State<AppState>,
    who: Actor,
    login: auth::Login,
) -> AppResult<impl IntoResponse> {
    let login_admin = access::login_is_admin(&s.db, &login.name).await?;
    // Whether the user acted as is an administrator by membership; god mode
    // is offered only then.
    let actor_admin: bool = sqlx::query_scalar(
        "select exists (select 1 from memberships where group_id = $1 and member_id = $2)",
    )
    .bind(access::ADMINISTRATORS)
    .bind(who.user_id)
    .fetch_one(&s.db)
    .await?;
    let name: String = sqlx::query_scalar("select username from users where id = $1")
        .bind(who.user_id)
        .fetch_one(&s.db)
        .await?;
    let forest = who
        .rights_on(&s.db, access::forest_acl(&s.db).await?)
        .await?;
    let actions = access::actions_rights(&s.db, &who).await?;
    Ok(Json(json!({
        "id": who.user_id, "username": name,
        "forest_rights": forest, "actions_rights": actions,
        "admin": who.is_admin(),
        "acting_for_other": who.on_behalf_of.is_some(),
        "login_admin": login_admin, "god_allowed": login_admin && actor_admin, "god": who.god,
        "login": login.name,
        "act_as_allowed": login_admin && access::act_as_allowed(&s.db, s.dev).await?,
        "totp": auth::has_totp(&s.db, login.id).await?,
    })))
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct CodeBody {
    code: String,
}

async fn log_in(State(s): State<AppState>, Json(b): Json<LoginBody>) -> AppResult<Response> {
    match auth::login(&s.db, &b.username, &b.password).await {
        Ok(started) => {
            let what = if started.need_code {
                "password accepted"
            } else {
                "log in"
            };
            auth::log_event(&s.db, &b.username, what, 200).await;
            let cookie = auth::cookie(&started.token, !s.dev);
            Ok(([(header::SET_COOKIE, cookie)], Json(started)).into_response())
        }
        Err(e) => {
            auth::log_event(&s.db, &b.username, "failed login", 401).await;
            Err(e)
        }
    }
}

async fn log_in_code(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(b): Json<CodeBody>,
) -> AppResult<impl IntoResponse> {
    let token = auth::token(&headers)
        .ok_or_else(|| AppError::Unauthorized("enter the password first".into()))?;
    let pending = auth::session(&s.db, &token).await?;
    match auth::enter_code(&s.db, &token, &b.code).await {
        Ok(login) => {
            auth::log_event(&s.db, &login.name, "log in", 200).await;
            Ok(Json(json!({ "username": login.name })))
        }
        Err(e) => {
            if let Some((l, _)) = pending {
                auth::log_event(&s.db, &l.name, "wrong code", 401).await;
            }
            Err(e)
        }
    }
}

async fn log_out(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
) -> AppResult<impl IntoResponse> {
    if let Some(t) = auth::token(&headers) {
        if let Some((l, true)) = auth::session(&s.db, &t).await? {
            auth::log_event(&s.db, &l.name, "log out", 200).await;
        }
        auth::logout(&s.db, &t).await?;
    }
    Ok((
        [(header::SET_COOKIE, auth::cookie("", !s.dev))],
        StatusCode::NO_CONTENT,
    ))
}

/// Who is logged in, if anyone, and whether the code is still to come.
async fn session_state(
    State(s): State<AppState>,
    headers: axum::http::HeaderMap,
) -> AppResult<impl IntoResponse> {
    let found = match auth::token(&headers) {
        Some(t) => auth::session(&s.db, &t).await?,
        None => None,
    };
    Ok(Json(match found {
        Some((l, verified)) => json!({ "username": l.name, "need_code": !verified }),
        None => json!({ "username": null, "need_code": false }),
    }))
}

#[derive(Deserialize)]
struct PasswordChange {
    old: String,
    new: String,
}

async fn change_password(
    State(s): State<AppState>,
    login: auth::Login,
    headers: axum::http::HeaderMap,
    Json(b): Json<PasswordChange>,
) -> AppResult<impl IntoResponse> {
    let token = auth::token(&headers);
    auth::change_password(&s.db, &login, token.as_deref(), &b.old, &b.new).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PasswordBody {
    password: String,
}

#[derive(Deserialize)]
struct PasswordCode {
    password: String,
    code: String,
}

async fn totp_start(
    State(s): State<AppState>,
    login: auth::Login,
    Json(b): Json<PasswordBody>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(auth::totp_start(&s.db, &login, &b.password).await?))
}

async fn totp_confirm(
    State(s): State<AppState>,
    login: auth::Login,
    Json(b): Json<CodeBody>,
) -> AppResult<impl IntoResponse> {
    auth::totp_confirm(&s.db, &login, &b.code).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn totp_remove(
    State(s): State<AppState>,
    login: auth::Login,
    Json(b): Json<PasswordCode>,
) -> AppResult<impl IntoResponse> {
    auth::totp_remove(&s.db, &login, &b.password, &b.code).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_user_totp(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    users::remove_totp(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn principals(State(s): State<AppState>) -> AppResult<impl IntoResponse> {
    Ok(Json(access::principals(&s.db).await?))
}

async fn list_acls(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(access::list_acls(&s.db, &who).await?))
}

async fn get_acl(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(access::acl(&s.db, &who, id).await?))
}

#[derive(Deserialize)]
struct AcesBody {
    name: Option<String>,
    aces: Vec<Ace>,
}

async fn put_acl(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<AcesBody>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        access::set_aces(&s.db, &who, id, b.name.as_deref(), &b.aces).await?,
    ))
}

#[derive(Deserialize)]
struct SetAcl {
    acl_id: Uuid,
    #[serde(default)]
    recursive: bool,
}

async fn set_acl(
    s: &AppState,
    who: &Actor,
    t: Target,
    id: Uuid,
    b: SetAcl,
) -> AppResult<StatusCode> {
    access::set_acl(&s.db, who, t, id, b.acl_id, b.recursive).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The folders holding policies, to name as targets of change-policy.
async fn acl_folders(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(access::policy_folders(&s.db, &who).await?))
}

/// The policies the actor may put the thing under.
async fn node_acl_choices(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        access::acl_choices(&s.db, &who, Target::Node, id).await?,
    ))
}

async fn leaf_acl_choices(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        access::acl_choices(&s.db, &who, Target::Leaf, id).await?,
    ))
}

async fn object_acl_choices(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        access::acl_choices(&s.db, &who, Target::Object, id).await?,
    ))
}

async fn set_node_acl(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<SetAcl>,
) -> AppResult<StatusCode> {
    set_acl(&s, &who, Target::Node, id, b).await
}

#[derive(Deserialize)]
struct FolderTypes {
    types: Vec<String>,
    #[serde(default)]
    only: bool,
    #[serde(default)]
    recursive: bool,
}

/// Which object types a folder offers, and whether it takes only those.
async fn set_node_types(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<FolderTypes>,
) -> AppResult<StatusCode> {
    tree::set_types(&s.db, &who, id, &b.types, b.only, b.recursive).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn set_leaf_acl(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<SetAcl>,
) -> AppResult<StatusCode> {
    set_acl(&s, &who, Target::Leaf, id, b).await
}

async fn set_object_acl(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<SetAcl>,
) -> AppResult<StatusCode> {
    set_acl(&s, &who, Target::Object, id, b).await
}

/// RFC 5987 encoding for a file name in Content-Disposition.
fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn list_actions(State(s): State<AppState>) -> AppResult<impl IntoResponse> {
    Ok(Json(access::actions(&s.db).await?))
}

async fn create_action(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<ActionIn>,
) -> AppResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        Json(access::create_action(&s.db, &who, &b).await?),
    ))
}

async fn update_action(
    State(s): State<AppState>,
    who: Actor,
    Path(name): Path<String>,
    Json(b): Json<ActionIn>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(access::update_action(&s.db, &who, &name, &b).await?))
}

async fn delete_action(
    State(s): State<AppState>,
    who: Actor,
    Path(name): Path<String>,
) -> AppResult<StatusCode> {
    access::delete_action(&s.db, &who, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// What the acting user may do with an object: the built-in and custom
/// actions they hold on it. This is what scripts ask before acting.
async fn object_rights(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::object_rights(&s.db, &who, id).await?))
}

async fn get_group(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(groups::group(&s.db, &who, id).await?))
}

#[derive(Deserialize)]
struct GroupBody {
    name: Option<String>,
    members: Option<Vec<Uuid>>,
}

async fn put_group(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<GroupBody>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        groups::update_group(&s.db, &who, id, b.name.as_deref(), b.members.as_deref()).await?,
    ))
}

async fn delete_group(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    groups::delete_group(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_types(State(s): State<AppState>) -> AppResult<impl IntoResponse> {
    Ok(Json(types::types(&s.db).await?))
}

async fn get_type(
    State(s): State<AppState>,
    Path(name): Path<String>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(types::object_type(&s.db, &name).await?))
}

async fn create_type(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<types::TypeIn>,
) -> AppResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        Json(types::create_type(&s.db, &who, &b).await?),
    ))
}

async fn update_type(
    State(s): State<AppState>,
    who: Actor,
    Path(name): Path<String>,
    Json(b): Json<types::TypeIn>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(types::update_type(&s.db, &who, &name, &b).await?))
}

async fn delete_type(
    State(s): State<AppState>,
    who: Actor,
    Path(name): Path<String>,
) -> AppResult<impl IntoResponse> {
    types::delete_type(&s.db, &who, &name).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Replaces the content of a text object (a JSON string) or a form object
/// (any JSON).
async fn put_content(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<Value>,
) -> AppResult<StatusCode> {
    tree::set_content(&s.db, &who, id, b).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The users a person field on this group or role offers.
async fn group_users(
    State(s): State<AppState>,
    _who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(access::group_users(&s.db, id).await?))
}

#[derive(Deserialize)]
struct TypeQuery {
    #[serde(rename = "type")]
    object_type: String,
}

/// The objects of a type the acting user may read: `?type=form-definition`.
async fn list_objects(
    State(s): State<AppState>,
    who: Actor,
    Query(q): Query<TypeQuery>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        tree::objects_of_type(&s.db, &who, &q.object_type).await?,
    ))
}

/// The form definition (JSON Schema) a filled form fills in.
async fn get_form(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::form_of(&s.db, &who, id).await?))
}

#[derive(Deserialize)]
struct FormLink {
    form_schema: Uuid,
}

#[derive(Deserialize)]
struct UserPick {
    user_id: Uuid,
}

/// Whom to hand over to: a user, or a group whose first taker gets it.
#[derive(Deserialize)]
struct Recipient {
    user_id: Option<Uuid>,
    group_id: Option<Uuid>,
}

/// The users and groups a hand over can propose.
async fn handover_candidates(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(owners::recipients(&s.db, &who, id).await?))
}

async fn start_handover(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<Recipient>,
) -> AppResult<StatusCode> {
    match (b.user_id, b.group_id) {
        (Some(user), None) => owners::hand_over(&s.db, &who, id, user).await?,
        (None, Some(group)) => owners::hand_to_group(&s.db, &who, id, group).await?,
        _ => {
            return Err(AppError::BadRequest(
                "hand over to either a user or a group".into(),
            ));
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel_handover(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    owners::cancel(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn take_over(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    owners::take_over(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn put_owner(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<UserPick>,
) -> AppResult<StatusCode> {
    owners::set_owner(&s.db, &who, id, b.user_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct MoveTarget {
    node_id: Uuid,
    /// Also give the object the folder's policy.
    #[serde(default)]
    take_policy: bool,
}

/// The owner moves an object from their inbox into one of their folders.
async fn move_from_inbox(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<MoveTarget>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        owners::move_from_inbox(&s.db, &who, id, b.node_id, b.take_policy).await?,
    ))
}

async fn settings_list(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(json!({
        "admin": who.is_admin(),
        "items": crate::settings::list(&s.db, &who).await?,
    })))
}

/// The personal settings the pages apply: colours, refresh.
async fn settings_ui(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(crate::settings::ui(&s.db, &who).await?))
}

#[derive(Deserialize)]
struct SettingValue {
    value: serde_json::Value,
}

async fn settings_put(
    s: &AppState,
    who: &Actor,
    key: &str,
    level: crate::settings::Level,
    v: &serde_json::Value,
) -> AppResult<Json<serde_json::Value>> {
    crate::settings::set(&s.db, who, key, level, v).await?;
    Ok(Json(
        json!({ "items": crate::settings::list(&s.db, who).await? }),
    ))
}

async fn settings_put_system(
    State(s): State<AppState>,
    who: Actor,
    Path(key): Path<String>,
    Json(b): Json<SettingValue>,
) -> AppResult<impl IntoResponse> {
    settings_put(&s, &who, &key, crate::settings::Level::System, &b.value).await
}

async fn settings_put_mine(
    State(s): State<AppState>,
    who: Actor,
    Path(key): Path<String>,
    Json(b): Json<SettingValue>,
) -> AppResult<impl IntoResponse> {
    settings_put(&s, &who, &key, crate::settings::Level::Mine, &b.value).await
}

async fn settings_reset_system(
    State(s): State<AppState>,
    who: Actor,
    Path(key): Path<String>,
) -> AppResult<StatusCode> {
    crate::settings::reset(&s.db, &who, &key, crate::settings::Level::System).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn settings_reset_mine(
    State(s): State<AppState>,
    who: Actor,
    Path(key): Path<String>,
) -> AppResult<StatusCode> {
    crate::settings::reset(&s.db, &who, &key, crate::settings::Level::Mine).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn trash_list(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(crate::trash::list(&s.db, &who).await?))
}

#[derive(Deserialize)]
struct NodePick {
    node_id: Uuid,
}

/// Puts an object from the Trash back into a folder.
async fn trash_restore(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<NodePick>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        crate::trash::put_back(&s.db, &who, id, b.node_id).await?,
    ))
}

async fn dismiss_notice(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    owners::dismiss(&s.db, &who, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewUser {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct Password {
    password: String,
}

#[derive(Deserialize)]
struct Heir {
    owner_to: Option<Uuid>,
}

async fn list_users(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(users::list(&s.db, &who).await?))
}

async fn create_user(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<NewUser>,
) -> AppResult<impl IntoResponse> {
    let id = users::create(&s.db, &who, &b.username, &b.password).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

async fn set_password(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<Password>,
) -> AppResult<StatusCode> {
    users::set_password(&s.db, &who, id, &b.password).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Deletes a user; `?owner_to=` gives what they own to another user first.
async fn delete_user(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Query(q): Query<Heir>,
) -> AppResult<StatusCode> {
    users::delete(&s.db, &who, id, q.owner_to).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct LogQuery {
    before: Option<i64>,
    limit: Option<i64>,
    user: Option<String>,
    object: Option<Uuid>,
}

/// The activity log, newest first; administrators only.
async fn activity_log(
    State(s): State<AppState>,
    who: Actor,
    Query(q): Query<LogQuery>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        crate::audit::page(
            &s.db,
            &who,
            q.before,
            q.limit.unwrap_or(100),
            q.user.as_deref(),
            q.object,
        )
        .await?,
    ))
}

/// What one logged action changed: each object before and after.
async fn log_changes(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<i64>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(crate::audit::changes(&s.db, &who, id).await?))
}

/// Shows or hides a field of a filled form; body `true` or `false`.
async fn put_visible(
    State(s): State<AppState>,
    who: Actor,
    Path((id, field)): Path<(Uuid, String)>,
    Json(visible): Json<bool>,
) -> AppResult<StatusCode> {
    tree::set_field_visible(&s.db, &who, id, &field, visible).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The versions of an object's content; administrators acting as themselves.
async fn object_versions(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(crate::audit::versions(&s.db, &who, id).await?))
}

async fn object_version(
    State(s): State<AppState>,
    who: Actor,
    Path((id, hid)): Path<(Uuid, i64)>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(crate::audit::version(&s.db, &who, id, hid).await?))
}

#[derive(Deserialize)]
struct ScriptText {
    source: String,
}

/// Checks the text of a workflow test, which need not be saved. Nothing runs.
async fn check_test(
    State(s): State<AppState>,
    _: Actor,
    Json(b): Json<ScriptText>,
) -> AppResult<impl IntoResponse> {
    let max = script::max_size(&s.db).await?;
    Ok(Json(crate::script_test::check(b.source, max).await?))
}

/// Runs the tests of a test, a script, a workflow or a folder.
async fn run_tests(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<crate::script_test::Target>,
) -> AppResult<impl IntoResponse> {
    let ids = crate::script_test::tests_for(&s.db, &who, b.target).await?;
    Ok(Json(
        crate::script_test::run_tests(&s.db, &who, &ids).await?,
    ))
}

#[derive(Deserialize)]
struct TestSource {
    source: String,
    /// The saved test it is the text of: relative paths start at its folder.
    test: Option<Uuid>,
    /// Only this case.
    only: Option<String>,
}

/// Runs the text of a test, which need not be saved.
async fn run_test_source(
    State(s): State<AppState>,
    who: Actor,
    Json(b): Json<TestSource>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(
        crate::script_test::run_source(&s.db, &who, b.source, b.test, b.only).await?,
    ))
}

/// Checks the text of a script, which need not be saved. Nothing runs.
async fn check_script(
    State(s): State<AppState>,
    _: Actor,
    Json(b): Json<ScriptText>,
) -> AppResult<impl IntoResponse> {
    let max = script::max_size(&s.db).await?;
    Ok(Json(script::check(b.source, max).await?))
}

/// The definitions in a folder, as a ZIP.
async fn export_folder(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<Response> {
    let (name, bytes) = exchange::export(&s.db, &who, id).await?;
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " .-_()".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let disposition = format!(
        "attachment; filename=\"{ascii}\"; filename*=UTF-8''{}",
        name.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b".-_".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            })
            .collect::<String>()
    );
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        bytes,
    )
        .into_response())
}

/// The linked directory: which, and what is not written to it now.
async fn link_status(State(s): State<AppState>, _: Actor) -> Json<crate::link::Status> {
    Json(match &s.link {
        Some(l) => l.status().await,
        None => crate::link::Status {
            linked: false,
            dir: None,
            folder_id: None,
            folder_path: None,
            blocked: Vec::new(),
        },
    })
}

fn linked(s: &AppState) -> AppResult<&crate::link::Link> {
    s.link
        .as_deref()
        .ok_or_else(|| AppError::NotFound("no directory is linked".into()))
}

/// What importing the linked directory would do; nothing changes.
async fn link_preview(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(linked(&s)?.import(&s.db, &who, false).await?))
}

/// Imports the linked directory into its folder.
async fn link_import(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(linked(&s)?.import(&s.db, &who, true).await?))
}

#[derive(Deserialize)]
struct ImportFile {
    path: String,
    text: String,
}

#[derive(Deserialize)]
struct ImportFiles {
    files: Vec<ImportFile>,
}

/// The files of an import: a ZIP, or JSON `{"files": [{"path", "text"}]}`
/// as a browser sends a directory.
fn import_files(
    headers: &axum::http::HeaderMap,
    body: &[u8],
    lim: exchange::Limits,
) -> AppResult<Vec<(String, String)>> {
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if json {
        let f: ImportFiles = serde_json::from_slice(body)
            .map_err(|e| AppError::BadRequest(format!("the files cannot be read: {e}")))?;
        Ok(f.files.into_iter().map(|f| (f.path, f.text)).collect())
    } else {
        exchange::unzip(body, lim)
    }
}

/// What an import would do; nothing changes.
async fn preview_import(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> AppResult<impl IntoResponse> {
    let files = import_files(&headers, &body, exchange::limits(&s.db).await?)?;
    Ok(Json(exchange::import(&s.db, &who, id, files, false).await?))
}

/// Imports, unless something fails; the report says which.
async fn run_import(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> AppResult<impl IntoResponse> {
    let files = import_files(&headers, &body, exchange::limits(&s.db).await?)?;
    Ok(Json(exchange::import(&s.db, &who, id, files, true).await?))
}

/// Whether a filled form is the main form of a finished run.
async fn form_locked(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(runs::form_locked(&s.db, &who, id).await?))
}

/// The published workflows the user can start.
async fn startable_workflows(
    State(s): State<AppState>,
    who: Actor,
) -> AppResult<impl IntoResponse> {
    Ok(Json(runs::startable(&s.db, &who).await?))
}

#[derive(Deserialize)]
struct NewRun {
    workflow: Uuid,
    name: String,
}

/// Starts a run in a folder, with its main form.
async fn start_run(
    State(s): State<AppState>,
    who: Actor,
    Path(node): Path<Uuid>,
    Json(b): Json<NewRun>,
) -> AppResult<impl IntoResponse> {
    let leaf = runs::start(&s.db, &who, node, b.workflow, &b.name).await?;
    Ok((StatusCode::CREATED, Json(leaf)))
}

/// A run for its screen. Performs a due automatic step first.
async fn get_run(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(runs::view(&s.db, &who, id).await?))
}

#[derive(Deserialize)]
struct StepBody {
    action: String,
    /// The filled in form of the action, if it has one.
    input: Option<Value>,
    /// Who gets the run next, when the step hands it over.
    hand_to: Option<Uuid>,
}

async fn run_step(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<StepBody>,
) -> AppResult<StatusCode> {
    runs::step(&s.db, &who, id, &b.action, b.input, b.hand_to).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn attach(
    State(s): State<AppState>,
    who: Actor,
    Path((id, object)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    runs::attach(&s.db, &who, id, object).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn detach(
    State(s): State<AppState>,
    who: Actor,
    Path((id, object)): Path<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    runs::detach(&s.db, &who, id, object).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A workflow for its editor: the draft, its versions and its problems.
async fn get_workflow(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(workflow::overview(&s.db, &who, id).await?))
}

/// The problems of a draft given in the body; saves nothing.
async fn check_workflow(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(draft): Json<Value>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(workflow::check_draft(&s.db, &who, id, &draft).await?))
}

#[derive(Deserialize)]
struct PublishBody {
    version: String,
}

/// Freezes the stored draft as a version.
async fn publish_workflow(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<PublishBody>,
) -> AppResult<Json<Value>> {
    let warnings = workflow::publish(&s.db, &who, id, &b.version).await?;
    Ok(Json(json!({ "warnings": warnings })))
}

async fn workflow_version(
    State(s): State<AppState>,
    who: Actor,
    Path((id, v)): Path<(Uuid, String)>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(workflow::version(&s.db, &who, id, &v).await?))
}

async fn inbox(State(s): State<AppState>, who: Actor) -> AppResult<impl IntoResponse> {
    Ok(Json(owners::inbox(&s.db, &who).await?))
}

#[derive(Deserialize)]
struct TypeChange {
    #[serde(rename = "type")]
    ty: String,
}

/// Changes an object's type.
async fn put_type(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<TypeChange>,
) -> AppResult<StatusCode> {
    tree::set_type(&s.db, &who, id, &b.ty).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Limits the browser checks before it sends anything.
async fn limits(State(s): State<AppState>) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(json!({ "max_upload": max_upload(&s.db).await? })))
}

/// Explains a failed upload; a body over the limit gets its own message.
fn upload_error(e: axum::extract::multipart::MultipartError, max: usize) -> AppError {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        AppError::TooLarge(format!(
            "the upload is too large: at most {} MiB can be uploaded at once",
            max / (1024 * 1024)
        ))
    } else {
        AppError::BadRequest(format!("the upload failed: {}", e.body_text()))
    }
}

/// Links a filled form to its form definition.
async fn put_form(
    State(s): State<AppState>,
    who: Actor,
    Path(id): Path<Uuid>,
    Json(b): Json<FormLink>,
) -> AppResult<StatusCode> {
    tree::set_form_schema(&s.db, &who, id, b.form_schema).await?;
    Ok(StatusCode::NO_CONTENT)
}
