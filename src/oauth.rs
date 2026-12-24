//! OAuth 2.1 for AI agents that connect over MCP (docs/mcp.md).
//!
//! Officia is both the authorization server and the resource server. An agent
//! program finds the endpoints from `/.well-known/…`, registers itself
//! (dynamic client registration, RFC 7591: no secret, it is a public client),
//! and sends the user's browser to `/oauth/authorize`. That page goes to the
//! consent page `/connect/`, which works with the ordinary login session: the
//! user logs in as always, with 2FA where they have it, and approves the
//! agent with read or read-and-write access. The agent then trades the code
//! for tokens with PKCE (S256, required). Access tokens last an hour; the
//! refresh token renews them until the grant ends: unused for
//! `mcp.token_idle_days`, or `mcp.token_longest_days` after the approval,
//! or when the user disconnects the agent on the account page.

use std::collections::HashMap;

use axum::{
    Form, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    auth::{self, Login},
    error::{AppError, AppResult},
    settings::{self, MCP_ACCESS, MCP_IDLE_DAYS, MCP_LONGEST_DAYS, MCP_MINE},
};

/// How long an access token works.
pub const ACCESS_SECONDS: i64 = 3600;
pub const READ: &str = "officia:read";
pub const WRITE: &str = "officia:write";

/// What an agent may do. Ordered: each includes the ones before.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Off,
    Read,
    Write,
}

impl Access {
    pub fn parse(s: &str) -> Access {
        match s {
            "write" => Access::Write,
            "read" => Access::Read,
            _ => Access::Off,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Off => "off",
            Access::Read => "read",
            Access::Write => "write",
        }
    }
    fn scope(self) -> &'static str {
        match self {
            Access::Write => "officia:read officia:write",
            _ => READ,
        }
    }
}

/// The agent a request of the MCP server comes from. In the request's
/// extensions next to the [`Login`], so the activity log names it.
#[derive(Clone, Debug)]
pub struct Agent {
    pub grant: Uuid,
    pub name: String,
    /// What it may do now: the least of its grant and the settings.
    pub access: Access,
}

/// Where the server is reached, as agents and browsers see it: the
/// `OFFICIA_PUBLIC_URL`, or what the request says.
pub fn base(s: &AppState, h: &HeaderMap) -> String {
    if let Some(u) = &s.public_url {
        return u.trim_end_matches('/').to_string();
    }
    let host = h
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost");
    let proto = h
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(if s.dev { "http" } else { "https" });
    format!("{proto}://{host}")
}

/// What agents may do for this user at most: the system-wide `mcp.access`
/// narrowed by the user's own `mcp.agent_access`.
pub async fn most_for(db: &PgPool, user: Uuid) -> AppResult<Access> {
    let system = settings::system(db, &[MCP_ACCESS]).await?;
    let mine = settings::for_user(db, Some(user), MCP_MINE).await?;
    Ok(Access::parse(system[0].as_str().unwrap_or("off"))
        .min(Access::parse(mine.as_str().unwrap_or("off"))))
}

// ---------- routes ----------

/// What agents reach without a session.
pub fn public() -> Router<AppState> {
    Router::new()
        .route("/.well-known/oauth-protected-resource", get(resource_meta))
        .route(
            "/.well-known/oauth-protected-resource/mcp",
            get(resource_meta),
        )
        .route("/.well-known/oauth-authorization-server", get(server_meta))
        .route("/oauth/register", post(register))
        .route("/oauth/authorize", get(authorize))
        .route("/oauth/token", post(token))
        .route("/oauth/revoke", post(revoke))
}

/// What the consent page and the account page use, with the login session.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/oauth/request", get(request_info))
        .route("/api/oauth/approve", post(approve))
        .route("/api/me/agents", get(my_agents))
        .route("/api/me/agents/{id}", axum::routing::delete(disconnect))
}

/// RFC 9728: where the MCP server's tokens come from.
async fn resource_meta(State(s): State<AppState>, h: HeaderMap) -> Json<Value> {
    let b = base(&s, &h);
    Json(json!({
        "resource": format!("{b}/mcp"),
        "resource_name": "Officia",
        "authorization_servers": [b],
        "scopes_supported": [READ, WRITE],
        "bearer_methods_supported": ["header"],
    }))
}

