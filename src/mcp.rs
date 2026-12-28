//! The MCP server (docs/mcp.md): AI agents use Officia in their user's name.
//!
//! One endpoint, `POST /mcp`, speaks JSON-RPC as the Streamable HTTP
//! transport of the Model Context Protocol says, without sessions and without
//! a server-sent stream. The bearer token says who the user and the agent are
//! ([`crate::oauth`]).
//!
//! The tools do what the user could do on the pages, and nothing more: each
//! one calls the data API inside the server, as the user, so every access
//! policy applies as it does to the pages, and every change is in the
//! activity log with the agent's name. A read-only agent gets only the tools
//! that change nothing. What no agent may do at all: anything about logins,
//! passwords, 2FA, users, agents, or the `login.*` and `mcp.*` settings.

use std::sync::OnceLock;

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

use crate::{
    AppState,
    auth::Login,
    oauth::{self, Access, Agent},
    settings::{self, MCP_ACT_AS, MCP_GOD},
};

/// The data API without its session check, to call as the agent's user.
/// Set once at start.
pub static API: OnceLock<Router> = OnceLock::new();

/// The protocol versions this server speaks, newest first.
const VERSIONS: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26"];

/// The most text one tool answer carries.
const MAX_TEXT: usize = 200_000;

pub fn router() -> Router<AppState> {
    Router::new().route("/mcp", post(handle).get(no_stream).delete(no_stream))
}

/// No server-sent stream and no sessions to end.
async fn no_stream() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST")],
        "",
    )
        .into_response()
}

/// A browser page of another site must not reach the server through the
/// user's computer (DNS rebinding): an Origin, when sent, must be this host.
fn origin_ok(h: &HeaderMap) -> bool {
    let Some(origin) = h.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    origin.split_once("://").map(|(_, o)| o) == Some(host)
}

async fn handle(State(s): State<AppState>, h: HeaderMap, body: Bytes) -> Response {
    if !origin_ok(&h) {
        return (
            StatusCode::FORBIDDEN,
            "this origin may not use the MCP server",
        )
            .into_response();
    }
    let (login, agent) = match oauth::bearer(&s, &h).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return rpc_error(Value::Null, -32700, &format!("not JSON: {e}")),
    };
    if msg.is_array() {
        return rpc_error(Value::Null, -32600, "batches are not supported");
    }
    let Some(id) = msg.get("id").cloned() else {
        // A notification or a response: nothing to answer.
        return StatusCode::ACCEPTED.into_response();
    };
    let Some(method) = msg.get("method").and_then(Value::as_str) else {
        return StatusCode::ACCEPTED.into_response();
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let cx = Cx {
        s: s.clone(),
        login,
        agent,
        base: oauth::base(&s, &h),
    };
    match cx.dispatch(method, &params).await {
        Ok(result) => Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response(),
        Err((code, message)) => rpc_error(id, code, &message),
    }
}

fn rpc_error(id: Value, code: i64, message: &str) -> Response {
    Json(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }))
        .into_response()
}

/// One request's user and agent.
struct Cx {
    s: AppState,
    login: Login,
    agent: Agent,
    base: String,
}

/// A tool's answer: text for the agent, or why it failed.
type ToolResult = Result<Value, String>;

/// What a call of the data API answered.
struct Answer {
    status: u16,
    body: Value,
}

impl Answer {
    fn ok(self) -> ToolResult {
        if (200..300).contains(&self.status) {
            Ok(self.body)
        } else {
            let why = self
                .body
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| self.body.to_string());
            Err(format!("{} ({})", why, self.status))
        }
    }
}

/// Who the call acts as, for administrators' agents where the settings let
/// them.
#[derive(Default)]
struct As {
    user: Option<String>,
    god: bool,
}

