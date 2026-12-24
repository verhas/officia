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
    /// A linked directory and the folder it holds: `OFFICIA_LINK_DIR` and
    /// `OFFICIA_LINK_FOLDER`, such as `Company`.
    pub link: Option<(PathBuf, String)>,
    /// Where people and agents reach the server, such as
    /// `https://officia.example.com` (`OFFICIA_PUBLIC_URL`). Without it, the
    /// address each request names is used.
    pub public_url: Option<String>,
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
        let link = match (
            std::env::var("OFFICIA_LINK_DIR")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            std::env::var("OFFICIA_LINK_FOLDER")
                .ok()
                .filter(|s| !s.trim().is_empty()),
        ) {
            (Some(d), Some(f)) => Some((d.into(), f)),
            (None, None) => None,
            _ => anyhow::bail!(
                "a linked directory needs both OFFICIA_LINK_DIR and OFFICIA_LINK_FOLDER"
            ),
        };
        let public_url = std::env::var("OFFICIA_PUBLIC_URL")
            .ok()
            .map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty());
        Ok(Self {
            public_url,
            database_url,
            addr,
            web_dir,
            dev,
            link,
        })
    }
}
