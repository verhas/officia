//! Officia server: one process that holds the data, runs the scripts and
//! serves the web client.

mod access;
mod api;
mod audit;
mod config;
mod dev;
mod error;
mod exchange;
mod groups;
mod owners;
mod runs;
mod script;
mod tree;
mod types;
mod users;
mod workflow;

use std::time::Duration;

use anyhow::Context;
use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower_http::{services::ServeDir, trace::TraceLayer};
use tracing_subscriber::EnvFilter;

#[derive(Clone)]
pub struct AppState {
    pub db: PgPool,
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

    if cfg.dev {
        dev::ensure_admin(&db).await?;
        dev::ensure_demo_users(&db).await?;
        dev::seed_trees(&db).await?;
    }

    let state = AppState { db };
    let mut app = Router::new().route("/api/health", get(health));
    // No login yet, so the data API is only available in development mode.
    // Every change through it is written to the activity log.
    if cfg.dev {
        app = app.merge(
            api::router().route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                audit::record,
            )),
        );
    } else {
        tracing::warn!("not in development mode: the data API is disabled until login exists");
    }
    let app = app
        .fallback_service(ServeDir::new(&cfg.web_dir))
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