/// RFC 8414: the authorization server's endpoints.
async fn server_meta(State(s): State<AppState>, h: HeaderMap) -> Json<Value> {
    let b = base(&s, &h);
    Json(json!({
        "issuer": b,
        "authorization_endpoint": format!("{b}/oauth/authorize"),
        "token_endpoint": format!("{b}/oauth/token"),
        "registration_endpoint": format!("{b}/oauth/register"),
        "revocation_endpoint": format!("{b}/oauth/revoke"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": [READ, WRITE],
        "authorization_response_iss_parameter_supported": true,
    }))
}

/// An OAuth error answer: `{error, error_description}`.
fn oauth_error(status: StatusCode, error: &str, description: &str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "error": error, "error_description": description })),
    )
        .into_response()
}

// ---------- registering a client ----------

#[derive(Deserialize)]
struct Registration {
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
}

/// Whether a redirect address may be registered: https anywhere, plain http
/// only to this computer (RFC 8252), or an app's own scheme.
pub fn redirect_ok(u: &str) -> bool {
    if u.len() > 2000 || u.contains('#') || u.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((scheme, rest)) = u.split_once(':') else {
        return false;
    };
    match scheme.to_ascii_lowercase().as_str() {
        "https" => rest.len() > 2 && rest.starts_with("//"),
        "http" => loopback(rest).is_some(),
        "javascript" | "data" | "file" | "vbscript" | "blob" | "about" | "ftp" | "ws" | "wss" => {
            false
        }
        s => {
            !s.is_empty()
                && s.starts_with(|c: char| c.is_ascii_alphabetic())
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
                && !rest.is_empty()
        }
    }
}

/// For `//localhost:1234/cb` and the like: the host and the path, without the
/// port, which a loopback redirect may change (RFC 8252, 7.3).
fn loopback(rest: &str) -> Option<(String, String)> {
    let rest = rest.strip_prefix("//")?;
    let (auth, path) = match rest.find(['/', '?']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = if let Some(h) = auth.strip_prefix('[') {
        format!("[{}]", h.split_once(']')?.0)
    } else {
        auth.split(':').next()?.to_string()
    };
    matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]").then(|| (host, path.into()))
}

/// Whether the redirect in a request is one the client registered.
pub fn redirect_matches(registered: &[String], given: &str) -> bool {
    registered.iter().any(|r| {
        if r == given {
            return true;
        }
        let lb = |u: &str| {
            u.strip_prefix("http:")
                .and_then(loopback)
                .map(|(h, p)| (h.replace("127.0.0.1", "localhost"), p))
        };
        matches!((lb(r), lb(given)), (Some(a), Some(b)) if a == b)
    })
}

async fn register(State(s): State<AppState>, body: axum::body::Bytes) -> Response {
    let Ok(r) = serde_json::from_slice::<Registration>(&body) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "the registration is not JSON with redirect_uris",
        );
    };
    if r.redirect_uris.is_empty() || r.redirect_uris.len() > 10 {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "give one to ten redirect_uris",
        );
    }
    if let Some(bad) = r.redirect_uris.iter().find(|u| !redirect_ok(u)) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            &format!("{bad} cannot be a redirect: use https, or http to localhost"),
        );
    }
    let name: String = r
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or("AI agent")
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    let id = match auth::random(18) {
        Ok(b) => format!("oc_{}", data_encoding::BASE64URL_NOPAD.encode(&b)),
        Err(e) => return e.into_response(),
    };
    let saved =
        sqlx::query("insert into oauth_clients (id, name, redirect_uris) values ($1, $2, $3)")
            .bind(&id)
            .bind(&name)
            .bind(&r.redirect_uris)
            .execute(&s.db)
            .await;
    if let Err(e) = saved {
        return AppError::from(e).into_response();
    }
    (
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "client_id": id,
            "client_id_issued_at": OffsetDateTime::now_utc().unix_timestamp(),
            "client_name": name,
            "redirect_uris": r.redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": "none",
        })),
    )
        .into_response()
}

