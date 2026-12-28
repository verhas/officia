//! Officia server: one process that holds the data, runs the scripts and
//! serves the web client.

mod access;
mod api;
mod audit;
mod auth;
mod config;
mod dev;
mod error;
mod exchange;
mod groups;
mod link;
mod maintenance;
mod mcp;
mod oauth;
mod owners;
mod relations;
mod runs;
mod script;
mod script_test;
mod settings;
mod trash;
mod tree;
mod types;
mod users;
mod workflow;

use std::{sync::Arc, time::Duration};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, StatusCode, header},
    routing::get,
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower_http::{services::ServeDir, set_header::SetResponseHeader, trace::TraceLayer};
use tracing_subscriber::EnvFilter;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
    /// The linked directory, when there is one.
    pub link: Option<Arc<link::Link>>,
    /// Development mode: plain HTTP, and administrators may act as others.
    pub dev: bool,
    /// `OFFICIA_PUBLIC_URL`, when set.
    pub public_url: Option<String>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("officia=info,tower_http=info")),
        )
        .init();

    let cfg = config::Config::from_env()?;

    let db = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(5))
        .connect(&cfg.database_url)
        .await
        .context("cannot connect to PostgreSQL; is it running? (`just db` starts it)")?;

    sqlx::migrate!()
        .run(&db)
        .await
        .context("database migration failed")?;
    tracing::info!("database is up to date");

    // A new database: the linked directory may fill it.
    let fresh: bool = sqlx::query_scalar("select not exists (select 1 from trees)")
        .fetch_one(&db)
        .await?;
    if cfg.dev {
        dev::ensure_admin(&db).await?;
        dev::ensure_demo_users(&db).await?;
        dev::seed_trees(&db).await?;
    } else {
        auth::ensure_first_admin(&db).await?;
    }

    let link = match &cfg.link {
        Some((dir, folder)) => Some(link::Link::start(&db, dir.clone(), folder, fresh).await?),
        None => None,
    };
    maintenance::start(db.clone());
    let state = AppState {
        db,
        link,
        dev: cfg.dev,
        public_url: cfg.public_url.clone(),
    };
    let app = Router::new().route("/api/health", get(health));
    // The data API needs a logged-in user. Every change through it is
    // written to the activity log.
    // The MCP server calls the same API as the agent's user, who is known
    // from the bearer token instead of a session.
    let logged = |r: Router<AppState>| {
        r.route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            audit::record,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            link::after,
        ))
    };
    let _ = mcp::API.set(logged(api::router()).with_state(state.clone()));
    let app = app
        .merge(oauth::public())
        .merge(mcp::router())
        .merge(api::public())
        .merge(
            api::router()
                .merge(oauth::router())
                .route_layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    audit::record,
                ))
                .route_layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    link::after,
                ))
                .route_layer(axum::middleware::from_fn_with_state(
                    state.clone(),
                    auth::require,
                )),
        );
    let app = app
        // The pages and their shared scripts change together: browsers ask
        // each time whether a file changed (a cheap 304 when not), so a page
        // never runs with an old copy of a script it needs.
        .fallback_service(SetResponseHeader::overriding(
            ServeDir::new(&cfg.web_dir),
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache"),
        ))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(cfg.addr)
        .await
        .with_context(|| format!("cannot listen on {}", cfg.addr))?;
    tracing::info!("listening on http://{}", cfg.addr);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            tokio::signal::ctrl_c().await.ok();
        })
        .await?;
    Ok(())
}

/// Reports whether the server can reach its database.
async fn health(State(state): State<AppState>) -> Result<Json<Value>, (StatusCode, String)> {
    let version: String = sqlx::query_scalar("select version()")
        .fetch_one(&state.db)
        .await
        .map_err(|e| (StatusCode::SERVICE_UNAVAILABLE, e.to_string()))?;
    Ok(Json(json!({ "status": "ok", "database": version })))
}
