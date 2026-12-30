//! Export and import of definitions as files: workflow scripts, workflows,
//! form definitions and action forms, with a meta file beside each, and a
//! `_folder.json` in each directory. See `docs/import-export.md`.
//!
//! An import runs in one transaction. A preview is the same import, rolled
//! back, so it reports exactly what the import would do.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Cursor, Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    access::{Actor, CHANGE_POLICY, READ, WRITE, has},
    can,
    error::{AppError, AppResult},
    rights, script,
    tree::{self, object_rights},
};

/// The right on a folder to import into it.
pub const IMPORT: &str = "import";

/// The types that are exported and imported, with the end of their file
/// names.
pub const TYPES: [(&str, &str); 6] = [
    ("workflow-test", ".test.star"),
    ("workflow-script", ".star"),
    ("workflow-definition", ".workflow.json"),
    ("form-definition", ".form.json"),
    ("workflow-action-form", ".action-form.json"),
    ("relation-kind", ".relation.json"),
];
pub const META: &str = ".meta.json";
pub const FOLDER: &str = "_folder.json";

/// How much an upload may hold.
/// The most an import request may carry; the settings `import.max_mib` and
/// `import.max_files` set the limits below it.
pub const HARD_MAX: usize = 1024 * 1024 * 1024;

/// How much one import may hold.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub bytes: usize,
    pub files: usize,
}

pub async fn limits(db: &sqlx::PgPool) -> AppResult<Limits> {
    use crate::settings::{IMPORT_FILES, IMPORT_MIB};
    let v = crate::settings::system(db, &[IMPORT_MIB, IMPORT_FILES]).await?;
    Ok(Limits {
        bytes: (v[0].as_u64().unwrap_or(32) as usize * 1024 * 1024).min(HARD_MAX),
        files: v[1].as_u64().unwrap_or(5000) as usize,
    })
}

fn ending(ty: &str) -> Option<&'static str> {
    TYPES.iter().find(|(t, _)| *t == ty).map(|(_, e)| *e)
}

/// What is beside each object's file.
#[derive(Debug, Serialize, Deserialize)]
struct Meta {
    id: Uuid,
    #[serde(rename = "type")]
    ty: String,
    name: String,
    #[serde(default)]
    policy: Option<String>,
}

/// What is in each directory's `_folder.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct FolderMeta {
    #[serde(default)]
    id: Option<Uuid>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    policy: Option<String>,
}

/// A name as a file name: no separators, nothing a file system refuses.
fn file_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    let s = s
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .trim();
    if s.is_empty() { "_".into() } else { s.into() }
}

/// A name not yet taken in a directory.
fn unique(taken: &mut HashSet<String>, base: &str, end: &str) -> String {
    let mut n = 1;
    loop {
        let name = if n == 1 {
            format!("{base}{end}")
        } else {
            format!("{base} ({n}){end}")
        };
        if taken.insert(name.to_lowercase()) {
            return name;
        }
        n += 1;
    }
}

fn pretty(v: &impl Serialize) -> String {
    let mut s = serde_json::to_string_pretty(v).unwrap_or_default();
    s.push('\n');
    s
}

/// The content of an object as stored, to see whether it changed since it
/// was last exported or imported.
macro_rules! hash {
    () => {
        "md5(coalesce(text_content, form_data::text, ''))"
    };
}