// ---------- asking the user ----------

/// The parameters of an authorization request, as the agent sent them.
#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct AuthRequest {
    #[serde(default)]
    pub response_type: String,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub redirect_uri: String,
    #[serde(default)]
    pub code_challenge: String,
    #[serde(default)]
    pub code_challenge_method: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub resource: Option<String>,
}

/// Percent-encoding for a query value.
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

/// The redirect address with these parameters added.
fn with_params(uri: &str, params: &[(&str, &str)]) -> String {
    let mut out = uri.to_string();
    for (i, (k, v)) in params.iter().enumerate() {
        let sep = if i == 0 && !uri.contains('?') {
            '?'
        } else {
            '&'
        };
        out.push(sep);
        out.push_str(k);
        out.push('=');
        out.push_str(&enc(v));
    }
    out
}

/// The client of a request whose client and redirect are right; otherwise
/// an error that must not be sent back to the redirect.
async fn client_of(db: &PgPool, r: &AuthRequest) -> AppResult<(String, Vec<String>)> {
    let row: Option<(String, Vec<String>)> =
        sqlx::query_as("select name, redirect_uris from oauth_clients where id = $1")
            .bind(&r.client_id)
            .fetch_optional(db)
            .await?;
    let Some((name, uris)) = row else {
        return Err(AppError::BadRequest(
            "this agent is not registered here, or its registration ran out: let it connect again"
                .into(),
        ));
    };
    if !redirect_matches(&uris, &r.redirect_uri) {
        return Err(AppError::BadRequest(
            "the agent asks to return to an address it did not register".into(),
        ));
    }
    Ok((name, uris))
}

/// What is wrong with a request whose client and redirect are right, as an
/// OAuth error code and a sentence.
fn request_problem(s: &AppState, h: &HeaderMap, r: &AuthRequest) -> Option<(&'static str, String)> {
    if r.response_type != "code" {
        return Some((
            "unsupported_response_type",
            "only response_type=code works".into(),
        ));
    }
    if r.code_challenge_method != "S256"
        || r.code_challenge.len() < 43
        || r.code_challenge.len() > 128
    {
        return Some((
            "invalid_request",
            "PKCE is required: code_challenge with code_challenge_method=S256".into(),
        ));
    }
    if let Some(res) = &r.resource {
        let b = base(s, h);
        if res.trim_end_matches('/') != format!("{b}/mcp") && res.trim_end_matches('/') != b {
            return Some(("invalid_target", format!("the resource here is {b}/mcp")));
        }
    }
    None
}

/// A page that says what is wrong, for a request that cannot be sent back.
fn error_page(message: &str) -> Response {
    let m = message
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    (
        StatusCode::BAD_REQUEST,
        Html(format!(
            "<!DOCTYPE html><html lang=\"en\"><meta charset=\"utf-8\"><title>Cannot connect · Officia</title>\
             <body style=\"font:16px system-ui;max-width:40em;margin:4em auto;padding:0 1em\">\
             <h1>The agent cannot connect</h1><p>{m}</p><p><a href=\"/\">Officia</a></p></body></html>"
        )),
    )
        .into_response()
}

/// The start of an approval: checked, then the consent page, which logs the
/// user in first if needed.
async fn authorize(
    State(s): State<AppState>,
    h: HeaderMap,
    Query(r): Query<AuthRequest>,
) -> Response {
    if let Err(e) = client_of(&s.db, &r).await {
        return error_page(&e.to_string());
    }
    if let Some((code, why)) = request_problem(&s, &h, &r) {
        let mut p = vec![("error", code), ("error_description", why.as_str())];
        if let Some(st) = &r.state {
            p.push(("state", st));
        }
        return Redirect::to(&with_params(&r.redirect_uri, &p)).into_response();
    }
    let q = serde_urlencoded(&r);
    Redirect::to(&format!("/connect/?{q}")).into_response()
}

