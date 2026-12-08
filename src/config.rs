//! Settings read from the environment (and from `.env` in development).

use std::{net::SocketAddr, path::PathBuf};

use anyhow::Context;

pub struct Config {
    pub database_url: String,
    pub addr: SocketAddr,
    pub web_dir: PathBuf,
    /// Development conveniences, such as creating a first user.
    /// Only ever true in debug builds.
    pub dev: bool,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let database_url = std::env::var("DATABASE_URL")
            .context("DATABASE_URL is not set; copy .env.example to .env")?;
        let addr = std::env::var("OFFICIA_ADDR")
            .unwrap_or_else(|_| "127.0.0.1:8080".into())
            .parse()
            .context("OFFICIA_ADDR is not a valid address such as 127.0.0.1:8080")?;
        let web_dir = std::env::var("OFFICIA_WEB_DIR")
            .unwrap_or_else(|_| "web".into())
            .into();
        let dev_requested = std::env::var("OFFICIA_DEV")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        let dev = dev_requested && cfg!(debug_assertions);
        if dev_requested && !dev {
            tracing::warn!("OFFICIA_DEV is ignored in release builds");
        }
        Ok(Self {
            database_url,
            addr,
            web_dir,
            dev,
        })
    }
}