/// Marks objects as being, in Officia, as they are in the files now.
pub(crate) async fn remember<'e>(db: impl sqlx::PgExecutor<'e>, ids: &[Uuid]) -> AppResult<()> {
    sqlx::query(concat!(
        "insert into definition_sync (object_id, hash) select id, ",
        hash!(),
        " from objects where id = any($1) \
         on conflict (object_id) do update set hash = excluded.hash, at = now()"
    ))
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

/// Hand-over groups and the policies of states are written by name, as ids
/// differ between installations.
async fn groups_to_names(db: &PgPool, mut v: Value) -> AppResult<Value> {
    if let Some(states) = v.get_mut("states").and_then(Value::as_array_mut) {
        for s in states {
            if let Some(id) = s
                .get("policy")
                .and_then(Value::as_str)
                .and_then(|p| p.parse::<Uuid>().ok())
            {
                let name: Option<String> =
                    sqlx::query_scalar("select name from objects where id = $1 and kind = 'acl'")
                        .bind(id)
                        .fetch_optional(db)
                        .await?;
                if let Some(n) = name {
                    s["policy"] = Value::String(n);
                }
            }
            let Some(id) = s.get("handover").and_then(Value::as_str) else {
                continue;
            };
            let Ok(id) = id.parse::<Uuid>() else { continue };
            let name: Option<String> =
                sqlx::query_scalar("select name from principals where id = $1")
                    .bind(id)
                    .fetch_optional(db)
                    .await?;
            if let Some(n) = name {
                s["handover"] = Value::String(n);
            }
        }
    }
    Ok(v)
}

/// The other way round; a group that does not exist here is dropped, and
/// said.
async fn names_to_groups(
    tx: &mut Transaction<'_, Postgres>,
    mut v: Value,
    notes: &mut Vec<String>,
) -> AppResult<Value> {
    if let Some(states) = v.get_mut("states").and_then(Value::as_array_mut) {
        for s in states {
            if let Some(name) = s.get("policy").and_then(Value::as_str).map(str::to_string)
                && name.parse::<Uuid>().is_err()
            {
                match policy_by_name(tx, &name).await? {
                    Some(id) => s["policy"] = json!(id),
                    None => {
                        notes.push(format!(
                            "there is no single access policy “{name}” here, so the state “{}” names no policy",
                            s.get("title").and_then(Value::as_str).unwrap_or("?")
                        ));
                        s["policy"] = Value::Null;
                    }
                }
            }
            let Some(name) = s
                .get("handover")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                continue;
            };
            if name.parse::<Uuid>().is_ok() {
                continue;
            }
            let id: Option<Uuid> = sqlx::query_scalar(
                "select id from principals where name = $1 and kind <> 'user' \
                 order by kind limit 1",
            )
            .bind(&name)
            .fetch_optional(&mut **tx)
            .await?;
            match id {
                Some(id) => s["handover"] = json!(id),
                None => {
                    notes.push(format!(
                        "there is no group “{name}” here, so the state “{}” hands the run over to nobody",
                        s.get("title").and_then(Value::as_str).unwrap_or("?")
                    ));
                    s["handover"] = Value::Null;
                }
            }
        }
    }
    Ok(v)
}

async fn policy_name(db: &PgPool, acl: Uuid) -> AppResult<String> {
    Ok(sqlx::query_scalar("select name from objects where id = $1")
        .bind(acl)
        .fetch_one(db)
        .await?)
}

// ---------------------------------------------------------------- export

/// The definitions in a folder and the folders inside, that the user may
/// read, as a ZIP. Returns the file name too.
pub async fn export(db: &PgPool, who: &Actor, node_id: Uuid) -> AppResult<(String, Vec<u8>)> {
    let (top, files) = collect(db, who, node_id).await?;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let failed = |e: String| AppError::Internal(anyhow::anyhow!("cannot write the ZIP: {e}"));
    for f in &files {
        zip.start_file(&f.path, options)
            .map_err(|e| failed(e.to_string()))?;
        zip.write_all(f.text.as_bytes())
            .map_err(|e| failed(e.to_string()))?;
    }
    let bytes = zip
        .finish()
        .map_err(|e| failed(e.to_string()))?
        .into_inner();
    let ids: Vec<Uuid> = files.iter().filter_map(|f| f.object).collect();
    remember(db, &ids).await?;
    Ok((format!("{}.zip", file_name(&top)), bytes))
}

/// One file of an export.
pub struct OutFile {
    pub path: String,
    pub text: String,
    /// The object the file holds; none for meta files and `_folder.json`.
    pub object: Option<Uuid>,
}