impl Cx {
    async fn dispatch(&self, method: &str, p: &Value) -> Result<Value, (i64, String)> {
        match method {
            "initialize" => {
                let asked = p.get("protocolVersion").and_then(Value::as_str);
                let version = asked
                    .filter(|v| VERSIONS.contains(v))
                    .unwrap_or(VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {}, "resources": {}, "prompts": {} },
                    "serverInfo": {
                        "name": "officia", "title": "Officia",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": INSTRUCTIONS,
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tools().await })),
            "tools/call" => {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("");
                let args = p.get("arguments").cloned().unwrap_or(json!({}));
                let answer = self.call_tool(name, &args).await;
                Ok(match answer {
                    Ok(v) => tool_text(&v, false),
                    Err(why) => tool_text(&Value::String(why), true),
                })
            }
            "resources/list" => Ok(json!({
                "resources": GUIDES.iter().map(|g| json!({
                    "uri": format!("officia://guide/{}", g.0),
                    "name": g.0, "title": g.1, "mimeType": "text/markdown",
                })).collect::<Vec<_>>()
            })),
            "resources/templates/list" => Ok(json!({ "resourceTemplates": [] })),
            "resources/read" => {
                let uri = p.get("uri").and_then(Value::as_str).unwrap_or("");
                let topic = uri.strip_prefix("officia://guide/").unwrap_or("");
                let text = guide(topic).ok_or((-32002, format!("there is no resource {uri}")))?;
                Ok(
                    json!({ "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": text }] }),
                )
            }
            "prompts/list" => Ok(json!({ "prompts": prompts() })),
            "prompts/get" => {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("");
                let args = p.get("arguments").cloned().unwrap_or(json!({}));
                prompt(name, &args).ok_or((-32602, format!("there is no prompt {name}")))
            }
            _ => Err((-32601, format!("{method} is not supported"))),
        }
    }

    fn may_write(&self) -> bool {
        self.agent.access >= Access::Write
    }

    /// Calls the data API as the user, with the agent's name for the log.
    async fn api(&self, method: Method, uri: &str, body: Option<&Value>, who: &As) -> Answer {
        let Some(router) = API.get() else {
            return Answer {
                status: 500,
                body: json!({"error": "the API is not ready"}),
            };
        };
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(u) = &who.user {
            b = b.header("x-officia-user", u);
        }
        if who.god {
            b = b.header("x-officia-god", "1");
        }
        let bytes = body.map(|v| v.to_string()).unwrap_or_default();
        let Ok(mut req) = b.body(Body::from(bytes)) else {
            return Answer {
                status: 400,
                body: json!({"error": format!("{uri} is not a valid path")}),
            };
        };
        req.extensions_mut().insert(self.login.clone());
        req.extensions_mut().insert(self.agent.clone());
        let res = match router.clone().oneshot(req).await {
            Ok(r) => r,
            Err(never) => match never {},
        };
        let status = res.status().as_u16();
        let ctype = res
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap_or_default();
        let body = if bytes.is_empty() {
            Value::Null
        } else if ctype.starts_with("application/json") {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        } else if ctype.starts_with("text/") || std::str::from_utf8(&bytes).is_ok() {
            Value::String(String::from_utf8_lossy(&bytes).into_owned())
        } else {
            json!({ "binary": format!("{} bytes of {ctype}", bytes.len()) })
        };
        Answer { status, body }
    }

    async fn get(&self, uri: &str) -> Answer {
        self.api(Method::GET, uri, None, &As::default()).await
    }

    // ---------- the tools ----------

    async fn tools(&self) -> Vec<Value> {
        let mut out = vec![
            tool(
                "whoami",
                "Who am I",
                "The user this agent acts for: name, whether an administrator, their rights on \
                 the forest, and what this agent may do (read, or read and write). Call it first.",
                json!({}),
                true,
            ),
            tool(
                "guide",
                "Read a guide",
                &format!(
                    "Officia's own documentation, by topic. Read 'overview' first; 'api' lists every \
                     request of the data API; 'making' explains how to make forms, workflows and \
                     scripts. Topics: {}.",
                    GUIDES.iter().map(|g| g.0).collect::<Vec<_>>().join(", ")
                ),
                json!({ "topic": { "type": "string", "enum": GUIDES.iter().map(|g| g.0).collect::<Vec<_>>() } }),
                true,
            )
            .with_required(&["topic"]),
            tool(
                "browse",
                "Look into a folder",
                "Lists a folder: its subfolders and items with their ids, types, owners, policies \
                 and the user's rights. `where` is a path of names from the tree down, such as \
                 \"Company/Sales/Offers\", or a folder id; empty lists the trees.",
                json!({
                    "where": { "type": "string", "description": "A path like \"Company/Finance\", a folder id, or empty for the trees" },
                    "deep": { "type": "boolean", "description": "Also list the items of all subfolders" }
                }),
                true,
            ),
            tool(
                "find",
                "Find by name",
                "Finds folders and items whose name contains the text (case ignored), among those \
                 the user may see, with their paths. Optionally only items of one type, such as \
                 form-definition, form-data, workflow-definition, workflow-instance, \
                 workflow-script, note, file, acl, group, role.",
                json!({
                    "text": { "type": "string" },
                    "type": { "type": "string", "description": "Only items of this object type" }
                }),
                true,
            )
            .with_required(&["text"]),
            tool(
                "read",
                "Read an item",
                "Reads one item fully: what it is, where it is, its owner and policy, the user's \
                 rights on it, and its content (the text, the form data with its form \
                 definition, the JSON Schema of a form definition, a policy's entries, a \
                 workflow's draft and versions). For a workflow run: its state, the actions \
                 offered now and its history. `what` is a path, an item (leaf) id or an \
                 object id.",
                json!({ "what": { "type": "string" } }),
                true,
            )
            .with_required(&["what"]),
            tool(
                "history",
                "What happened",
                "What happened to an item, or what a user did, newest first: who did what and \
                 when, and in whose name. Administrators see the activity log and earlier \
                 versions; for others, the history of workflow runs. Give `what` (path or id), \
                 `user`, or both.",
                json!({
                    "what": { "type": "string" },
                    "user": { "type": "string", "description": "A user name" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500 }
                }),
                true,
            ),
            tool(
                "inbox",
                "My inbox",
                "What waits for the user: hand overs to accept, runs to act on, notices.",
                json!({}),
                true,
            ),
        ];
        let mut read_api = tool(
            "api_read",
            "Read through the API",
            "Any GET request of the data API (see the guide 'api'), and the checks that change \
             nothing: POST /api/scripts/check, POST /api/objects/{id}/workflow/check, \
             POST /api/nodes/{id}/import/preview. `path` starts with /api/ and may have a query.",
            json!({
                "method": { "type": "string", "enum": ["GET", "POST"], "default": "GET" },
                "path": { "type": "string" },
                "body": { "description": "The JSON body of a check" }
            }),
            true,
        )
        .with_required(&["path"]);
        let mut change_api = tool(
            "api_change",
            "Change through the API",
            "A request of the data API that changes something (see the guide 'api'): create, \
             rename, move or delete folders and items, write content, publish a workflow, start \
             a run, do a step, hand over, change a policy. The user's access policies apply, and \
             the activity log notes the change with this agent's name. Tell the user what you \
             are about to change before you change it.",
            json!({
                "method": { "type": "string", "enum": ["POST", "PUT", "PATCH", "DELETE"] },
                "path": { "type": "string" },
                "body": { "description": "The JSON body" }
            }),
            false,
        )
        .with_required(&["method", "path"]);
        // Administrators' agents act as others or in god mode where allowed.
        let admin = crate::access::login_is_admin(&self.s.db, &self.login.name)
            .await
            .unwrap_or(false);
        if admin {
            let flags = settings::system(&self.s.db, &[MCP_ACT_AS, MCP_GOD])
                .await
                .unwrap_or_default();
            let act_as = flags.first().and_then(Value::as_bool).unwrap_or(false)
                && crate::access::act_as_allowed(&self.s.db, self.s.dev)
                    .await
                    .unwrap_or(false);
            let god = flags.get(1).and_then(Value::as_bool).unwrap_or(false);
            for t in [&mut read_api, &mut change_api] {
                if act_as {
                    t["inputSchema"]["properties"]["as_user"] = json!({
                        "type": "string",
                        "description": "Act as this user (administrators): see what they see"
                    });
                }
                if god {
                    t["inputSchema"]["properties"]["god"] = json!({
                        "type": "boolean",
                        "description": "God mode (administrators): past every access policy; logged as such"
                    });
                }
            }
        }
        out.push(read_api);
        if self.may_write() {
            out.push(change_api);
        }
        out
    }

    async fn call_tool(&self, name: &str, a: &Value) -> ToolResult {
        let s = |k: &str| {
            a.get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        match name {
            "whoami" => {
                let me = self.get("/api/me").await.ok()?;
                Ok(json!({
                    "user": me.get("username"),
                    "administrator": me.get("admin"),
                    "forest_rights": me.get("forest_rights"),
                    "agent": self.agent.name,
                    "connection": self.agent.grant,
                    "agent_may": if self.may_write() { "read and change, as the user may" } else { "read only" },
                    "officia": self.base,
                }))
            }
            "guide" => guide(&s("topic"))
                .map(Value::String)
                .ok_or_else(|| format!("there is no topic “{}”", s("topic"))),
            "browse" => {
                self.browse(
                    &s("where"),
                    a.get("deep").and_then(Value::as_bool).unwrap_or(false),
                )
                .await
            }
            "find" => self.find(&s("text"), &s("type")).await,
            "read" => self.read(&s("what")).await,
            "history" => {
                let limit = a
                    .get("limit")
                    .and_then(Value::as_i64)
                    .unwrap_or(50)
                    .clamp(1, 500);
                self.history(&s("what"), &s("user"), limit).await
            }
            "inbox" => self.get("/api/inbox").await.ok(),
            "api_read" | "api_change" => {
                let method = match s("method").to_uppercase().as_str() {
                    "" | "GET" => Method::GET,
                    "POST" => Method::POST,
                    "PUT" => Method::PUT,
                    "PATCH" => Method::PATCH,
                    "DELETE" => Method::DELETE,
                    m => return Err(format!("{m} is not a method here")),
                };
                let path = s("path");
                if name == "api_read" && method != Method::GET && !is_check(&path) {
                    return Err("api_read only reads; use api_change to change something".into());
                }
                if name == "api_change" && (!self.may_write() || method == Method::GET) {
                    return Err(if method == Method::GET {
                        "use api_read to read".into()
                    } else {
                        "this agent may only read".into()
                    });
                }
                if let Some(why) = refused(&method, &path) {
                    return Err(why.into());
                }
                let who = As {
                    user: Some(s("as_user")).filter(|u| !u.is_empty()),
                    god: a.get("god").and_then(Value::as_bool).unwrap_or(false),
                };
                let body = a.get("body").filter(|b| !b.is_null());
                let ans = self.api(method, &path, body, &who).await;
                let status = ans.status;
                ans.ok().map(|v| json!({ "status": status, "body": v }))
            }
            _ => Err(format!("there is no tool {name}")),
        }
    }

    // ---------- finding things ----------

    /// A folder, an item or an object, by path or id.
    async fn place(&self, what: &str) -> Result<Place, String> {
        let what = what.trim();
        if let Ok(id) = what.parse::<Uuid>() {
            if let Ok(n) = self.get(&format!("/api/nodes/{id}")).await.ok() {
                return Ok(Place::Folder(id, n));
            }
            if let Ok(l) = self.get(&format!("/api/leaves/{id}")).await.ok() {
                return Ok(Place::Item(l));
            }
            let p = self
                .get(&format!("/api/objects/{id}/placements"))
                .await
                .ok()?;
            return Ok(Place::Object(id, p));
        }
        let parts: Vec<&str> = what
            .split('/')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect();
        let Some((first, rest)) = parts.split_first() else {
            return Err("give a path such as \"Company/Sales\", or an id".into());
        };
        let trees = self.get("/api/trees").await.ok()?;
        let trees = trees.as_array().cloned().unwrap_or_default();
        let tree = trees.iter().find(|t| name_is(t, first)).ok_or_else(|| {
            format!(
                "there is no tree “{first}”; the trees are: {}",
                names(&trees)
            )
        })?;
        let mut node = id_of(tree, "root_id")?;
        let mut listing = self.get(&format!("/api/nodes/{node}")).await.ok()?;
        for (i, part) in rest.iter().enumerate() {
            let sub = listing["nodes"].as_array().cloned().unwrap_or_default();
            if let Some(n) = sub.iter().find(|n| name_is(n, part)) {
                node = id_of(n, "id")?;
                listing = self.get(&format!("/api/nodes/{node}")).await.ok()?;
                continue;
            }
            let leaves = listing["leaves"].as_array().cloned().unwrap_or_default();
            if i + 1 == rest.len()
                && let Some(l) = leaves.iter().find(|l| name_is(l, part))
            {
                return Ok(Place::Item(l.clone()));
            }
            let here: Vec<Value> = sub.into_iter().chain(leaves).collect();
            return Err(format!(
                "there is no “{part}” in {}; it has: {}",
                parts[..=i].join(" / "),
                names(&here)
            ));
        }
        Ok(Place::Folder(node, listing))
    }

    async fn browse(&self, r#where: &str, deep: bool) -> ToolResult {
        if r#where.is_empty() || r#where == "/" {
            let trees = self.get("/api/trees").await.ok()?;
            let list: Vec<Value> = trees
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| json!({ "tree": t["name"], "folder_id": t["root_id"], "rights": t["rights"] }))
                .collect();
            return Ok(json!({ "trees": list }));
        }
        match self.place(r#where).await? {
            Place::Folder(id, listing) => {
                let listing = if deep {
                    self.get(&format!("/api/nodes/{id}?deep=true")).await.ok()?
                } else {
                    listing
                };
                Ok(compact_listing(&listing))
            }
            Place::Item(l) => Ok(
                json!({ "item": compact_leaf(&l), "hint": "this is an item: read it with the read tool" }),
            ),
            Place::Object(id, p) => Ok(json!({ "object": id, "placed": p })),
        }
    }

    async fn find(&self, text: &str, ty: &str) -> ToolResult {
        if text.is_empty() && ty.is_empty() {
            return Err("give a text to look for".into());
        }
        let needle = text.to_lowercase();
        let mut folders = Vec::new();
        let mut items = Vec::new();
        let trees = self.get("/api/trees").await.ok()?;
        for t in trees.as_array().into_iter().flatten() {
            let tname = t["name"].as_str().unwrap_or("");
            let Ok(root) = id_of(t, "root_id") else {
                continue;
            };
            let Ok(all) = self.get(&format!("/api/nodes/{root}?deep=true")).await.ok() else {
                continue;
            };
            for l in all["leaves"].as_array().into_iter().flatten() {
                let name = l["name"].as_str().unwrap_or("");
                let type_ok = ty.is_empty() || l["object_type"].as_str() == Some(ty);
                if type_ok && name.to_lowercase().contains(&needle) {
                    let mut c = compact_leaf(l);
                    let folder = l["folder"].as_str().filter(|f| !f.is_empty());
                    c["path"] = json!(match folder {
                        Some(f) => format!("{tname}/{f}"),
                        None => tname.to_string(),
                    });
                    items.push(c);
                }
            }
        }
        if ty.is_empty() && !needle.is_empty() {
            // Folders by name; each is checked through the API, so only
            // those the user may see are listed.
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "select id from nodes where parent_id is not null and strpos(lower(name), $1) > 0 \
                 order by name limit 50",
            )
            .bind(&needle)
            .fetch_all(&self.s.db)
            .await
            .map_err(|e| e.to_string())?;
            for id in ids {
                if let Ok(n) = self.get(&format!("/api/nodes/{id}")).await.ok() {
                    folders.push(
                        json!({ "folder_id": id, "name": n["node"]["name"], "path": crumbs(&n) }),
                    );
                }
            }
        }
        items.truncate(200);
        Ok(json!({ "folders": folders, "items": items }))
    }

    async fn read(&self, what: &str) -> ToolResult {
        let (object, mut out) = match self.place(what).await? {
            Place::Folder(_, listing) => {
                return Ok(
                    json!({ "folder": compact_listing(&listing), "hint": "this is a folder" }),
                );
            }
            Place::Item(l) => {
                let id = id_of(&l, "object_id")?;
                let placed = self
                    .get(&format!("/api/objects/{id}/placements"))
                    .await
                    .ok()
                    .unwrap_or(Value::Null);
                (id, json!({ "item": compact_leaf(&l), "placed": placed }))
            }
            Place::Object(id, placed) => (id, json!({ "object_id": id, "placed": placed })),
        };
        let row: Option<(String, String)> =
            sqlx::query_as("select type, kind::text from objects where id = $1")
                .bind(object)
                .fetch_optional(&self.s.db)
                .await
                .map_err(|e| e.to_string())?;
        let (ty, kind) = row.ok_or("there is no such object")?;
        out["type"] = json!(ty);
        out["rights"] = self
            .get(&format!("/api/objects/{object}/rights"))
            .await
            .ok()?;
        let content = self.get(&format!("/api/objects/{object}/content")).await;
        match kind.as_str() {
            "file" | "blob" => {
                let small = content.body.as_str().is_some_and(|t| t.len() < 50_000);
                out["content"] = if small {
                    content.body
                } else {
                    json!("(a file: not shown here)")
                };
            }
            _ => out["content"] = content.ok()?,
        }
        match ty.as_str() {
            "form-data" => {
                let form = self
                    .get(&format!("/api/objects/{object}/form"))
                    .await
                    .ok()
                    .unwrap_or(Value::Null);
                let refs = self.references(&form, &out["content"]).await;
                if !refs.is_empty() {
                    out["references"] = Value::Object(refs);
                }
                out["form_definition"] = form;
            }
            "workflow-definition" => {
                out["workflow"] = self
                    .get(&format!("/api/objects/{object}/workflow"))
                    .await
                    .ok()
                    .unwrap_or(Value::Null);
            }
            "workflow-instance" => {
                out["run"] = self
                    .get(&format!("/api/objects/{object}/run"))
                    .await
                    .ok()
                    .unwrap_or(Value::Null);
            }
            _ => {}
        }
        // Its relations, and what its content refers to, both ways.
        if let Ok(rel) = self
            .get(&format!("/api/objects/{object}/related"))
            .await
            .ok()
        {
            let line = |label: &Value, o: &Value| json!({ "relation": label, "id": o["id"], "name": o["name"], "type": o["type"] });
            let rels: Vec<Value> = rel["relations"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| line(&r["label"], &r["other"]))
                .collect();
            let refs: Vec<Value> = rel["references"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| line(&r["label"], &r["other"]))
                .collect();
            if !rels.is_empty() || !refs.is_empty() {
                out["related"] = json!({ "relations": rels, "by_content": refs });
            }
        }
        out["link"] = json!(format!("/o/{object}"));
        Ok(out)
    }

    /// What the folder and person fields of form data name: paths and user
    /// names instead of ids, by field key.
    async fn references(&self, form: &Value, data: &Value) -> serde_json::Map<String, Value> {
        let mut out = serde_json::Map::new();
        let mut users: Option<Vec<Value>> = None;
        let Some(props) = form["properties"].as_object() else {
            return out;
        };
        for (key, p) in props {
            let ids: Vec<&str> = match &data[key] {
                Value::String(s) => vec![s.as_str()],
                Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
                _ => continue,
            };
            let format = p["format"].as_str().or(p["items"]["format"].as_str());
            let mut named = Vec::new();
            for id in ids {
                match format {
                    Some("x-node-ref") => {
                        let n = self.get(&format!("/api/nodes/{id}")).await;
                        named.push(match n.ok() {
                            Ok(v) => json!(crumbs(&v)),
                            Err(_) => json!("(a folder the user cannot see)"),
                        });
                    }
                    Some("x-user-ref") => {
                        if users.is_none() {
                            users = Some(
                                self.get("/api/principals")
                                    .await
                                    .ok()
                                    .ok()
                                    .and_then(|v| v.as_array().cloned())
                                    .unwrap_or_default(),
                            );
                        }
                        let name = users.as_ref().and_then(|u| {
                            u.iter()
                                .find(|x| x["id"].as_str() == Some(id))
                                .map(|x| x["name"].clone())
                        });
                        named.push(name.unwrap_or(json!("(unknown user)")));
                    }
                    _ => {}
                }
            }
            if !named.is_empty() {
                out.insert(
                    key.clone(),
                    if data[key].is_array() {
                        Value::Array(named)
                    } else {
                        named.remove(0)
                    },
                );
            }
        }
        out
    }

    async fn history(&self, what: &str, user: &str, limit: i64) -> ToolResult {
        let me = self.get("/api/me").await.ok()?;
        let admin = me["admin"].as_bool().unwrap_or(false);
        let object = if what.is_empty() {
            None
        } else {
            Some(match self.place(what).await? {
                Place::Item(l) => id_of(&l, "object_id")?,
                Place::Object(id, _) => id,
                Place::Folder(id, _) => id,
            })
        };
        let mut out = json!({});
        if admin {
            let mut q = format!("/api/log?limit={limit}");
            if let Some(o) = object {
                q.push_str(&format!("&object={o}"));
            }
            if !user.is_empty() {
                q.push_str(&format!("&user={}", enc(user)));
            }
            out["activity_log"] = self.get(&q).await.ok()?;
            if let Some(o) = object
                && let Ok(v) = self.get(&format!("/api/objects/{o}/versions")).await.ok()
            {
                out["versions"] = v;
            }
        } else {
            out["note"] = json!(
                "The activity log and earlier versions are for administrators; this is the \
                 history the user may see."
            );
        }
        if let Some(o) = object {
            let run = self.get(&format!("/api/objects/{o}/run")).await;
            if run.status == 200 {
                out["run"] = run.body;
            }
        }
        if out.as_object().is_some_and(|m| m.len() <= 1) && !admin {
            return Err(
                "there is no history this user may see here: the activity log is for \
                 administrators; workflow runs keep their own history"
                    .into(),
            );
        }
        Ok(out)
    }
}