fn serde_urlencoded(r: &AuthRequest) -> String {
    let mut p: Vec<(&str, &str)> = vec![
        ("response_type", &r.response_type),
        ("client_id", &r.client_id),
        ("redirect_uri", &r.redirect_uri),
        ("code_challenge", &r.code_challenge),
        ("code_challenge_method", &r.code_challenge_method),
    ];
    for (k, v) in [
        ("state", &r.state),
        ("scope", &r.scope),
        ("resource", &r.resource),
    ] {
        if let Some(v) = v {
            p.push((k, v));
        }
    }
    with_params("", &p).trim_start_matches('?').to_string()
}

/// For the consent page: who asks, and what the user may give it.
async fn request_info(
    State(s): State<AppState>,
    h: HeaderMap,
    login: Login,
    Query(r): Query<AuthRequest>,
) -> AppResult<Json<Value>> {
    let (name, _) = client_of(&s.db, &r).await?;
    if let Some((_, why)) = request_problem(&s, &h, &r) {
        return Err(AppError::BadRequest(why));
    }
    let most = most_for(&s.db, login.id).await?;
    let wants_write = r
        .scope
        .as_deref()
        .is_none_or(|sc| sc.split(' ').any(|x| x == WRITE));
    Ok(Json(json!({
        "client_name": name,
        "returns_to": return_host(&r.redirect_uri),
        "user": login.name,
        "most": most,
        "suggested": if wants_write { most } else { most.min(Access::Read) },
        "system": settings::system(&s.db, &[MCP_ACCESS]).await?[0],
    })))
}

/// Where the browser goes back to, for the user to see.
fn return_host(uri: &str) -> String {
    let rest = uri.split_once("://").map_or(uri, |(_, r)| r);
    rest.split(['/', '?']).next().unwrap_or(rest).to_string()
}

#[derive(Deserialize)]
struct Approval {
    #[serde(flatten)]
    request: AuthRequest,
    /// `read`, `write`, or null to refuse.
    access: Option<String>,
}

/// The user's answer: where the browser goes back to the agent with a code,
/// or with `access_denied`.
async fn approve(
    State(s): State<AppState>,
    h: HeaderMap,
    login: Login,
    Json(a): Json<Approval>,
) -> AppResult<Json<Value>> {
    let r = &a.request;
    client_of(&s.db, r).await?;
    if let Some((_, why)) = request_problem(&s, &h, r) {
        return Err(AppError::BadRequest(why));
    }
    let iss = base(&s, &h);
    let mut p: Vec<(&str, String)> = Vec::new();
    match a.access.as_deref().map(Access::parse) {
        None => {
            p.push(("error", "access_denied".into()));
            p.push((
                "error_description",
                "the user did not connect the agent".into(),
            ));
        }
        Some(want) => {
            let most = most_for(&s.db, login.id).await?;
            if want == Access::Off || want > most {
                return Err(AppError::Forbidden(format!(
                    "agents may do at most “{}” for you here",
                    most.as_str()
                )));
            }
            let code = data_encoding::BASE64URL_NOPAD.encode(&auth::random(32)?);
            sqlx::query(
                "insert into oauth_codes (code_hash, client_id, user_id, redirect_uri, challenge, access, expires_at) \
                 values ($1, $2, $3, $4, $5, $6, now() + interval '5 minutes')",
            )
            .bind(auth::hash_token(&code))
            .bind(&r.client_id)
            .bind(login.id)
            .bind(&r.redirect_uri)
            .bind(&r.code_challenge)
            .bind(want.as_str())
            .execute(&s.db)
            .await?;
            p.push(("code", code));
        }
    }
    if let Some(st) = &r.state {
        p.push(("state", st.clone()));
    }
    p.push(("iss", iss));
    let p: Vec<(&str, &str)> = p.iter().map(|(k, v)| (*k, v.as_str())).collect();
    Ok(Json(
        json!({ "redirect": with_params(&r.redirect_uri, &p) }),
    ))
}

// ---------- tokens ----------

