//! A linked directory: the definitions of one folder are written to a
//! directory, normally a git work copy, after every change. See
//! `docs/import-export.md`.
//!
//! - Officia never reads the directory by itself, except to fill a new
//!   database at start. After a `git pull`, someone imports.
//! - A file that changed on disk since Officia last read or wrote it is not
//!   overwritten, nor removed: the change stays in the database and the user
//!   is told to import first.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::{
    extract::{MatchedPath, Request, State},
    http::{HeaderValue, Method},
    middleware::Next,
    response::Response,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    AppState,
    access::Actor,
    error::{AppError, AppResult},
    exchange::{self, FOLDER, META, TYPES},
    tree,
};

/// The response header that carries what could not be written, as
/// percent-encoded JSON: a list of sentences.
pub const HEADER: &str = "x-officia-link";

pub struct Link {
    dir: PathBuf,
    folder: Uuid,
    folder_path: String,
    /// Files that are not written, with why. Holding the lock also keeps two
    /// writes from running at once.
    blocked: Mutex<BTreeMap<String, String>>,
}

/// What `GET /api/link` says.
#[derive(Debug, Serialize)]
pub struct Status {
    pub linked: bool,
    pub dir: Option<String>,
    pub folder_id: Option<Uuid>,
    pub folder_path: Option<String>,
    /// Files Officia does not write now, with why.
    pub blocked: Vec<Blocked>,
}

#[derive(Debug, Serialize)]
pub struct Blocked {
    pub path: String,
    pub why: String,
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The hash of a file on disk; none when there is no such file.
fn disk_hash(path: &Path) -> std::io::Result<Option<String>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(hash(&b))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Writes a file whole: to a file beside it first, then renamed over it.
fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.officia-tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file")
    ));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Whether a file name is one of the definition files.
fn is_definition_file(name: &str) -> bool {
    name == FOLDER || name.ends_with(META) || TYPES.iter().any(|(_, end)| name.ends_with(end))
}

/// The folder at a path such as `Company/Workflows`: the tree's name, then
/// the folders down from its root.
async fn find_folder(db: &PgPool, path: &[&str]) -> AppResult<Option<Uuid>> {
    let Some((first, rest)) = path.split_first() else {
        return Ok(None);
    };
    let mut at: Option<Uuid> = sqlx::query_scalar(
        "select id from nodes where parent_id is null and name = $1 order by created_at limit 1",
    )
    .bind(first)
    .fetch_optional(db)
    .await?;
    for name in rest {
        let Some(parent) = at else { break };
        at = sqlx::query_scalar(
            "select id from nodes where parent_id = $1 and name = $2 order by created_at limit 1",
        )
        .bind(parent)
        .bind(name)
        .fetch_optional(db)
        .await?;
    }
    Ok(at)
}

/// Makes the folders of a path that do not exist yet, as the system.
async fn make_folder(db: &PgPool, path: &[&str]) -> AppResult<Uuid> {
    let sys = Actor::system();
    let mut at = match find_folder(db, &path[..1]).await? {
        Some(id) => id,
        None => tree::create_tree(db, &sys, path[0]).await?.root_id,
    };
    for i in 1..path.len() {
        at = match find_folder(db, &path[..=i]).await? {
            Some(id) => id,
            None => tree::create_node(db, &sys, at, path[i]).await?.id,
        };
    }
    Ok(at)
}

impl Link {
    /// Links the directory to the folder at `folder_path`. On a new database
    /// (`fresh`) the folder is made when missing and filled from the
    /// directory; then whatever differs is written out.
    pub async fn start(
        db: &PgPool,
        dir: PathBuf,
        folder_path: &str,
        fresh: bool,
    ) -> anyhow::Result<Arc<Link>> {
        use anyhow::Context;
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot make the linked directory {}", dir.display()))?;
        let dir = dir.canonicalize()?;
        let parts: Vec<&str> = folder_path
            .split('/')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        anyhow::ensure!(!parts.is_empty(), "OFFICIA_LINK_FOLDER is empty");
        let folder = match find_folder(db, &parts).await? {
            Some(id) => id,
            None if fresh => make_folder(db, &parts).await?,
            None => anyhow::bail!(
                "OFFICIA_LINK_FOLDER names “{folder_path}”, and there is no such folder"
            ),
        };
        let dir_text = dir.to_string_lossy().to_string();
        let same: bool = sqlx::query_scalar(
            "select exists (select 1 from link_state where dir = $1 and folder_id = $2)",
        )
        .bind(&dir_text)
        .bind(folder)
        .fetch_one(db)
        .await?;
        if !same {
            // Another directory or folder: what was known of the files is
            // of no use.
            sqlx::query("delete from link_files").execute(db).await?;
            sqlx::query(
                "insert into link_state (dir, folder_id) values ($1, $2) \
                 on conflict (single) do update set dir = excluded.dir, folder_id = excluded.folder_id",
            )
            .bind(&dir_text)
            .bind(folder)
            .execute(db)
            .await?;
        }
        let link = Arc::new(Link {
            dir,
            folder,
            folder_path: parts.join(" / "),
            blocked: Mutex::new(BTreeMap::new()),
        });
        if fresh {
            let files = link.read_dir(exchange::limits(db).await?)?;
            if files.iter().any(|(p, _)| !p.ends_with(FOLDER)) {
                let r = exchange::import(db, &Actor::system(), folder, files.clone(), true).await?;
                if r.applied {
                    link.record(db, &files).await?;
                    tracing::info!(
                        "filled {} from {}: {} items",
                        link.folder_path,
                        link.dir.display(),
                        r.items.len()
                    );
                } else {
                    for i in r.items.iter().filter(|i| i.status == "error") {
                        tracing::warn!("linked directory, {}: {}", i.path, i.notes.join("; "));
                    }
                    tracing::warn!("the database was not filled from the linked directory");
                }
            }
        }
        for m in link.write_out(db).await {
            tracing::warn!("linked directory: {m}");
        }
        tracing::info!("{} is linked to {}", link.folder_path, link.dir.display());
        Ok(link)
    }