enum Place {
    Folder(Uuid, Value),
    Item(Value),
    Object(Uuid, Value),
}

fn name_is(v: &Value, name: &str) -> bool {
    v["name"]
        .as_str()
        .is_some_and(|n| n.eq_ignore_ascii_case(name))
}

fn names(list: &[Value]) -> String {
    let n: Vec<&str> = list
        .iter()
        .filter_map(|v| v["name"].as_str())
        .take(40)
        .collect();
    if n.is_empty() {
        "nothing you may see".into()
    } else {
        n.join(", ")
    }
}

fn id_of(v: &Value, key: &str) -> Result<Uuid, String> {
    v[key]
        .as_str()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("no {key}"))
}

fn crumbs(listing: &Value) -> String {
    listing["path"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["name"].as_str())
        .collect::<Vec<_>>()
        .join("/")
}

fn compact_leaf(l: &Value) -> Value {
    let mut c = json!({
        "name": l["name"], "item_id": l["id"], "object_id": l["object_id"],
        "type": l["object_type"], "owner": l["owner_name"], "updated": l["updated_at"],
        "policy": l["object_acl_name"], "rights": l["object_rights"],
    });
    if !l["object_readable"].as_bool().unwrap_or(true) {
        c["note"] = json!("the user sees this item but may not read what it is");
    }
    if let Some(p) = l["proposed_owner_name"].as_str() {
        c["being_handed_over_to"] = json!(p);
    }
    if let Some(g) = l["proposed_group_name"].as_str() {
        c["offered_to_group"] = json!(g);
    }
    if let Some(f) = l["folder"].as_str().filter(|f| !f.is_empty()) {
        c["folder"] = json!(f);
    }
    if l["link_count"].as_i64().unwrap_or(1) > 1 {
        c["also_elsewhere"] = json!(true);
    }
    c
}