/// The files of an export of a folder, and the folder's name.
pub async fn collect(db: &PgPool, who: &Actor, node_id: Uuid) -> AppResult<(String, Vec<OutFile>)> {
    let top = tree::node(db, who, node_id).await?;
    if !has(&top.rights, READ) {
        return Err(AppError::NotFound("no such folder".into()));
    }
    // Folders the user may read, with every folder above them readable.
    let nodes: Vec<(Uuid, Option<Uuid>, String, Uuid, bool)> = sqlx::query_as(concat!(
        "with recursive sub as ( \
             select id, parent_id, name, acl_id, 0 as depth from nodes where id = $1 \
             union all \
             select n.id, n.parent_id, n.name, n.acl_id, sub.depth + 1 \
             from nodes n join sub on n.parent_id = sub.id \
         ) select id, parent_id, name, acl_id, ",
        can!("acl_id", "read", "$2"),
        " from sub order by depth, name"
    ))
    .bind(node_id)
    .bind(who.p())
    .fetch_all(db)
    .await?;
    let mut dirs: HashMap<Uuid, String> = HashMap::new();
    let mut taken: HashMap<Uuid, HashSet<String>> = HashMap::new();
    let mut files: Vec<OutFile> = Vec::new();
    let file = |path: String, text: String, object: Option<Uuid>| OutFile { path, text, object };
    for (id, parent, name, acl, readable) in nodes {
        let dir = if id == node_id {
            String::new()
        } else {
            let Some(p) = parent.and_then(|p| dirs.get(&p).cloned()) else {
                continue;
            };
            if !readable {
                continue;
            }
            let t = taken.entry(parent.unwrap_or_default()).or_default();
            format!("{p}{}/", unique(t, &file_name(&name), ""))
        };
        let meta = FolderMeta {
            id: Some(id),
            name: Some(name),
            policy: Some(policy_name(db, acl).await?),
        };
        files.push(file(format!("{dir}{FOLDER}"), pretty(&meta), None));
        dirs.insert(id, dir);
    }
    let types: Vec<&str> = TYPES.iter().map(|(t, _)| *t).collect();
    let ids: Vec<Uuid> = dirs.keys().copied().collect();
    type Row = (
        Uuid,
        String,
        Uuid,
        String,
        String,
        Option<String>,
        Option<Value>,
        Uuid,
    );
    let leaves: Vec<Row> = sqlx::query_as(concat!(
        "select l.node_id, l.name, o.id, o.type, o.name, o.text_content, o.form_data, o.acl_id \
             from leaves l join objects o on o.id = l.object_id \
             where l.node_id = any($1) and o.type = any($3) and ",
        can!("l.acl_id", "read", "$2"),
        " order by l.name, o.id"
    ))
    .bind(&ids)
    .bind(who.p())
    .bind(&types)
    .fetch_all(db)
    .await?;
    let mut seen = HashSet::new();
    for (node, leaf_name, id, ty, obj_name, text, form, acl) in leaves {
        // An object in several folders is written once.
        if !seen.insert(id) || !has(&object_rights(db, who, id).await.unwrap_or_default(), READ) {
            continue;
        }
        let (Some(dir), Some(end)) = (dirs.get(&node), ending(&ty)) else {
            continue;
        };
        let content = match ty.as_str() {
            "workflow-script" | "workflow-test" => text.unwrap_or_default(),
            "workflow-definition" => {
                pretty(&groups_to_names(db, form.unwrap_or(Value::Null)).await?)
            }
            _ => pretty(&form.unwrap_or(Value::Null)),
        };
        let t = taken.entry(node).or_default();
        let name = unique(t, &file_name(&leaf_name), end);
        let meta = Meta {
            id,
            ty,
            name: obj_name,
            policy: Some(policy_name(db, acl).await?),
        };
        files.push(file(format!("{dir}{name}{META}"), pretty(&meta), None));
        files.push(file(format!("{dir}{name}"), content, Some(id)));
    }
    Ok((top.name, files))
}

// ---------------------------------------------------------------- import

/// Reads the text files of a ZIP.
pub fn unzip(bytes: &[u8], lim: Limits) -> AppResult<Vec<(String, String)>> {
    if bytes.len() > lim.bytes {
        return Err(AppError::TooLarge(format!(
            "the ZIP is larger than {} MiB, the most an import may have",
            lim.bytes / 1024 / 1024
        )));
    }
    let bad = |e: String| AppError::BadRequest(format!("this is not a ZIP that can be read: {e}"));
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| bad(e.to_string()))?;
    if zip.len() > lim.files {
        return Err(AppError::BadRequest(format!(
            "the ZIP has more than {} files",
            lim.files
        )));
    }
    let mut out = Vec::new();
    let mut total = 0usize;
    for i in 0..zip.len() {
        let f = zip.by_index(i).map_err(|e| bad(e.to_string()))?;
        if f.is_dir() {
            continue;
        }
        let name = f.name().map_err(|e| bad(e.to_string()))?.to_string();
        let mut text = String::new();
        f.take((lim.bytes - total) as u64 + 1)
            .read_to_string(&mut text)
            .map_err(|_| AppError::BadRequest(format!("“{name}” is not a text file")))?;
        total += text.len();
        if total > lim.bytes {
            return Err(AppError::BadRequest(format!(
                "the files in the ZIP are larger than {} MiB",
                lim.bytes / 1024 / 1024
            )));
        }
        out.push((name, text));
    }
    Ok(out)
}

/// One line of the report.
#[derive(Debug, Serialize)]
pub struct Item {
    pub path: String,
    /// `folder` or the type of an object.
    #[serde(rename = "type")]
    pub ty: String,
    pub id: Option<Uuid>,
    pub name: Option<String>,
    /// new, changed, unchanged, skipped or error.
    pub status: &'static str,
    /// It was changed in Officia since it was last exported or imported, so
    /// the import replaces that change.
    pub changed_here: bool,
    pub notes: Vec<String>,
}