    pub fn folder(&self) -> Uuid {
        self.folder
    }

    pub async fn status(&self) -> Status {
        Status {
            linked: true,
            dir: Some(self.dir.to_string_lossy().to_string()),
            folder_id: Some(self.folder),
            folder_path: Some(self.folder_path.clone()),
            blocked: self
                .blocked
                .lock()
                .await
                .iter()
                .map(|(p, w)| Blocked {
                    path: p.clone(),
                    why: w.clone(),
                })
                .collect(),
        }
    }

    /// The definition files in the directory, as an import takes them.
    /// Hidden files and directories, such as `.git`, are left out.
    pub fn read_dir(&self, lim: exchange::Limits) -> AppResult<Vec<(String, String)>> {
        let mut out = Vec::new();
        let mut total = 0usize;
        let mut todo = vec![(self.dir.clone(), String::new())];
        let failed = |e: std::io::Error| {
            AppError::Internal(anyhow::anyhow!("cannot read the linked directory: {e}"))
        };
        while let Some((dir, prefix)) = todo.pop() {
            for entry in std::fs::read_dir(&dir).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                let name = entry.file_name().to_string_lossy().to_string();
                if name.starts_with('.') {
                    continue;
                }
                let kind = entry.file_type().map_err(failed)?;
                if kind.is_dir() {
                    todo.push((entry.path(), format!("{prefix}{name}/")));
                } else if kind.is_file() && is_definition_file(&name) {
                    let text = std::fs::read_to_string(entry.path()).map_err(|_| {
                        AppError::BadRequest(format!("“{prefix}{name}” is not a text file"))
                    })?;
                    total += text.len();
                    if total > lim.bytes || out.len() >= lim.files {
                        return Err(AppError::BadRequest(
                            "the linked directory holds too much to import".into(),
                        ));
                    }
                    out.push((format!("{prefix}{name}"), text));
                }
            }
        }
        out.sort();
        Ok(out)
    }

    /// Notes files as they are on disk now, after they were imported.
    async fn record(&self, db: &PgPool, files: &[(String, String)]) -> AppResult<()> {
        let paths: Vec<&str> = files.iter().map(|(p, _)| p.as_str()).collect();
        let hashes: Vec<String> = files.iter().map(|(_, t)| hash(t.as_bytes())).collect();
        sqlx::query(
            "insert into link_files (path, hash) select * from unnest($1::text[], $2::text[]) \
             on conflict (path) do update set hash = excluded.hash, at = now()",
        )
        .bind(&paths)
        .bind(&hashes)
        .execute(db)
        .await?;
        Ok(())
    }

    /// Imports the directory into the linked folder, as `who`.
    pub async fn import(
        &self,
        db: &PgPool,
        who: &Actor,
        apply: bool,
    ) -> AppResult<exchange::Report> {
        let _held = self.blocked.lock().await;
        let files = self.read_dir(exchange::limits(db).await?)?;
        let r = exchange::import(db, who, self.folder, files.clone(), apply).await?;
        if r.applied {
            self.record(db, &files).await?;
        }
        Ok(r)
    }

    /// Writes what changed to the directory. Returns what the user should be
    /// told: files newly not written, and why.
    pub async fn write_out(&self, db: &PgPool) -> Vec<String> {
        let mut blocked = self.blocked.lock().await;
        match self.sync(db).await {
            Ok(now) => {
                let news = now
                    .iter()
                    .filter(|(p, w)| blocked.get(*p) != Some(*w))
                    .map(|(_, w)| w.clone())
                    .collect();
                *blocked = now;
                news
            }
            Err(e) => {
                tracing::warn!("linked directory: {e}");
                vec![format!(
                    "The change is saved, but the linked directory could not be written: {e}"
                )]
            }
        }
    }

    async fn sync(&self, db: &PgPool) -> anyhow::Result<BTreeMap<String, String>> {
        let (_, files) = exchange::collect(db, &Actor::system(), self.folder).await?;
        let known: HashMap<String, String> =
            sqlx::query_as::<_, (String, String)>("select path, hash from link_files")
                .fetch_all(db)
                .await?
                .into_iter()
                .collect();
        let mut problems = BTreeMap::new();
        let mut wrote: Vec<(String, String)> = Vec::new();
        let mut gone: Vec<String> = Vec::new();
        let mut objects = Vec::new();
        let mut wanted = HashSet::new();
        let not_written = |p: &str, how: &str| {
            format!(
                "“{p}” was {how} in the linked directory since Officia last read or wrote it, \
                 so Officia does not write it. The change is saved in Officia: import from the \
                 linked directory, then save again."
            )
        };
        for f in &files {
            wanted.insert(f.path.as_str());
            let want = hash(f.text.as_bytes());
            let known_hash = known.get(&f.path);
            // Officia has not changed it since: whatever is on disk stays.
            if known_hash == Some(&want) {
                continue;
            }
            let full = self.dir.join(&f.path);
            let disk = match disk_hash(&full) {
                Ok(d) => d,
                Err(e) => {
                    problems.insert(f.path.clone(), format!("“{}” cannot be read: {e}", f.path));
                    continue;
                }
            };
            if disk.as_ref() != Some(&want) {
                match (known_hash, &disk) {
                    (Some(k), Some(d)) if k == d => {}
                    (None, None) => {}
                    (Some(_), None) => {
                        problems.insert(f.path.clone(), not_written(&f.path, "removed"));
                        continue;
                    }
                    _ => {
                        problems.insert(f.path.clone(), not_written(&f.path, "changed"));
                        continue;
                    }
                }
                if let Err(e) = write_file(&full, &f.text) {
                    problems.insert(
                        f.path.clone(),
                        format!("“{}” cannot be written: {e}", f.path),
                    );
                    continue;
                }
            }
            wrote.push((f.path.clone(), want));
            objects.extend(f.object);
        }
        // Files Officia wrote that it no longer has: removed, unless someone
        // changed them.
        for (path, k) in &known {
            if wanted.contains(path.as_str()) {
                continue;
            }
            let full = self.dir.join(path);
            match disk_hash(&full) {
                Ok(None) => gone.push(path.clone()),
                Ok(Some(d)) if &d == k => match std::fs::remove_file(&full) {
                    Ok(()) => {
                        gone.push(path.clone());
                        self.prune(full.parent());
                    }
                    Err(e) => {
                        problems.insert(path.clone(), format!("“{path}” cannot be removed: {e}"));
                    }
                },
                Ok(Some(_)) => {
                    problems.insert(
                        path.clone(),
                        format!(
                            "“{path}” is no longer in Officia, but it was changed in the linked \
                             directory, so Officia leaves it there."
                        ),
                    );
                }
                Err(e) => {
                    problems.insert(path.clone(), format!("“{path}” cannot be read: {e}"));
                }
            }
        }
        let (paths, hashes): (Vec<String>, Vec<String>) = wrote.into_iter().unzip();
        let mut tx = db.begin().await?;
        sqlx::query(
            "insert into link_files (path, hash) select * from unnest($1::text[], $2::text[]) \
             on conflict (path) do update set hash = excluded.hash, at = now()",
        )
        .bind(&paths)
        .bind(&hashes)
        .execute(&mut *tx)
        .await?;
        sqlx::query("delete from link_files where path = any($1)")
            .bind(&gone)
            .execute(&mut *tx)
            .await?;
        exchange::remember(&mut *tx, &objects).await?;
        tx.commit().await?;
        Ok(problems)
    }

    /// Removes directories left empty, up to the linked directory.
    fn prune(&self, mut dir: Option<&Path>) {
        while let Some(d) = dir {
            if d == self.dir || !d.starts_with(&self.dir) || std::fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
    }
}

/// After every change through the API, writes what changed to the linked
/// directory, and tells the user what could not be written.
pub async fn after(State(s): State<AppState>, req: Request, next: Next) -> Response {
    // Checks and previews change nothing; the editors check while one types.
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_default();
    let changes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS)
        && !route.ends_with("/check")
        && !route.ends_with("/preview")
        && !route.ends_with("/export");
    let mut res = next.run(req).await;
    let Some(link) = s.link.as_ref() else {
        return res;
    };
    if !changes || !res.status().is_success() {
        return res;
    }
    let news = link.write_out(&s.db).await;
    if !news.is_empty() {
        let json = serde_json::to_string(&news).unwrap_or_default();
        if let Ok(v) = HeaderValue::from_str(&percent(&json)) {
            res.headers_mut().insert(HEADER, v);
        }
    }
    res
}

fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~ ".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_files_count() {
        assert!(is_definition_file("_folder.json"));
        assert!(is_definition_file("a.star"));
        assert!(is_definition_file("a.star.meta.json"));
        assert!(is_definition_file("P.workflow.json"));
        assert!(!is_definition_file("README.md"));
        assert_eq!(percent("a “b”"), "a %E2%80%9Cb%E2%80%9D");
    }
}