fn compact_listing(v: &Value) -> Value {
    json!({
        "folder": {
            "id": v["node"]["id"], "path": crumbs(v), "policy": v["node"]["acl_name"],
            "rights": v["node"]["rights"], "offers_types": v["node"]["types"],
        },
        "folders": v["nodes"].as_array().into_iter().flatten().map(|n| json!({
            "name": n["name"], "folder_id": n["id"],
            "inside": n["child_count"].as_i64().unwrap_or(0) + n["leaf_count"].as_i64().unwrap_or(0),
        })).collect::<Vec<_>>(),
        "items": v["leaves"].as_array().into_iter().flatten().map(compact_leaf).collect::<Vec<_>>(),
    })
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The checks that change nothing, which a read-only agent may run.
fn is_check(path: &str) -> bool {
    let p: Vec<&str> = path.split('?').next().unwrap_or("").split('/').collect();
    matches!(
        p.as_slice(),
        ["", "api", "scripts", "check"]
            | ["", "api", "tests", "check" | "run" | "run-source"]
            | ["", "api", "objects", _, "workflow", "check"]
            | ["", "api", "nodes", _, "import", "preview"]
            | ["", "api", "link", "import", "preview"]
    )
}

/// What no agent may do, whatever its user may: logins, passwords, 2FA,
/// users, agents, and the settings of logging in and of agents.
fn refused(method: &Method, path: &str) -> Option<&'static str> {
    let clean = path.split('?').next().unwrap_or("");
    if !clean.starts_with("/api/") || clean.contains("..") {
        return Some("the path must start with /api/");
    }
    let p: Vec<&str> = clean.split('/').collect();
    match p.as_slice() {
        ["", "api", "login" | "logout" | "session" | "oauth", ..] => {
            Some("agents do not log in or out: their user does")
        }
        ["", "api", "me", "password" | "totp" | "agents", ..] => Some(
            "agents do not touch passwords, 2FA or agents: the user does that on the account page",
        ),
        ["", "api", "users", ..] if *method != Method::GET => {
            Some("agents do not manage users: an administrator does that in Officia")
        }
        ["", "api", "settings", "system" | "mine", key]
            if *method != Method::GET && (key.starts_with("login.") || key.starts_with("mcp.")) =>
        {
            Some("agents do not change the settings of logging in or of agents")
        }
        _ => None,
    }
}

