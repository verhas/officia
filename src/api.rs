//! JSON API for trees, nodes, leaves and object content.
//!
//! There is no login yet: every change is made as the development user
//! `admin`, and `main` mounts this API only in development mode.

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
    error::{AppError, AppResult},
    tree::{self, Content},
};

/// Largest upload accepted, in bytes.
const MAX_UPLOAD: usize = 100 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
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
            post(upload).layer(DefaultBodyLimit::max(MAX_UPLOAD)),
        )
        .route("/api/leaves", post(link_object))
        .route(
            "/api/leaves/{id}",
            get(get_leaf).patch(rename_leaf).delete(delete_leaf),
        )
        .route("/api/move", post(move_items))
        .route("/api/link", post(link_leaves))
        .route("/api/objects/{id}/content", get(content))
        .route("/api/objects/{id}/placements", get(placements))
}

/// The user changes are made as. Replaced by the session user once login exists.
async fn acting_user(s: &AppState) -> AppResult<Uuid> {
    sqlx::query_scalar("select id from users where username = 'admin'")
        .fetch_optional(&s.db)
        .await?
        .ok_or_else(|| AppError::Unauthorized("there is no development user `admin`".into()))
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
    /// "text" or "form".
    kind: String,
    /// A string for text, any JSON value for form data.
    content: Value,
}

async fn list_trees(State(s): State<AppState>) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::list_trees(&s.db).await?))
}

async fn create_tree(
    State(s): State<AppState>,
    Json(b): Json<NameBody>,
) -> AppResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        Json(tree::create_tree(&s.db, &b.name).await?),
    ))
}

async fn delete_tree(State(s): State<AppState>, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    tree::delete_tree(&s.db, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn listing(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<ListQuery>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::listing(&s.db, id, q.deep).await?))
}

async fn children(State(s): State<AppState>, Path(id): Path<Uuid>) -> AppResult<impl IntoResponse> {
    tree::node(&s.db, id).await?;
    Ok(Json(tree::children(&s.db, id).await?))
}

async fn stats(State(s): State<AppState>, Path(id): Path<Uuid>) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::stats(&s.db, id).await?))
}

async fn create_node(
    State(s): State<AppState>,
    Json(b): Json<NewNode>,
) -> AppResult<impl IntoResponse> {
    Ok((
        StatusCode::CREATED,
        Json(tree::create_node(&s.db, b.parent_id, &b.name).await?),
    ))
}

async fn rename_node(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(b): Json<NameBody>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::rename_node(&s.db, id, &b.name).await?))
}

async fn delete_node(State(s): State<AppState>, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    tree::delete_node(&s.db, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn move_items(State(s): State<AppState>, Json(b): Json<MoveBody>) -> AppResult<StatusCode> {
    tree::move_items(&s.db, b.target_id, &b.node_ids, &b.leaf_ids).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn link_leaves(
    State(s): State<AppState>,
    Json(b): Json<LinkBody>,
) -> AppResult<impl IntoResponse> {
    let created = tree::link_leaves(&s.db, b.target_id, &b.leaf_ids).await?;
    Ok(Json(
        json!({ "created": created, "skipped": b.leaf_ids.len() as u64 - created }),
    ))
}

async fn link_object(
    State(s): State<AppState>,
    Json(b): Json<LinkObject>,
) -> AppResult<impl IntoResponse> {
    let leaf = tree::link_object(&s.db, b.node_id, b.object_id, b.name.as_deref()).await?;
    Ok((StatusCode::CREATED, Json(leaf)))
}

async fn get_leaf(State(s): State<AppState>, Path(id): Path<Uuid>) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::leaf(&s.db, id).await?))
}

async fn rename_leaf(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Json(b): Json<NameBody>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::rename_leaf(&s.db, id, &b.name).await?))
}

async fn delete_leaf(State(s): State<AppState>, Path(id): Path<Uuid>) -> AppResult<StatusCode> {
    tree::delete_leaf(&s.db, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn add_object(
    State(s): State<AppState>,
    Path(node_id): Path<Uuid>,
    Json(b): Json<NewObject>,
) -> AppResult<impl IntoResponse> {
    let owner = acting_user(&s).await?;
    let content = match (b.kind.as_str(), b.content) {
        ("text", Value::String(t)) => Content::Text(t),
        ("text", _) => return Err(AppError::BadRequest("text content must be a string".into())),
        ("form", v) => Content::Form(v),
        _ => {
            return Err(AppError::BadRequest(
                "kind must be \"text\" or \"form\"".into(),
            ));
        }
    };
    let leaf = tree::add_object(&s.db, node_id, owner, &b.object_type, &b.name, content).await?;
    Ok((StatusCode::CREATED, Json(leaf)))
}

/// Stores each uploaded file as a `file` object placed into the node.
async fn upload(
    State(s): State<AppState>,
    Path(node_id): Path<Uuid>,
    mut form: Multipart,
) -> AppResult<impl IntoResponse> {
    let owner = acting_user(&s).await?;
    let mut created = Vec::new();
    while let Some(field) = form
        .next_field()
        .await
        .map_err(|e| AppError::BadRequest(format!("bad upload: {e}")))?
    {
        let Some(name) = field.file_name().map(str::to_string) else {
            continue;
        };
        let content_type = field.content_type().map(str::to_string);
        let bytes = field
            .bytes()
            .await
            .map_err(|e| AppError::BadRequest(format!("bad upload: {e}")))?
            .to_vec();
        let content = Content::File {
            content_type,
            bytes,
        };
        created.push(tree::add_object(&s.db, node_id, owner, "file", &name, content).await?);
    }
    if created.is_empty() {
        return Err(AppError::BadRequest("the upload contained no files".into()));
    }
    Ok((StatusCode::CREATED, Json(created)))
}

/// Serves an object's content. Uploaded files are untrusted, so the response
/// is sandboxed: an HTML file cannot run script with the application's origin.
async fn content(State(s): State<AppState>, Path(id): Path<Uuid>) -> AppResult<Response> {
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
    Path(id): Path<Uuid>,
) -> AppResult<impl IntoResponse> {
    Ok(Json(tree::placements(&s.db, id).await?))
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