/// The tokens of a grant, new: an access token and a refresh token.
async fn issue(db: &PgPool, grant: Uuid, access: Access) -> AppResult<Value> {
    let longest = settings::int(db, MCP_LONGEST_DAYS).await?;
    let at = data_encoding::BASE64URL_NOPAD.encode(&auth::random(32)?);
    let rt = data_encoding::BASE64URL_NOPAD.encode(&auth::random(32)?);
    sqlx::query(
        "insert into agent_tokens (token_hash, grant_id, kind, expires_at) values \
         ($1, $3, 'access', now() + make_interval(secs => $4)), \
         ($2, $3, 'refresh', (select created_at from agent_grants where id = $3) + make_interval(days => $5))",
    )
    .bind(auth::hash_token(&at))
    .bind(auth::hash_token(&rt))
    .bind(grant)
    .bind(ACCESS_SECONDS as f64)
    .bind(longest as i32)
    .execute(db)
    .await?;
    Ok(json!({
        "access_token": at,
        "token_type": "Bearer",
        "expires_in": ACCESS_SECONDS,
        "refresh_token": rt,
        "scope": access.scope(),
    }))
}

/// The SQL condition that a grant `g` has not run out.
macro_rules! grant_lives {
    () => {
        "g.created_at > now() - make_interval(days => $2) \
         and g.used_at > now() - make_interval(days => $3)"
    };
}

async fn lifetimes(db: &PgPool) -> AppResult<(i32, i32)> {
    let v = settings::system(db, &[MCP_LONGEST_DAYS, MCP_IDLE_DAYS]).await?;
    Ok((
        v[0].as_i64().unwrap_or(90) as i32,
        v[1].as_i64().unwrap_or(30) as i32,
    ))
}

fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    let ok_chars = verifier
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b));
    ok_chars
        && (43..=128).contains(&verifier.len())
        && data_encoding::BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes())) == challenge
}

async fn token(State(s): State<AppState>, Form(f): Form<HashMap<String, String>>) -> Response {
    match token_answer(&s.db, &f).await {
        Ok(Ok(v)) => (
            [
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
                (header::PRAGMA, HeaderValue::from_static("no-cache")),
            ],
            Json(v),
        )
            .into_response(),
        Ok(Err((code, why))) => oauth_error(StatusCode::BAD_REQUEST, code, &why),
        Err(e) => e.into_response(),
    }
}