/// A tool's description, as `tools/list` gives it.
fn tool(name: &str, title: &str, description: &str, props: Value, read_only: bool) -> Value {
    json!({
        "name": name,
        "title": title,
        "description": description,
        "inputSchema": { "type": "object", "properties": props },
        "annotations": {
            "title": title,
            "readOnlyHint": read_only,
            "destructiveHint": !read_only,
            "openWorldHint": false,
        },
    })
}

trait Required {
    fn with_required(self, keys: &[&str]) -> Value;
}

impl Required for Value {
    fn with_required(mut self, keys: &[&str]) -> Value {
        self["inputSchema"]["required"] = json!(keys);
        self
    }
}

fn tool_text(v: &Value, error: bool) -> Value {
    let mut text = match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    if text.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str("\n… (cut: ask for less, such as one folder without deep)");
    }
    json!({ "content": [{ "type": "text", "text": text }], "isError": error })
}

// ---------- guides ----------

const README: &str = include_str!("../README.md");

/// Topic, title, and where the text comes from.
const GUIDES: &[(&str, &str)] = &[
    ("overview", "What Officia is: trees, objects, policies"),
    ("api", "Every request of the data API"),
    ("making", "How to make forms, workflows and scripts"),
    ("forms", "Form definitions: JSON Schema and its conventions"),
    ("workflows", "Workflows: states, actions, runs, versions"),
    ("scripts", "Workflow scripts in Starlark"),
    ("tests", "Workflow tests: testing scripts with made-up runs"),
    ("briefs", "AI briefs: descriptions of what to make"),
    ("forest", "How trees, policies, owners and the Trash work"),
    ("settings", "The settings"),
    ("login", "Logging in"),
    ("import-export", "Definitions as files"),
    ("agents", "How AI agents connect, and what they may do"),
];