/// An object in the folder that no file names. It is never deleted.
#[derive(Debug, Serialize)]
pub struct Missing {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub ty: String,
    pub name: String,
    pub folder: String,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub applied: bool,
    pub errors: usize,
    pub items: Vec<Item>,
    pub missing: Vec<Missing>,
}

impl Item {
    fn new(path: &str, ty: &str) -> Self {
        Item {
            path: path.into(),
            ty: ty.into(),
            id: None,
            name: None,
            status: "unchanged",
            changed_here: false,
            notes: Vec::new(),
        }
    }
    fn fail(mut self, why: impl Into<String>) -> Self {
        self.status = "error";
        self.notes.push(why.into());
        self
    }
}

/// Paths as `a/b/c`: no empty parts, no `..`, and without a directory that
/// only wraps everything, as when a folder was zipped with its name.
fn clean_paths(files: Vec<(String, String)>) -> AppResult<Vec<(String, String)>> {
    let mut out = Vec::new();
    for (p, t) in files {
        let parts: Vec<&str> = p
            .split(['/', '\\'])
            .filter(|s| !s.is_empty() && *s != ".")
            .collect();
        if parts.contains(&"..") {
            return Err(AppError::BadRequest(format!(
                "the path “{p}” leaves its directory"
            )));
        }
        // Left by macOS in ZIPs.
        if parts.first() == Some(&"__MACOSX") || parts.last() == Some(&".DS_Store") {
            continue;
        }
        if !parts.is_empty() {
            out.push((parts.join("/"), t));
        }
    }
    loop {
        let first: HashSet<&str> = out
            .iter()
            .map(|(p, _)| p.split('/').next().unwrap_or(""))
            .collect();
        let wrapped = first.len() == 1 && out.iter().all(|(p, _)| p.contains('/'));
        if !wrapped {
            break;
        }
        out = out
            .into_iter()
            .map(|(p, t)| {
                (
                    p.split_once('/').map(|(_, r)| r.to_string()).unwrap_or(p),
                    t,
                )
            })
            .collect();
    }
    Ok(out)
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn last_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, f)| f)
}

async fn node_rights(
    tx: &mut Transaction<'_, Postgres>,
    who: &Actor,
    node: Uuid,
) -> AppResult<Vec<String>> {
    Ok(sqlx::query_scalar(concat!(
        "select ",
        rights!("n.acl_id", "$2"),
        " from nodes n where n.id = $1"
    ))
    .bind(node)
    .bind(who.p())
    .fetch_one(&mut **tx)
    .await?)
}

/// The policy of that name; none when there is none, or more than one.
async fn policy_by_name(tx: &mut Transaction<'_, Postgres>, name: &str) -> AppResult<Option<Uuid>> {
    let ids: Vec<Uuid> =
        sqlx::query_scalar("select id from objects where type = 'acl' and name = $1 limit 2")
            .bind(name)
            .fetch_all(&mut **tx)
            .await?;
    Ok(if ids.len() == 1 { Some(ids[0]) } else { None })
}

/// Whether a folder takes objects of a type.
async fn folder_takes(tx: &mut Transaction<'_, Postgres>, node: Uuid, ty: &str) -> AppResult<bool> {
    let (types, only): (Vec<String>, bool) =
        sqlx::query_as("select types, types_only from nodes where id = $1")
            .bind(node)
            .fetch_one(&mut **tx)
            .await?;
    Ok(!only || types.iter().any(|t| t == ty))
}

/// The folders of the subtree under `top`, each with its path.
async fn subtree(
    tx: &mut Transaction<'_, Postgres>,
    top: Uuid,
) -> AppResult<HashMap<Uuid, String>> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "with recursive sub as ( \
             select id, ''::text as path from nodes where id = $1 \
             union all \
             select n.id, sub.path || n.name || '/' from nodes n join sub on n.parent_id = sub.id \
         ) select id, path from sub",
    )
    .bind(top)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Imports files into a folder: `apply` false only reports what it would do.