type TokenAnswer = Result<Value, (&'static str, String)>;

async fn token_answer(db: &PgPool, f: &HashMap<String, String>) -> AppResult<TokenAnswer> {
    let get = |k: &str| f.get(k).map(String::as_str).unwrap_or("");
    match get("grant_type") {
        "authorization_code" => {
            type Code = (String, Uuid, String, String, String, bool);
            let row: Option<Code> = sqlx::query_as(
                "delete from oauth_codes where code_hash = $1 \
                 returning client_id, user_id, redirect_uri, challenge, access, expires_at > now()",
            )
            .bind(auth::hash_token(get("code")))
            .fetch_optional(db)
            .await?;
            let Some((client, user, redirect, challenge, access, fresh)) = row else {
                return Ok(Err((
                    "invalid_grant",
                    "the code is wrong or was used already".into(),
                )));
            };
            if !fresh {
                return Ok(Err((
                    "invalid_grant",
                    "the code ran out: connect again".into(),
                )));
            }
            if client != get("client_id") || redirect != get("redirect_uri") {
                return Ok(Err((
                    "invalid_grant",
                    "the code was given to another client or redirect".into(),
                )));
            }
            if !pkce_ok(get("code_verifier"), &challenge) {
                return Ok(Err((
                    "invalid_grant",
                    "the code_verifier does not fit".into(),
                )));
            }
            let access = Access::parse(&access);
            let grant: Uuid = sqlx::query_scalar(
                "insert into agent_grants (user_id, client_id, client_name, access) \
                 select $1, id, name, $3 from oauth_clients where id = $2 returning id",
            )
            .bind(user)
            .bind(&client)
            .bind(access.as_str())
            .fetch_one(db)
            .await?;
            Ok(Ok(issue(db, grant, access).await?))
        }
        "refresh_token" => {
            let (longest, idle) = lifetimes(db).await?;
            let row: Option<(Uuid, String, String)> = sqlx::query_as(concat!(
                "delete from agent_tokens t using agent_grants g \
                 where t.token_hash = $1 and t.kind = 'refresh' and g.id = t.grant_id \
                   and t.expires_at > now() and ",
                grant_lives!(),
                " \
                 returning g.id, g.client_id, g.access"
            ))
            .bind(auth::hash_token(get("refresh_token")))
            .bind(longest)
            .bind(idle)
            .fetch_optional(db)
            .await?;
            let Some((grant, client, access)) = row else {
                return Ok(Err((
                    "invalid_grant",
                    "the refresh token is wrong or ran out: connect again".into(),
                )));
            };
            if !get("client_id").is_empty() && get("client_id") != client {
                return Ok(Err((
                    "invalid_grant",
                    "the token belongs to another client".into(),
                )));
            }
            Ok(Ok(issue(db, grant, Access::parse(&access)).await?))
        }
        "" => Ok(Err(("invalid_request", "grant_type is missing".into()))),
        _ => Ok(Err((
            "unsupported_grant_type",
            "authorization_code and refresh_token work".into(),
        ))),
    }
}

/// RFC 7009. A refresh token ends its grant; an access token only itself.
async fn revoke(State(s): State<AppState>, Form(f): Form<HashMap<String, String>>) -> Response {
    if let Some(t) = f.get("token") {
        let h = auth::hash_token(t);
        let _ = sqlx::query(
            "delete from agent_grants where id in \
             (select grant_id from agent_tokens where token_hash = $1 and kind = 'refresh')",
        )
        .bind(&h)
        .execute(&s.db)
        .await;
        let _ = sqlx::query("delete from agent_tokens where token_hash = $1")
            .bind(&h)
            .execute(&s.db)
            .await;
    }
    StatusCode::OK.into_response()
}

// ---------- the bearer of a request ----------

/// The `401` that tells an agent where to get a token.
pub fn challenge(s: &AppState, h: &HeaderMap, error: Option<&str>) -> Response {
    let b = base(s, h);
    let mut v = format!("Bearer resource_metadata=\"{b}/.well-known/oauth-protected-resource\"");
    if let Some(e) = error {
        v.push_str(&format!(
            ", error=\"invalid_token\", error_description=\"{e}\""
        ));
    }
    let mut r = (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": error.unwrap_or("connect the agent with OAuth first") })),
    )
        .into_response();
    if let Ok(v) = HeaderValue::from_str(&v) {
        r.headers_mut().insert(header::WWW_AUTHENTICATE, v);
    }
    r
}

/// Who an MCP request is from, by its bearer token: the user and the agent,
/// with what the agent may do now.
pub async fn bearer(s: &AppState, h: &HeaderMap) -> Result<(Login, Agent), Response> {
    let token = h
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim);
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return Err(challenge(s, h, None));
    };
    let found = async {
        let (longest, idle) = lifetimes(&s.db).await?;
        let row: Option<(Uuid, String, String, Uuid, String)> = sqlx::query_as(concat!(
            "update agent_grants g set used_at = now() from agent_tokens t, users u \
             where t.token_hash = $1 and t.kind = 'access' and t.expires_at > now() \
               and g.id = t.grant_id and u.id = g.user_id and ",
            grant_lives!(),
            " \
             returning g.id, g.client_name, g.access, u.id, u.username"
        ))
        .bind(auth::hash_token(token))
        .bind(longest)
        .bind(idle)
        .fetch_optional(&s.db)
        .await?;
        let Some((grant, name, access, user, username)) = row else {
            return Ok::<_, AppError>(None);
        };
        let access = Access::parse(&access).min(most_for(&s.db, user).await?);
        Ok(Some((
            Login {
                id: user,
                name: username,
            },
            Agent {
                grant,
                name,
                access,
            },
        )))
    }
    .await;
    match found {
        Ok(Some((login, agent))) => {
            if agent.access == Access::Off {
                return Err(AppError::Forbidden(
                    "AI agents may not use Officia for you now: the settings mcp.access and \
                     mcp.agent_access decide"
                        .into(),
                )
                .into_response());
            }
            match auth::missing_2fa(&s.db, &login, "/mcp").await {
                Ok(Some(refused)) => Err(refused),
                Ok(None) => Ok((login, agent)),
                Err(e) => Err(e.into_response()),
            }
        }
        Ok(None) => Err(challenge(s, h, Some("the token is wrong or ran out"))),
        Err(e) => Err(e.into_response()),
    }
}