/// The text from the heading `start` up to the next heading of the same
/// level or higher.
fn section<'a>(md: &'a str, start: &str) -> &'a str {
    let Some(i) = md.find(&format!("\n{start}\n")) else {
        return "";
    };
    let level = start.chars().take_while(|c| *c == '#').count();
    let body = &md[i + 1..];
    let mut end = body.len();
    let mut pos = 0;
    for (n, line) in body.split_inclusive('\n').enumerate() {
        if n > 0 {
            let l = line.chars().take_while(|c| *c == '#').count();
            if l > 0 && l <= level && line[l..].starts_with(' ') {
                end = pos;
                break;
            }
        }
        pos += line.len();
    }
    &body[..end]
}

fn guide(topic: &str) -> Option<String> {
    Some(match topic {
        "overview" => [
            section(README, "## Idea"),
            section(README, "## Core features"),
            section(README, "## Trees"),
            section(README, "## Access control")
                .split("\n### Tree browser")
                .next()
                .unwrap_or(""),
        ]
        .join("\n"),
        "api" => section(README, "### API").to_string(),
        "making" => MAKING.to_string(),
        "forms" => section(README, "## Form designer").to_string(),
        "workflows" => include_str!("../docs/workflow.md").to_string(),
        "scripts" => include_str!("../docs/scripts.md").to_string(),
        "tests" => include_str!("../docs/script-tests.md").to_string(),
        "briefs" => format!(
            "{BRIEFS}\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&brief_form()).unwrap_or_default()
        ),
        "forest" => include_str!("../docs/forest.md").to_string(),
        "settings" => include_str!("../docs/settings.md").to_string(),
        "login" => include_str!("../docs/login.md").to_string(),
        "import-export" => include_str!("../docs/import-export.md").to_string(),
        "agents" => include_str!("../docs/mcp.md").to_string(),
        _ => return None,
    })
}

const INSTRUCTIONS: &str = "\
Officia is an ERP for small and medium businesses. Everything is an object \
placed in folders of trees: notes, files, form definitions (JSON Schema) and \
filled forms, workflows with their scripts and runs, access policies, groups \
and roles. Access policies decide who may do what; you act as your user, \
with exactly their rights, and the activity log records what you change \
with your name as the agent.