/// Nothing is applied when anything fails.
pub async fn import(
    db: &PgPool,
    who: &Actor,
    node_id: Uuid,
    files: Vec<(String, String)>,
    apply: bool,
) -> AppResult<Report> {
    let top = tree::node(db, who, node_id).await?;
    if !has(&top.rights, IMPORT) {
        return Err(AppError::Forbidden(
            "you may not import into this folder: that needs the right “Import” on it".into(),
        ));
    }
    let lim = limits(db).await?;
    if files.len() > lim.files {
        return Err(AppError::BadRequest(format!(
            "more than {} files: an import may have {} at most",
            files.len(),
            lim.files
        )));
    }
    let size: usize = files.iter().map(|(_, t)| t.len()).sum();
    if size > lim.bytes {
        return Err(AppError::TooLarge(format!(
            "the files are larger than {} MiB, the most an import may have",
            lim.bytes / 1024 / 1024
        )));
    }
    let files: BTreeMap<String, String> = clean_paths(files)?.into_iter().collect();
    let mut items: Vec<Item> = Vec::new();
    let mut tx = db.begin().await?;

    // Folders first, from the top down.
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for p in files.keys() {
        let mut d = parent_of(p);
        while !d.is_empty() {
            dirs.insert(d.to_string());
            d = parent_of(d);
        }
    }
    let mut dirs: Vec<String> = dirs.into_iter().collect();
    dirs.sort_by_key(|d| d.matches('/').count());
    let mut folders: HashMap<String, Uuid> = HashMap::from([(String::new(), node_id)]);
    let inside = subtree(&mut tx, node_id).await?;
    for dir in &dirs {
        let mut item = Item::new(dir, "folder");
        let Some(&parent) = folders.get(parent_of(dir)) else {
            continue;
        };
        let meta: FolderMeta = match files.get(&format!("{dir}/{FOLDER}")) {
            Some(t) => match serde_json::from_str(t) {
                Ok(m) => m,
                Err(e) => {
                    items.push(item.fail(format!("{FOLDER} cannot be read: {e}")));
                    continue;
                }
            },
            None => FolderMeta::default(),
        };
        let name = match tree::clean_name(meta.name.as_deref().unwrap_or(last_of(dir))) {
            Ok(n) => n,
            Err(e) => {
                items.push(item.fail(e.to_string()));
                continue;
            }
        };
        item.name = Some(name.clone());
        // The same folder: by its id inside the folder imported into, or by
        // its name.
        let by_id = meta.id.filter(|id| inside.contains_key(id));
        let found: Option<(Uuid, String, Option<Uuid>)> = match by_id {
            Some(id) => {
                sqlx::query_as("select id, name, parent_id from nodes where id = $1")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?
            }
            None => {
                sqlx::query_as(
                    "select id, name, parent_id from nodes where parent_id = $1 and name = $2 \
                     order by created_at limit 1",
                )
                .bind(parent)
                .bind(&name)
                .fetch_optional(&mut *tx)
                .await?
            }
        };
        match found {
            Some((id, old, at)) => {
                item.id = Some(id);
                if at != Some(parent) {
                    item.notes.push(format!(
                        "it is in “{}” here, and stays there",
                        inside.get(&id).map_or("?", |p| p.trim_end_matches('/'))
                    ));
                }
                if old != name {
                    if !has(&node_rights(&mut tx, who, id).await?, WRITE) {
                        items.push(item.fail(format!("you may not rename “{old}”")));
                        folders.insert(dir.clone(), id);
                        continue;
                    }
                    sqlx::query("update nodes set name = $2 where id = $1")
                        .bind(id)
                        .bind(&name)
                        .execute(&mut *tx)
                        .await?;
                    item.status = "changed";
                    item.notes.push(format!("renamed from “{old}”"));
                }
                folders.insert(dir.clone(), id);
            }
            None => {
                if !has(&node_rights(&mut tx, who, parent).await?, WRITE) {
                    items.push(item.fail("you may not add folders where it goes"));
                    continue;
                }
                let mut acl: Option<Uuid> = None;
                if let Some(p) = &meta.policy {
                    acl = policy_by_name(&mut tx, p).await?;
                    if acl.is_none() {
                        item.notes.push(format!(
                            "there is no policy “{p}” here, so it takes the policy of the folder above"
                        ));
                    }
                }
                let taken: bool = match meta.id {
                    Some(id) => {
                        sqlx::query_scalar("select exists (select 1 from nodes where id = $1)")
                            .bind(id)
                            .fetch_one(&mut *tx)
                            .await?
                    }
                    None => true,
                };
                let id: Uuid = sqlx::query_scalar(
                    "insert into nodes (id, tree_id, parent_id, name, acl_id, types, types_only) \
                     select $1, tree_id, id, $3, coalesce($4, acl_id), types, types_only \
                     from nodes where id = $2 returning id",
                )
                .bind(meta.id.filter(|_| !taken).unwrap_or_else(Uuid::new_v4))
                .bind(parent)
                .bind(&name)
                .bind(acl)
                .fetch_one(&mut *tx)
                .await?;
                item.id = Some(id);
                item.status = "new";
                folders.insert(dir.clone(), id);
            }
        }
        if item.status != "unchanged" || !item.notes.is_empty() {
            items.push(item);
        }
    }

    // Then the objects.
    let mut ids_in_files = HashSet::new();
    let mut touched = Vec::new();
    for (path, text) in &files {
        let last = last_of(path);
        if last == FOLDER {
            continue;
        }
        if let Some(of) = path.strip_suffix(META) {
            if !files.contains_key(of) {
                items.push(Item::new(path, "?").fail("the file it describes is missing"));
            }
            continue;
        }
        let Some(meta_text) = files.get(&format!("{path}{META}")) else {
            let mut i = Item::new(path, "?");
            i.status = "skipped";
            i.notes
                .push(format!("no {META} beside it, so it is not imported"));
            items.push(i);
            continue;
        };
        let Some(&folder) = folders.get(parent_of(path)) else {
            items.push(Item::new(path, "?").fail("its folder could not be imported"));
            continue;
        };
        let item = match serde_json::from_str::<Meta>(meta_text) {
            Err(e) => Item::new(path, "?").fail(format!("its meta file cannot be read: {e}")),
            Ok(meta) => {
                if !ids_in_files.insert(meta.id) {
                    Item::new(path, &meta.ty).fail("another file has the same id")
                } else {
                    import_object(db, &mut tx, who, folder, &inside, path, text, meta).await?
                }
            }
        };
        if let (Some(id), "new" | "changed" | "unchanged") = (item.id, item.status) {
            touched.push(id);
        }
        items.push(item);
    }

    // What the folder has that no file names.
    let types: Vec<&str> = TYPES.iter().map(|(t, _)| *t).collect();
    let ids: Vec<Uuid> = inside.keys().copied().collect();
    let rows: Vec<(Uuid, String, String, Uuid)> = sqlx::query_as(concat!(
        "select distinct on (o.id) o.id, o.type, o.name, l.node_id from leaves l \
         join objects o on o.id = l.object_id where l.node_id = any($1) and o.type = any($2) and ",
        can!("o.acl_id", "read", "$3")
    ))
    .bind(&ids)
    .bind(&types)
    .bind(who.p())
    .fetch_all(&mut *tx)
    .await?;
    let missing = rows
        .into_iter()
        .filter(|(id, ..)| !ids_in_files.contains(id))
        .map(|(id, ty, name, node)| Missing {
            id,
            ty,
            name,
            folder: inside.get(&node).cloned().unwrap_or_default(),
        })
        .collect();

    let errors = items.iter().filter(|i| i.status == "error").count();
    let applied = apply && errors == 0;
    if applied {
        remember(&mut *tx, &touched).await?;
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(Report {
        applied,
        errors,
        items,
        missing,
    })
}

/// Imports one object into `folder`, in the transaction.
#[allow(clippy::too_many_arguments)]
async fn import_object(
    db: &PgPool,
    tx: &mut Transaction<'_, Postgres>,
    who: &Actor,
    folder: Uuid,
    inside: &HashMap<Uuid, String>,
    path: &str,
    text: &str,
    meta: Meta,
) -> AppResult<Item> {
    let mut item = Item::new(path, &meta.ty);
    item.id = Some(meta.id);
    item.name = Some(meta.name.clone());
    let Some(end) = ending(&meta.ty) else {
        return Ok(item.fail(format!("the type “{}” is not imported", meta.ty)));
    };
    if !path.ends_with(end) {
        item.notes
            .push(format!("files of this type usually end with “{end}”"));
    }
    let name = match tree::clean_name(&meta.name) {
        Ok(n) => n,
        Err(e) => return Ok(item.fail(e.to_string())),
    };

    // The content, as it is to be stored.
    let (new_text, new_form) = if meta.ty == "workflow-script" {
        let max = script::max_size(db).await?;
        if text.len() > max {
            return Ok(item.fail(format!("a script can be at most {} KiB", max / 1024)));
        }
        let c = script::check(text.to_string(), max).await?;
        if let Some(p) = c.problems.first() {
            let line = p.line.map(|l| format!("line {l}: ")).unwrap_or_default();
            item.notes.push(format!(
                "{line}{}; a workflow that uses it cannot be published until it is fixed",
                p.message
            ));
        }
        (Some(text.to_string()), None)
    } else if meta.ty == crate::script_test::TYPE {
        let max = script::max_size(db).await?;
        if text.len() > max {
            return Ok(item.fail(format!("a test can be at most {} KiB", max / 1024)));
        }
        (Some(text.to_string()), None)
    } else {
        let v: Value = match serde_json::from_str(text) {
            Ok(v @ Value::Object(_)) => v,
            Ok(_) => return Ok(item.fail("it is not a JSON object")),
            Err(e) => return Ok(item.fail(format!("it is not valid JSON: {e}"))),
        };
        let v = if meta.ty == "workflow-definition" {
            names_to_groups(tx, v, &mut item.notes).await?
        } else {
            v
        };
        if let Err(e) = tree::check_form_definition(&meta.ty, &v) {
            return Ok(item.fail(e.to_string()));
        }
        (None, Some(v))
    };

    let mut acl = None;
    let mut no_policy = None;
    if let Some(p) = &meta.policy {
        acl = policy_by_name(tx, p).await?;
        if acl.is_none() {
            no_policy = Some(p.clone());
        }
    }

    type Old = (
        String,
        String,
        Uuid,
        Option<String>,
        Option<Value>,
        String,
        Option<String>,
    );
    let old: Option<Old> = sqlx::query_as(concat!(
        "select type, name, acl_id, text_content, form_data, ",
        hash!(),
        ", (select hash from definition_sync where object_id = id) from objects where id = $1"
    ))
    .bind(meta.id)
    .fetch_optional(&mut **tx)
    .await?;
    let folder_rights = node_rights(tx, who, folder).await?;

    match old {
        Some((ty, old_name, old_acl, old_text, old_form, hash, synced)) => {
            if ty != meta.ty {
                return Ok(item.fail(format!(
                    "an object with this id is a “{ty}” here, not a “{}”",
                    meta.ty
                )));
            }
            let rights = match object_rights(db, who, meta.id).await {
                Ok(r) => r,
                Err(AppError::NotFound(_)) => {
                    return Ok(item.fail("it exists here, but you may not read it"));
                }
                Err(e) => return Err(e),
            };
            let content_changed = match &new_form {
                Some(f) => old_form.as_ref() != Some(f),
                None => old_text != new_text,
            };
            let renamed = old_name != name;
            let new_acl = acl.filter(|a| *a != old_acl);
            if (content_changed || renamed) && !has(&rights, WRITE) {
                return Ok(item.fail("you may not change it"));
            }
            if new_acl.is_some() && !has(&rights, CHANGE_POLICY) {
                return Ok(item.fail(format!(
                    "it would get the policy “{}”, and you may not change its policy",
                    meta.policy.as_deref().unwrap_or_default()
                )));
            }
            if let Some(to) = new_acl
                && let Some(m) =
                    crate::access::switch_refusal(db, who, old_acl, Some(meta.id), to).await?
            {
                return Ok(item.fail(m));
            }
            if let Some(p) = &no_policy {
                item.notes.push(format!(
                    "there is no single policy “{p}” here, so it keeps its own"
                ));
            }
            item.changed_here = synced.is_some_and(|s| s != hash);
            if content_changed || renamed || new_acl.is_some() {
                item.status = "changed";
                if renamed {
                    item.notes.push(format!("renamed from “{old_name}”"));
                }
                if new_acl.is_some() {
                    item.notes.push(format!(
                        "its policy becomes “{}”",
                        meta.policy.as_deref().unwrap_or_default()
                    ));
                }
                if !content_changed {
                    item.changed_here = false;
                }
                sqlx::query("savepoint import_object")
                    .execute(&mut **tx)
                    .await?;
                let done = sqlx::query(
                    "update objects set name = $2, text_content = coalesce($3, text_content), \
                     form_data = coalesce($4, form_data), acl_id = coalesce($5, acl_id), \
                     updated_at = now() where id = $1",
                )
                .bind(meta.id)
                .bind(&name)
                .bind(&new_text)
                .bind(&new_form)
                .bind(new_acl)
                .execute(&mut **tx)
                .await;
                if let Some(why) = refused(tx, done).await? {
                    return Ok(item.fail(why));
                }
            } else {
                item.changed_here = false;
            }
            // Where it is: here already, moved from elsewhere in the
            // imported folder, or placed here too.
            let leaves: Vec<(Uuid, Uuid)> =
                sqlx::query_as("select id, node_id from leaves where object_id = $1")
                    .bind(meta.id)
                    .fetch_all(&mut **tx)
                    .await?;
            if leaves.iter().any(|(_, n)| *n == folder) {
                return Ok(item);
            }
            if !has(&folder_rights, WRITE) {
                return Ok(item.fail("you may not put things into its folder"));
            }
            if !folder_takes(tx, folder, &meta.ty).await? {
                return Ok(item.fail("its folder does not take objects of this type"));
            }
            match leaves.iter().find(|(_, n)| inside.contains_key(n)) {
                Some((leaf, from)) => {
                    if !has(&node_rights(tx, who, *from).await?, WRITE) {
                        return Ok(item.fail(format!(
                            "it would move from “{}”, and you may not take it out of there",
                            inside[from]
                        )));
                    }
                    sqlx::query("update leaves set node_id = $2 where id = $1")
                        .bind(leaf)
                        .bind(folder)
                        .execute(&mut **tx)
                        .await?;
                    item.notes.push(format!("moved from “{}”", inside[from]));
                }
                None => {
                    sqlx::query(
                        "insert into leaves (node_id, object_id, name, acl_id) \
                         select $1, $2, $3, acl_id from nodes where id = $1",
                    )
                    .bind(folder)
                    .bind(meta.id)
                    .bind(&name)
                    .execute(&mut **tx)
                    .await?;
                    item.notes
                        .push("it is elsewhere too, and now also here".into());
                }
            }
            if item.status == "unchanged" {
                item.status = "changed";
            }
            Ok(item)
        }
        None => {
            if !has(&folder_rights, WRITE) {
                return Ok(item.fail("you may not put things into its folder"));
            }
            if !folder_takes(tx, folder, &meta.ty).await? {
                return Ok(item.fail("its folder does not take objects of this type"));
            }
            if let Some(p) = &no_policy {
                item.notes.push(format!(
                    "there is no single policy “{p}” here, so it gets the policy of its folder"
                ));
            }
            let kind = if new_text.is_some() { "text" } else { "form" };
            let content_type = if kind == "text" {
                "text/plain; charset=utf-8"
            } else {
                "application/json"
            };
            sqlx::query("savepoint import_object")
                .execute(&mut **tx)
                .await?;
            let done = sqlx::query(
                "insert into objects (id, kind, type, name, owner_id, content_type, text_content, \
                 form_data, acl_id) \
                 select $1, $2::object_kind, $3, $4, $5, $6, $7, $8, coalesce($9, acl_id) \
                 from nodes where id = $10",
            )
            .bind(meta.id)
            .bind(kind)
            .bind(&meta.ty)
            .bind(&name)
            .bind(who.user_id)
            .bind(content_type)
            .bind(&new_text)
            .bind(&new_form)
            .bind(acl)
            .bind(folder)
            .execute(&mut **tx)
            .await;
            if let Some(why) = refused(tx, done).await? {
                return Ok(item.fail(why));
            }
            sqlx::query(
                "insert into leaves (node_id, object_id, name, acl_id) \
                 select $1, $2, $3, acl_id from nodes where id = $1",
            )
            .bind(folder)
            .bind(meta.id)
            .bind(&name)
            .execute(&mut **tx)
            .await?;
            item.status = "new";
            Ok(item)
        }
    }
}

/// Ends the savepoint `import_object` after a write. A definition the
/// database refuses (a relation kind: OF012, OF013) is rolled back and fails
/// its item, not the whole import; other errors stay errors.
async fn refused(
    tx: &mut Transaction<'_, Postgres>,
    done: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
) -> AppResult<Option<String>> {
    match done {
        Ok(_) => {
            sqlx::query("release savepoint import_object")
                .execute(&mut **tx)
                .await?;
            Ok(None)
        }
        Err(sqlx::Error::Database(e)) if matches!(e.code().as_deref(), Some("OF012" | "OF013")) => {
            sqlx::query("rollback to savepoint import_object")
                .execute(&mut **tx)
                .await?;
            Ok(Some(e.message().to_string()))
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_become_file_names() {
        assert_eq!(file_name("a/b: c?"), "a_b_ c_");
        assert_eq!(file_name(" ..x.. "), "x");
        assert_eq!(file_name("/"), "_");
        let mut t = HashSet::new();
        assert_eq!(unique(&mut t, "A", ".star"), "A.star");
        assert_eq!(unique(&mut t, "a", ".star"), "a (2).star");
    }

    #[test]
    fn paths_are_cleaned() {
        let f = |p: &str| (p.to_string(), String::new());
        let out = clean_paths(vec![
            f("Top/a.star"),
            f("Top/x/b.star"),
            f("__MACOSX/Top/a.star"),
        ]);
        let out: Vec<String> = out.unwrap().into_iter().map(|(p, _)| p).collect();
        assert_eq!(out, ["a.star", "x/b.star"]);
        assert!(clean_paths(vec![f("a/../../b")]).is_err());
    }
}