// ---------- the user's agents ----------

#[derive(Serialize, sqlx::FromRow)]
struct GrantRow {
    id: Uuid,
    client_name: String,
    access: String,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    used_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    ends_at: OffsetDateTime,
}

/// The agents the logged-in user connected, and where to connect more.
async fn my_agents(
    State(s): State<AppState>,
    h: HeaderMap,
    login: Login,
) -> AppResult<Json<Value>> {
    let (longest, idle) = lifetimes(&s.db).await?;
    let rows: Vec<GrantRow> = sqlx::query_as(concat!(
        "select g.id, g.client_name, g.access, g.created_at, g.used_at, \
           least(g.created_at + make_interval(days => $2), g.used_at + make_interval(days => $3)) as ends_at \
         from agent_grants g where g.user_id = $1 and ", grant_lives!(), " order by g.used_at desc"))
    .bind(login.id)
    .bind(longest)
    .bind(idle)
    .fetch_all(&s.db)
    .await?;
    Ok(Json(json!({
        "agents": rows,
        "mcp_url": format!("{}/mcp", base(&s, &h)),
        "most": most_for(&s.db, login.id).await?,
    })))
}

async fn disconnect(
    State(s): State<AppState>,
    login: Login,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let n = sqlx::query("delete from agent_grants where id = $1 and user_id = $2")
        .bind(id)
        .bind(login.id)
        .execute(&s.db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound("there is no such agent of yours".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Clears what ran out: codes, tokens, grants, and clients nobody approved.
pub async fn clear(db: &PgPool) -> AppResult<()> {
    let (longest, idle) = lifetimes(db).await?;
    sqlx::query("delete from oauth_codes where expires_at < now()")
        .execute(db)
        .await?;
    sqlx::query("delete from agent_tokens where expires_at < now()")
        .execute(db)
        .await?;
    sqlx::query(
        "delete from agent_grants where created_at < now() - make_interval(days => $1) \
         or used_at < now() - make_interval(days => $2)",
    )
    .bind(longest)
    .bind(idle)
    .execute(db)
    .await?;
    sqlx::query(
        "delete from oauth_clients c where c.created_at < now() - interval '1 day' \
         and not exists (select 1 from agent_grants g where g.client_id = c.id)",
    )
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects() {
        assert!(redirect_ok("https://claude.ai/api/mcp/auth_callback"));
        assert!(redirect_ok("http://localhost:33418/callback"));
        assert!(redirect_ok("http://127.0.0.1/cb"));
        assert!(redirect_ok("http://[::1]:5000/cb"));
        assert!(redirect_ok(
            "cursor://anysphere.cursor-retrieval/oauth/callback"
        ));
        assert!(!redirect_ok("http://example.com/cb"));
        assert!(!redirect_ok("http://localhost.evil.com/cb"));
        assert!(!redirect_ok("javascript:alert(1)"));
        assert!(!redirect_ok("https://x.com/cb#frag"));
        let reg = vec!["http://localhost:1234/callback".to_string()];
        assert!(redirect_matches(&reg, "http://localhost:5555/callback"));
        assert!(redirect_matches(&reg, "http://127.0.0.1:5555/callback"));
        assert!(!redirect_matches(&reg, "http://localhost:5555/other"));
        let reg = vec!["https://a.com/cb".to_string()];
        assert!(!redirect_matches(&reg, "https://a.com/cb2"));
    }

    #[test]
    fn pkce() {
        // RFC 7636, appendix B.
        assert!(pkce_ok(
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
        assert!(!pkce_ok(
            "short",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
    }

    #[test]
    fn query_values_are_encoded() {
        assert_eq!(
            with_params("https://a/cb?x=1", &[("code", "a b&c"), ("state", "s")]),
            "https://a/cb?x=1&code=a%20b%26c&state=s"
        );
    }
}