Start with whoami. Find things with browse (paths such as \"Company/Sales\") \
and find, read them with read, and ask history what happened. The guide tool \
holds Officia's documentation: 'overview', 'api' for every request, \
'making' before you make forms, workflows or scripts, 'briefs' for the AI \
briefs users write to describe what they want.

api_read and api_change reach the whole data API. Before changing anything, \
say what you will change and where. When something is refused, the answer \
says why: explain it to the user rather than trying another way around it.";

const MAKING: &str = r#"# Making forms, workflows and scripts

Everything is made through `api_change` and checked through `api_read`. The
user's policies apply: they need write on the folder to add items, and the
right *publish* on a workflow to publish it.

## A form definition

1. Read the guide `forms`: field types, `x-order`, `x-ui`, choices stored as
   values.
2. `POST /api/nodes/{folder}/objects` with
   `{"type": "form-definition", "kind": "form", "name": "Travel request", "content": <JSON Schema>}`.
   The schema is draft 2020-12, `"type": "object"`, every object with
   `additionalProperties: false` and an `x-order` listing its keys. No field may
   be keyed `owner`.
3. A form people fill in as a step of a workflow is of type
   `workflow-action-form` instead.

## A filled form

`POST /api/nodes/{folder}/objects` with
`{"type": "form-data", "kind": "form", "name": "...", "content": {...}, "form_schema": "<form definition id>"}`.

## A workflow script

`POST /api/nodes/{folder}/objects` with
`{"type": "workflow-script", "kind": "text", "name": "travel-approve", "content": "<Starlark>"}`.
Check it first: `POST /api/scripts/check` with `{"source": "..."}` (api_read).
Read the guide `scripts`: `offered(run)`, `result(run, input)`, `fail(...)`,
`explain(...)`, the four-eyes pattern, `run.config`.

## A workflow test

Test every script you write: `POST /api/nodes/{folder}/objects` with
`{"type": "workflow-test", "kind": "text", "name": "travel-approve, tests", "content": "<Starlark>"}`,
next to the script. Read the guide `tests`. Each rule of the description is
one `def test_…():` whose docstring says the rule in a sentence. Run it with
`POST /api/tests/run` and `{"target": "<test, script, workflow or folder id>"}`
(api_read); before saving, `POST /api/tests/run-source` with
`{"source": "..."}` runs the text. Fix the script, or the test, until it is
green, and tell the user which tests are yellow and why.

## A workflow

1. Make the main form, the action forms and the scripts first; the workflow
   refers to them by id. Find the groups to hand over to and the policies of the
   states with `api_read` `GET /api/principals` and `GET /api/acls`, or make
   new policies (`kind: "acl"`, see the guide `api`).
2. `POST /api/nodes/{folder}/objects` with
   `{"type": "workflow-definition", "kind": "form", "name": "Travel approval", "content": <definition>}`;
   the definition's shape is in the guide `workflows` (The stored definition).
   Give each state `x` and `y` so the diagram is readable, about 250 apart.
3. Check it: `POST /api/objects/{id}/workflow/check` with the definition as the
   body (api_read). Fix every problem it lists.
4. Publish: `POST /api/objects/{id}/workflow/publish` with `{"version": "1.0.0"}`.
   Ask the user before publishing: a published version is what runs.
5. To change it later, `PUT /api/objects/{id}/content` with the new draft, check,
   and publish the next version (`GET /api/objects/{id}/workflow` suggests it).

## A whole workflow from a description

A user describes a workflow as people live it; the parts are yours to
design:

1. **The people.** Who starts it, who decides at each step. Find the groups
   and roles (`GET /api/principals`); use existing ones, and ask before making
   new ones.
2. **The states and actions.** Each step someone takes is an action; each
   point where the run waits for someone is a state; the end states are where
   it is finished. Use the custom actions that exist (`GET /api/actions`, such
   as `approve`) as the rights actions need.
3. **The main form.** Everything the run is about: the fields the starter fills
   in, and fields later steps or scripts write.
4. **The action forms.** What a step asks for only then, such as a reason for
   sending something back.
5. **The scripts.** Every rule the description states — amounts, four eyes,
   counting days, who may not decide on their own request — is a script:
   `offered(run)` for whether an action is offered, `result(run, input)` for
   where it leads. Rules no script enforces are only hopes. Where a rule
   hides an action or picks a result, `explain("…")` says why to the people
   using it.
6. **The tests.** A workflow test for each script, with one test for each rule
   it enforces: the tests are how the user sees that the rules are there.
7. **The policies of the states.** Who may read, write and act on the run in
   each state, so that only the right people can take each step.
8. **One folder.** Make a folder named after the workflow, inside the
   brief's folder, and put the workflow and everything made for it there: the
   forms, the action forms, the scripts, their tests, the policies. It is then one unit to
   find, export and change.

Then make the parts in this order: policies, forms, action forms, scripts
(checked), their tests (green), the workflow (checked), and publish after the
user agrees.

## Look at an example first

Existing workflows show the shape best: `find` with type `workflow-definition`,
then `read` one, and `read` its scripts and forms.

## Tell the user

Say what you made, where, and what is still to do: who may start the
workflow (the folder it runs in, its policy), and what you could not do
because a policy did not let you.
"#;

const BRIEFS: &str = r#"# AI briefs

An **AI brief** is a filled form in which a user describes, in their own
words, what they want: usually a workflow, described as people experience
it — who starts it, what they fill in, who decides, what happens then. The
user does not say which forms, scripts or policies it needs: **the agent
designs those**. A brief is one whole: the workflow with its main form, its
action forms, its scripts and the policies of its states. A brief may also ask
for a single form or script; the description says so. The form definition is
called "AI brief". The agent reads the brief, makes what it asks for, and
writes back into it.

The fields:

- `title`: the name of what is to be made, such as "Business travel".
- `description`: what it is for, who takes part, what happens in which order,
  which rules apply. Plain language.
- `folder`: where to put it: a folder field, which holds the folder's id
  (`read` shows its path under `references`); empty: next to the brief. A workflow gets a folder of its own there, named after it,
  holding the workflow and everything made for it.
- `status`: `new`, `in-progress`, `questions`, `done`.
- `questions`: what the agent needs to know before it can go on.
- `answers`: the user's answers to them.
- `result`: what the agent made: names, paths and ids, and what is left to do.

Working on a brief:

1. `read` it. If the status is `done`, ask the user before doing it again.
2. Set `status` to `in-progress` (`PUT /api/objects/{id}/content` with the whole
   form data).
3. If something essential is unclear (who approves, which amounts), write the
   questions into `questions`, set `status` to `questions`, tell the user, and
   stop. When `answers` is filled, go on.
4. Design it, as the guide `making` says under *A whole workflow from a
   description*, and write the design into `result` first: the states, the
   actions and who may do them, the fields of each form, what each script
   decides. If the design rests on a guess, say so in `questions`.
5. Make it, check it, and publish only after the user agrees.
6. Write into `result` what was made, with paths and ids, and what is left
   for people to do; set `status` to `done`.

If there is no "AI brief" form yet (`find` with type `form-definition`), an
administrator can have one made: create a form definition named "AI brief"
with this schema:"#;

/// The form definition of an AI brief.
pub fn brief_form() -> Value {
    let area =
        |title: &str| json!({ "title": title, "type": "string", "x-ui": { "widget": "textarea" } });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "AI brief",
        "description": "Describe in your own words what an AI agent should make for you, usually a workflow: who starts it, what they fill in, who decides, what happens then. The agent decides which forms, scripts and policies it needs, asks here if something is unclear, and writes here what it made.",
        "type": "object",
        "properties": {
            "title": { "title": "Name", "type": "string", "maxLength": 200 },
            "description": { "title": "Description", "type": "string", "x-ui": { "widget": "textarea",
                "placeholder": "Who starts it, what they fill in, who decides, what happens then, which rules apply." } },
            "folder": { "title": "Where to put it", "type": "string", "format": "x-node-ref", "x-need-write": true, "x-ui": { "widget": "folder" } },
            "status": { "title": "Status", "type": "string", "default": "new", "oneOf": [
                { "const": "new", "title": "New" },
                { "const": "in-progress", "title": "In progress" },
                { "const": "questions", "title": "Questions for you" },
                { "const": "done", "title": "Done" }
            ] },
            "questions": area("Questions from the agent"),
            "answers": area("Your answers"),
            "result": area("What was made")
        },
        "required": ["title", "description"],
        "x-order": ["title", "description", "folder", "status", "questions", "answers", "result"],
        "additionalProperties": false
    })
}

// ---------- prompts ----------

fn prompts() -> Value {
    json!([
        {
            "name": "build_from_brief",
            "title": "Make what an AI brief asks",
            "description": "Reads an AI brief and makes the workflow, form or script it describes.",
            "arguments": [{ "name": "brief", "description": "The brief: a path or an id", "required": true }]
        },
        {
            "name": "what_happened",
            "title": "What happened, and why",
            "description": "Explains what happened to an item or a workflow run: who did what, when, and why it is where it is now.",
            "arguments": [
                { "name": "what", "description": "The item or run: a path or an id", "required": true },
                { "name": "question", "description": "What you want to know", "required": false }
            ]
        },
        {
            "name": "debug_workflow",
            "title": "Why does a workflow not do what I expect",
            "description": "Looks at a workflow, its scripts, policies and runs, and explains a problem.",
            "arguments": [
                { "name": "workflow", "description": "The workflow or one of its runs: a path or an id", "required": true },
                { "name": "problem", "description": "What goes wrong", "required": false }
            ]
        }
    ])
}

fn prompt(name: &str, a: &Value) -> Option<Value> {
    let arg = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let (description, text) = match name {
        "build_from_brief" => (
            "Make what an AI brief asks",
            format!(
                "Work on the AI brief {}. Read the guides 'briefs' and 'making' first, then the brief \
                 with the read tool, and existing examples of what it asks for. Follow the steps of \
                 the 'briefs' guide: mark it in progress, ask in the brief when something essential \
                 is unclear, make it, check every script and the workflow before saving and \
                 publishing, and write what you made into the brief. Tell me before you publish.",
                arg("brief")
            ),
        ),
        "what_happened" => (
            "What happened, and why",
            format!(
                "Find out what happened to {}. Use read and history; for a workflow run read its \
                 history, its state, its policy and the actions offered now. Tell me who did what \
                 and when, in plain words, why it is where it is now, and what can happen next and \
                 who can do it. {}",
                arg("what"),
                arg("question")
            ),
        ),
        "debug_workflow" => (
            "Why does a workflow not do what I expect",
            format!(
                "Look at the workflow {}: read its definition and versions, its scripts, the policies \
                 of its states and recent runs. Check the scripts with /api/scripts/check. Explain \
                 what goes wrong and why, and propose a fix; change nothing before I agree. {}",
                arg("workflow"),
                arg("problem")
            ),
        ),
        _ => return None,
    };
    Some(json!({
        "description": description,
        "messages": [{ "role": "user", "content": { "type": "text", "text": text } }]
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_are_kept_from_logins_and_their_own_limits() {
        let put = Method::PUT;
        assert!(refused(&Method::POST, "/api/login").is_some());
        assert!(refused(&put, "/api/me/password").is_some());
        assert!(refused(&Method::DELETE, "/api/me/agents/x").is_some());
        assert!(refused(&Method::POST, "/api/users").is_some());
        assert!(refused(&Method::GET, "/api/users").is_none());
        assert!(refused(&put, "/api/settings/system/mcp.access").is_some());
        assert!(refused(&put, "/api/settings/mine/login.x").is_some());
        assert!(refused(&put, "/api/settings/system/company.name").is_none());
        assert!(refused(&Method::GET, "/etc/passwd").is_some());
        assert!(is_check("/api/scripts/check"));
        assert!(is_check("/api/objects/abc/workflow/check"));
        assert!(!is_check("/api/objects/abc/workflow/publish"));
    }

    #[test]
    fn every_guide_has_text() {
        for (topic, _) in GUIDES {
            let t = guide(topic).unwrap();
            assert!(t.len() > 200, "{topic} is short");
        }
        assert!(guide("api").unwrap().contains("/api/nodes/{id}/objects"));
        assert!(!guide("overview").unwrap().contains("### API"));
    }
}
