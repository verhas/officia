//! Settings: values the application reads, which administrators and users
//! change on the settings page.
//!
//! Which settings exist is fixed here, in [`SETTINGS`]: each has a key, a
//! type, a default and an explanation, and the application uses every one.
//! Nobody adds a setting by changing data, and scripts read only those marked
//! for them, under `run.config`. The table `settings` holds only what was
//! changed.
//!
//! A *system* setting applies to everyone and only administrators change it.
//! A *personal* setting applies to one user: they set their own value, and an
//! administrator may set the default for everyone who has not.
//!
//! A value can be a list of records, such as the holidays, so what a setting
//! holds is not limited to one number or word.
//!
//! The environment (`src/config.rs`) still decides what must be known before
//! the database is: its address, the server's address, development mode.

use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    access::Actor,
    error::{AppError, AppResult},
};

/// What kind of value a setting, or a field of a list's records, holds.
pub enum Kind {
    Bool,
    Int {
        min: i64,
        max: i64,
        unit: &'static str,
    },
    Text {
        max: usize,
    },
    /// One of the values; each with its label.
    Choice(&'static [(&'static str, &'static str)]),
    /// A date written as YYYY-MM-DD.
    Date,
    /// A time zone name of the IANA database, such as Europe/Budapest, or
    /// empty. The page checks that the browser knows it.
    TimeZone,
    /// A moment, stored in UTC as RFC 3339 (2027-01-31T13:05:00Z). The page
    /// shows and takes it in the user's time zone.
    DateTime,
    /// A list of records with these fields, at most `max` of them.
    List {
        fields: &'static [Field],
        max: usize,
    },
}

/// A field of the records of a list.
pub struct Field {
    pub key: &'static str,
    pub title: &'static str,
    pub kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    System,
    Personal,
}

pub struct Setting {
    pub key: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub scope: Scope,
    pub kind: Kind,
    /// The default, as JSON.
    pub default: &'static str,
    /// Scripts read it under `run.config`.
    pub scripts: bool,
}

pub const IDLE_MINUTES: &str = "login.idle_minutes";
pub const LONGEST_HOURS: &str = "login.longest_hours";
pub const CODE_MINUTES: &str = "login.code_minutes";
pub const PASSWORD_MIN: &str = "login.password_min_length";
pub const REQUIRE_2FA: &str = "login.require_2fa";
pub const MAX_FAILURES: &str = "login.max_failures";
pub const LOCKOUT_MINUTES: &str = "login.lockout_minutes";
pub const ACT_AS: &str = "login.act_as";
pub const SCRIPT_KIB: &str = "scripts.max_kib";
pub const SCRIPT_STEPS: &str = "scripts.max_steps";
pub const SCRIPT_MIB: &str = "scripts.max_memory_mib";
pub const SCRIPT_SECONDS: &str = "scripts.max_seconds";
pub const SCRIPT_DEPTH: &str = "scripts.max_depth";
pub const SCRIPT_LOOKUPS: &str = "scripts.max_lookups";
pub const TESTS_BEFORE_PUBLISH: &str = "scripts.tests_before_publish";
pub const UPLOAD_MIB: &str = "files.max_upload_mib";
pub const IMPORT_MIB: &str = "import.max_mib";
pub const IMPORT_FILES: &str = "import.max_files";
pub const LOG_DAYS: &str = "keep.log_days";
pub const TRASH_DAYS: &str = "keep.trash_days";
pub const INBOX_DAYS: &str = "keep.inbox_days";
pub const HOLIDAYS: &str = "calendar.holidays";
pub const WEEK_START: &str = "calendar.week_start";
pub const COMPANY: &str = "company.name";
pub const MESSAGES: &str = "company.messages";
pub const MCP_ACCESS: &str = "mcp.access";
pub const MCP_IDLE_DAYS: &str = "mcp.token_idle_days";
pub const MCP_LONGEST_DAYS: &str = "mcp.token_longest_days";
pub const MCP_GOD: &str = "mcp.god_mode";
pub const MCP_ACT_AS: &str = "mcp.act_as";
pub const MCP_MINE: &str = "mcp.agent_access";
pub const THEME: &str = "ui.theme";
pub const TIME_ZONE: &str = "ui.time_zone";
pub const DATE_FORMAT: &str = "ui.date_format";
pub const START_PAGE: &str = "ui.start_page";
pub const SUBFOLDERS: &str = "ui.include_subfolders";
pub const SORT_BY: &str = "ui.sort_by";
pub const SORT_ORDER: &str = "ui.sort_order";
pub const OPEN_IN: &str = "ui.open_in";
pub const INBOX_REFRESH: &str = "ui.inbox_refresh_seconds";
pub const LOG_PAGE: &str = "ui.log_page_size";

const ACCESS: &[(&str, &str)] = &[
    ("off", "Off"),
    ("read", "Read only"),
    ("write", "Read and change"),
];

const fn whole(min: i64, max: i64, unit: &'static str) -> Kind {
    Kind::Int { min, max, unit }
}

/// A system-wide setting.
const fn sys(
    key: &'static str,
    title: &'static str,
    description: &'static str,
    kind: Kind,
    default: &'static str,
) -> Setting {
    Setting {
        key,
        title,
        description,
        scope: Scope::System,
        kind,
        default,
        scripts: false,
    }
}

/// A personal setting; its system-wide value is everyone's default.
const fn own(
    key: &'static str,
    title: &'static str,
    description: &'static str,
    kind: Kind,
    default: &'static str,
) -> Setting {
    Setting {
        scope: Scope::Personal,
        ..sys(key, title, description, kind, default)
    }
}

impl Setting {
    /// Scripts read it too.
    const fn for_scripts(self) -> Self {
        Setting {
            scripts: true,
            ..self
        }
    }
}

pub static SETTINGS: &[Setting] = &[
    // ---- logging in
    sys(
        IDLE_MINUTES,
        "Log out after inactivity",
        "A session ends when it has not been used for this long, and the user logs in again.",
        whole(5, 10080, "minutes"),
        "480",
    ),
    sys(
        LONGEST_HOURS,
        "Longest session",
        "A session ends this long after the login even if it is in use.",
        whole(1, 2160, "hours"),
        "168",
    ),
    sys(
        CODE_MINUTES,
        "Time to enter the 2FA code",
        "After the password, how long the login waits for the code from the authenticator app.",
        whole(1, 30, "minutes"),
        "5",
    ),
    sys(
        PASSWORD_MIN,
        "Shortest password",
        "New passwords need at least this many characters. Passwords set before keep working.",
        whole(8, 128, "characters"),
        "8",
    ),
    sys(
        REQUIRE_2FA,
        "Require two-factor authentication",
        "Who must use a code from an authenticator app. Someone who must and has not set it \
         up yet can only reach their account page until they do.",
        Kind::Choice(&[
            ("none", "Nobody: each user decides"),
            ("admins", "Administrators"),
            ("everyone", "Everyone"),
        ]),
        "\"none\"",
    ),
    sys(
        MAX_FAILURES,
        "Lock after wrong passwords",
        "After this many wrong passwords or 2FA codes in a row, logging in with that user name \
         is locked for a while. 0 never locks. Unknown user names are counted alike, so the \
         lock tells nobody which names exist.",
        whole(0, 100, "tries"),
        "10",
    ),
    sys(
        LOCKOUT_MINUTES,
        "Lock time",
        "How long a login stays locked after too many wrong tries.",
        whole(1, 1440, "minutes"),
        "15",
    ),
    sys(
        ACT_AS,
        "Acting as another user",
        "Whether an administrator may act in another user's name, to see what they see. The \
         activity log records both names. In development the tree page offers it at the top.",
        Kind::Choice(&[
            ("off", "Never"),
            ("development", "In development only"),
            ("always", "Always"),
        ]),
        "\"development\"",
    ),
    // ---- scripts
    sys(
        SCRIPT_KIB,
        "Largest workflow script",
        "A workflow script may be at most this big. Scripts are meant to stay small: what needs \
         more belongs in the application. Larger scripts already saved stay, but cannot be \
         published again until they are shorter. 64 KiB is the most the server allows.",
        whole(1, 64, "KiB"),
        "64",
    ),
    sys(
        SCRIPT_STEPS,
        "Steps of a script call",
        "How many loop rounds and function calls one call of a script may make before it is \
         stopped.",
        whole(10_000, 100_000_000, "steps"),
        "1000000",
    ),
    sys(
        SCRIPT_MIB,
        "Memory of a script call",
        "How much memory one call of a script may use.",
        whole(8, 1024, "MiB"),
        "64",
    ),
    sys(
        SCRIPT_SECONDS,
        "Time of a script call",
        "How long one call of a script may run. A step waits for it, so keep it short.",
        whole(1, 60, "seconds"),
        "3",
    ),
    sys(
        SCRIPT_DEPTH,
        "Depth of calls in a script",
        "How deep functions of a script may call each other.",
        whole(20, 1000, "calls"),
        "200",
    ),
    sys(
        SCRIPT_LOOKUPS,
        "Relation lookups of a script",
        "How often one call of a script may look up the relations of an object with \
         related(…). Each lookup reads the database while the step waits.",
        whole(1, 1000, "lookups"),
        "50",
    ),
    sys(
        TESTS_BEFORE_PUBLISH,
        "Tests before publishing",
        "Publishing a workflow runs the workflow tests that call its scripts. Off: it does \
         not. Warn: it publishes, and says which tests do not pass. Require: it publishes \
         only when none fails or is broken; skipped tests and those to do do not count.",
        Kind::Choice(&[
            ("off", "Off"),
            ("warn", "Warn"),
            ("require", "Require them to pass"),
        ]),
        "\"warn\"",
    ),
    // ---- files and import
    sys(
        UPLOAD_MIB,
        "Largest upload",
        "How much can be uploaded at once into a folder. The server never takes more than \
         1024 MiB.",
        whole(1, 1024, "MiB"),
        "100",
    ),
    sys(
        IMPORT_MIB,
        "Largest import",
        "How big the files of one import of definitions may be together.",
        whole(1, 1024, "MiB"),
        "32",
    ),
    sys(
        IMPORT_FILES,
        "Most files in an import",
        "How many files one import of definitions may have.",
        whole(100, 100_000, "files"),
        "5000",
    ),
    // ---- keeping
    sys(
        LOG_DAYS,
        "Keep the activity log",
        "Entries of the activity log older than this are deleted, once an hour. 0 keeps them \
         for ever.",
        whole(0, 36500, "days"),
        "0",
    ),
    sys(
        TRASH_DAYS,
        "Keep the Trash",
        "What has been in the Trash longer than this is deleted for good, once an hour, with \
         its history. 0 keeps it for ever. Something that is still needed stays: a run's main \
         form while the run exists, a policy or form something still uses.",
        whole(0, 36500, "days"),
        "0",
    ),
    sys(
        INBOX_DAYS,
        "Keep inbox notices",
        "Inbox notices older than this are removed, once an hour; a hand over still waiting \
         stays. 0 keeps them until their user dismisses them.",
        whole(0, 36500, "days"),
        "0",
    ),
    // ---- the company and its calendar
    sys(
        COMPANY,
        "Company name",
        "Shown at the top of every page and in the browser's tab. Empty: Officia.",
        Kind::Text { max: 100 },
        "\"\"",
    ),
    sys(
        MESSAGES,
        "Messages",
        "Messages everyone sees at the top of every page between their start and end, such as \
         planned maintenance. Each user can close a message for themselves.",
        Kind::List {
            fields: &[
                Field {
                    key: "start",
                    title: "From",
                    kind: Kind::DateTime,
                },
                Field {
                    key: "end",
                    title: "Until",
                    kind: Kind::DateTime,
                },
                Field {
                    key: "text",
                    title: "Message",
                    kind: Kind::Text { max: 500 },
                },
            ],
            max: 50,
        },
        "[]",
    ),
    sys(
        HOLIDAYS,
        "Public holidays",
        "Days off besides the weekends. Workflow scripts read them as \
         run.config[\"calendar.holidays\"]; the leave request does not count them as working \
         days.",
        Kind::List {
            fields: &[
                Field {
                    key: "date",
                    title: "Date",
                    kind: Kind::Date,
                },
                Field {
                    key: "name",
                    title: "Name",
                    kind: Kind::Text { max: 100 },
                },
            ],
            max: 400,
        },
        "[]",
    )
    .for_scripts(),
    sys(
        WEEK_START,
        "First day of the week",
        "For scripts that count in weeks, as run.config[\"calendar.week_start\"].",
        Kind::Choice(&[
            ("monday", "Monday"),
            ("sunday", "Sunday"),
            ("saturday", "Saturday"),
        ]),
        "\"monday\"",
    )
    .for_scripts(),
    // ---- AI agents
    sys(
        MCP_ACCESS,
        "AI agents (MCP)",
        "What AI agents connected over MCP may do, at most, for anyone: nothing, only read what \
         their user may read, or also change it as their user may. Each user can narrow it for \
         their own agents.",
        Kind::Choice(ACCESS),
        "\"off\"",
    ),
    sys(
        MCP_IDLE_DAYS,
        "Agent login unused",
        "An AI agent's login ends when it has not been used for this long; its user then \
         approves it again.",
        whole(1, 365, "days"),
        "30",
    ),
    sys(
        MCP_LONGEST_DAYS,
        "Agent login at most",
        "An AI agent's login ends this long after its user approved it, used or not. For the \
         MCP server to come.",
        whole(1, 3650, "days"),
        "90",
    ),
    sys(
        MCP_GOD,
        "Agents in god mode",
        "Whether an AI agent of an administrator may use god mode, past every access policy. \
        ",
        Kind::Bool,
        "false",
    ),
    sys(
        MCP_ACT_AS,
        "Agents acting as another user",
        "Whether an AI agent of an administrator may act in another user's name, where people \
         may (login.act_as).",
        Kind::Bool,
        "false",
    ),
    own(
        MCP_MINE,
        "My AI agents (MCP)",
        "What AI agents acting for you may do. The system-wide setting mcp.access is the most \
         they can, whatever is chosen here.",
        Kind::Choice(ACCESS),
        "\"read\"",
    ),
    // ---- the pages
    own(
        THEME,
        "Colours",
        "Light or dark pages, or as the computer is set.",
        Kind::Choice(&[
            ("auto", "As the system"),
            ("light", "Light"),
            ("dark", "Dark"),
        ]),
        "\"auto\"",
    ),
    own(
        TIME_ZONE,
        "Time zone",
        "The time zone times are shown in, such as Europe/Budapest. Empty: the computer's. \
         Scripts read the system-wide value as run.config[\"ui.time_zone\"].",
        Kind::TimeZone,
        "\"\"",
    )
    .for_scripts(),
    own(
        DATE_FORMAT,
        "Date format",
        "How dates and times are written on the pages.",
        Kind::Choice(&[
            ("browser", "As the browser's language"),
            ("iso", "2027-01-31 14:05"),
            ("european", "31.01.2027 14:05"),
            ("british", "31/01/2027 14:05"),
            ("american", "01/31/2027 2:05 PM"),
        ]),
        "\"browser\"",
    ),
    own(
        START_PAGE,
        "After logging in",
        "The page that opens after the login, unless the login was asked for by a page.",
        Kind::Choice(&[
            ("trees", "The first tree"),
            ("last", "The folder I was in last"),
            ("inbox", "The inbox"),
        ]),
        "\"trees\"",
    ),
    own(
        SUBFOLDERS,
        "Include subfolders",
        "Whether a folder lists what is in its subfolders too, when the tree page opens.",
        Kind::Bool,
        "false",
    ),
    own(
        SORT_BY,
        "Sort folders by",
        "The column a folder's list is sorted by when the tree page opens.",
        Kind::Choice(&[
            ("name", "Name"),
            ("type", "Type"),
            ("size", "Size"),
            ("modified", "Modified"),
            ("policy", "Access policy"),
            ("owner", "Owner"),
        ]),
        "\"name\"",
    ),
    own(
        SORT_ORDER,
        "Sort order",
        "Ascending or descending, with the column above.",
        Kind::Choice(&[("asc", "Ascending"), ("desc", "Descending")]),
        "\"asc\"",
    ),
    own(
        OPEN_IN,
        "Open in",
        "Where editors, workflow runs and files open from the tree page.",
        Kind::Choice(&[("new", "A new tab"), ("same", "The same tab")]),
        "\"new\"",
    ),
    own(
        INBOX_REFRESH,
        "Inbox refresh",
        "How often the tree page looks for new entries in the inbox, such as offers to a group \
         that someone else took.",
        whole(5, 3600, "seconds"),
        "20",
    ),
    own(
        LOG_PAGE,
        "Activity log page",
        "How many entries of the activity log load at once (administrators).",
        whole(10, 1000, "entries"),
        "100",
    ),
];

pub fn find(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.key == key)
}

fn known(key: &str) -> AppResult<&'static Setting> {
    find(key).ok_or_else(|| AppError::NotFound(format!("there is no setting {key}")))
}

fn default_of(s: &Setting) -> Value {
    serde_json::from_str(s.default).expect("the default of a setting is JSON")
}

/// The kind as the settings page reads it.
fn describe(k: &Kind) -> Value {
    match k {
        Kind::Bool => json!({"type": "bool"}),
        Kind::DateTime => json!({"type": "datetime"}),
        Kind::TimeZone => json!({"type": "timezone"}),
        Kind::Int { min, max, unit } => {
            json!({"type": "int", "min": min, "max": max, "unit": unit})
        }
        Kind::Text { max } => json!({"type": "text", "max": max}),
        Kind::Choice(c) => json!({
            "type": "choice",
            "options": c.iter().map(|(v, l)| json!({"value": v, "label": l})).collect::<Vec<_>>()
        }),
        Kind::Date => json!({"type": "date"}),
        Kind::List { fields, max } => json!({
            "type": "list",
            "max": max,
            "fields": fields.iter().map(|f| json!({"key": f.key, "title": f.title, "kind": describe(&f.kind)})).collect::<Vec<_>>()
        }),
    }
}

fn is_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return false;
    }
    let num = |r: std::ops::Range<usize>| s[r].parse::<u32>().ok();
    let (Some(y), Some(m), Some(d)) = (num(0..4), num(5..7), num(8..10)) else {
        return false;
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&d)
}

/// The value checked against its kind, and tidied: texts trimmed, records
/// without unknown fields. The error says what is wrong.
fn check(k: &Kind, v: &Value) -> Result<Value, String> {
    match (k, v) {
        (Kind::TimeZone, Value::String(s)) => {
            let t = s.trim();
            let ok = t.is_empty()
                || (t.len() <= 64
                    && t.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                    && t.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c)));
            if ok {
                Ok(json!(t))
            } else {
                Err("must be a time zone such as Europe/Budapest, or empty".into())
            }
        }
        (Kind::TimeZone, _) => Err("must be a time zone such as Europe/Budapest".into()),
        (Kind::Bool, Value::Bool(_)) => Ok(v.clone()),
        (Kind::Bool, _) => Err("must be true or false".into()),
        (Kind::DateTime, Value::String(s)) => {
            use time::format_description::well_known::Rfc3339;
            time::OffsetDateTime::parse(s.trim(), &Rfc3339)
                .ok()
                .and_then(|t| t.to_offset(time::UtcOffset::UTC).format(&Rfc3339).ok())
                .map(Value::String)
                .ok_or_else(|| "must be a moment such as 2027-01-31T13:05:00Z".into())
        }
        (Kind::DateTime, _) => Err("must be a moment such as 2027-01-31T13:05:00Z".into()),
        (Kind::Int { min, max, unit }, v) => match v.as_i64() {
            Some(n) if (*min..=*max).contains(&n) => Ok(json!(n)),
            Some(_) => Err(format!("must be from {min} to {max} {unit}")),
            None => Err("must be a whole number".into()),
        },
        (Kind::Text { max }, Value::String(s)) => {
            let t = s.trim();
            if t.chars().count() > *max {
                Err(format!("may be at most {max} characters"))
            } else {
                Ok(json!(t))
            }
        }
        (Kind::Text { .. }, _) => Err("must be a text".into()),
        (Kind::Choice(c), Value::String(s)) if c.iter().any(|(x, _)| x == s) => Ok(v.clone()),
        (Kind::Choice(c), _) => Err(format!(
            "must be one of {}",
            c.iter().map(|(x, _)| *x).collect::<Vec<_>>().join(", ")
        )),
        (Kind::Date, Value::String(s)) if is_date(s.trim()) => Ok(json!(s.trim())),
        (Kind::Date, _) => Err("must be a date written as YYYY-MM-DD".into()),
        (Kind::List { fields, max }, Value::Array(rows)) => {
            if rows.len() > *max {
                return Err(format!("may have at most {max} rows"));
            }
            let mut out = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                let Value::Object(o) = row else {
                    return Err(format!("row {}: must be a record", i + 1));
                };
                let mut rec = Map::new();
                for f in fields.iter() {
                    let v = o.get(f.key).unwrap_or(&Value::Null);
                    let v = check(&f.kind, v)
                        .map_err(|e| format!("row {}, {}: {e}", i + 1, f.title))?;
                    rec.insert(f.key.into(), v);
                }
                if let Some(k) = o
                    .keys()
                    .find(|k| !fields.iter().any(|f| f.key == k.as_str()))
                {
                    return Err(format!("row {}: there is no field {k}", i + 1));
                }
                out.push(Value::Object(rec));
            }
            Ok(Value::Array(out))
        }
        (Kind::List { .. }, _) => Err("must be a list".into()),
    }
}

/// The stored values of these keys for a user (None: system-wide).
async fn stored(
    db: &PgPool,
    keys: &[&str],
    user: Option<Uuid>,
) -> AppResult<std::collections::HashMap<String, Value>> {
    let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "select key, value from settings where key = any($1) and user_id is not distinct from $2",
    )
    .bind(&keys)
    .bind(user)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

/// A stored value that no longer fits its kind, as after an upgrade that
/// narrowed it, counts as not set.
fn usable(s: &Setting, v: Option<&Value>) -> Option<Value> {
    v.and_then(|v| check(&s.kind, v).ok())
}

/// The system-wide values of these settings, defaults where not set.
pub async fn system(db: &PgPool, keys: &[&str]) -> AppResult<Vec<Value>> {
    let got = stored(db, keys, None).await?;
    keys.iter()
        .map(|k| {
            let s = known(k)?;
            Ok(usable(s, got.get(*k)).unwrap_or_else(|| default_of(s)))
        })
        .collect()
}

/// A whole-number setting, system-wide.
pub async fn int(db: &PgPool, key: &str) -> AppResult<i64> {
    Ok(system(db, &[key]).await?[0].as_i64().unwrap_or_default())
}

/// The value of a setting for a user: their own for a personal setting, else
/// the system-wide value, else the default.
pub async fn for_user(db: &PgPool, user: Option<Uuid>, key: &str) -> AppResult<Value> {
    let s = known(key)?;
    if s.scope == Scope::Personal && user.is_some() {
        let mine = stored(db, &[key], user).await?;
        if let Some(v) = usable(s, mine.get(key)) {
            return Ok(v);
        }
    }
    Ok(system(db, &[key]).await?.remove(0))
}

/// `run.config` as a new installation has it: what tests give scripts.
pub fn script_defaults() -> Value {
    Value::Object(
        SETTINGS
            .iter()
            .filter(|s| s.scripts)
            .map(|s| {
                let v = serde_json::from_str(s.default).unwrap_or(Value::Null);
                (s.key.to_string(), v)
            })
            .collect(),
    )
}

/// What scripts see as `run.config`.
pub async fn for_scripts(db: &PgPool) -> AppResult<Value> {
    let keys: Vec<&str> = SETTINGS
        .iter()
        .filter(|s| s.scripts)
        .map(|s| s.key)
        .collect();
    let values = system(db, &keys).await?;
    Ok(Value::Object(
        keys.into_iter().map(String::from).zip(values).collect(),
    ))
}

/// What the pages apply for the actor: their `ui.*` settings without the
/// prefix, the company's name, and the messages showing now.
pub async fn ui(db: &PgPool, who: &Actor) -> AppResult<Value> {
    let mut out = Map::new();
    for s in SETTINGS.iter().filter(|s| s.key.starts_with("ui.")) {
        out.insert(
            s.key["ui.".len()..].to_string(),
            for_user(db, who.user_id, s.key).await?,
        );
    }
    let v = system(db, &[COMPANY, MESSAGES]).await?;
    out.insert("company".into(), v[0].clone());
    let now = time::OffsetDateTime::now_utc();
    let parse = |x: &Value| {
        x.as_str().and_then(|s| {
            time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339).ok()
        })
    };
    let showing: Vec<Value> = v[1]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            parse(&m["start"]).is_some_and(|s| s <= now)
                && parse(&m["end"]).is_some_and(|e| now < e)
        })
        .cloned()
        .collect();
    out.insert("messages".into(), Value::Array(showing));
    Ok(Value::Object(out))
}

/// A setting as the settings page shows it.
#[derive(Debug, Serialize)]
pub struct Item {
    pub key: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// "system" or "personal".
    pub scope: &'static str,
    pub kind: Value,
    /// The application's default.
    pub default: Value,
    /// The system-wide value, if an administrator set one. Shown to
    /// administrators only.
    pub system: Option<Value>,
    /// The user's own value of a personal setting, if they set one.
    pub mine: Option<Value>,
    /// What applies now: to everyone, or for a personal setting to the user.
    pub value: Value,
    pub scripts: bool,
}

/// The settings the actor may see: administrators all, others the personal
/// ones.
pub async fn list(db: &PgPool, who: &Actor) -> AppResult<Vec<Item>> {
    let admin = who.is_admin();
    let keys: Vec<&str> = SETTINGS.iter().map(|s| s.key).collect();
    let sys = stored(db, &keys, None).await?;
    let mine = match who.user_id {
        Some(u) => stored(db, &keys, Some(u)).await?,
        None => Default::default(),
    };
    Ok(SETTINGS
        .iter()
        .filter(|s| admin || s.scope == Scope::Personal)
        .map(|s| {
            let system = usable(s, sys.get(s.key));
            let own = usable(s, mine.get(s.key)).filter(|_| s.scope == Scope::Personal);
            let value = own
                .clone()
                .or_else(|| system.clone())
                .unwrap_or_else(|| default_of(s));
            Item {
                key: s.key,
                title: s.title,
                description: s.description,
                scope: match s.scope {
                    Scope::System => "system",
                    Scope::Personal => "personal",
                },
                kind: describe(&s.kind),
                // Users see as the default what they get without a value of
                // their own.
                default: if admin {
                    default_of(s)
                } else {
                    system.clone().unwrap_or_else(|| default_of(s))
                },
                system: system.filter(|_| admin),
                mine: own,
                value,
                scripts: s.scripts,
            }
        })
        .collect())
}

/// Where a value is set: for everyone, or for the actor alone.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    System,
    Mine,
}

fn may_set(who: &Actor, s: &Setting, level: Level) -> AppResult<Option<Uuid>> {
    match level {
        Level::System if who.is_admin() => Ok(None),
        Level::System => Err(AppError::Forbidden(
            "only administrators change system-wide settings".into(),
        )),
        Level::Mine if s.scope == Scope::System => Err(AppError::BadRequest(format!(
            "{} applies to everyone; it has no personal value",
            s.key
        ))),
        Level::Mine => who
            .user_id
            .map(Some)
            .ok_or_else(|| AppError::BadRequest("only a user has personal settings".into())),
    }
}

/// Sets a value, after checking it against the setting's kind.
pub async fn set(
    db: &PgPool,
    who: &Actor,
    key: &str,
    level: Level,
    value: &Value,
) -> AppResult<()> {
    let s = known(key)?;
    let user = may_set(who, s, level)?;
    let v = check(&s.kind, value).map_err(|e| AppError::BadRequest(format!("{key} {e}")))?;
    sqlx::query(
        "insert into settings (key, user_id, value, updated_by) values ($1, $2, $3, $4) \
         on conflict (key, user_id) do update \
         set value = excluded.value, updated_at = now(), updated_by = excluded.updated_by",
    )
    .bind(key)
    .bind(user)
    .bind(&v)
    .bind(who.user_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Removes a value: the default, or the system-wide value, applies again.
pub async fn reset(db: &PgPool, who: &Actor, key: &str, level: Level) -> AppResult<()> {
    let s = known(key)?;
    let user = may_set(who, s, level)?;
    sqlx::query("delete from settings where key = $1 and user_id is not distinct from $2")
        .bind(key)
        .bind(user)
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_fit_their_kinds_and_keys_are_unique() {
        let mut keys = std::collections::HashSet::new();
        for s in SETTINGS {
            assert!(keys.insert(s.key), "{} twice", s.key);
            check(&s.kind, &default_of(s)).unwrap_or_else(|e| panic!("{}: {e}", s.key));
        }
    }

    #[test]
    fn values_are_checked() {
        let int = Kind::Int {
            min: 1,
            max: 10,
            unit: "x",
        };
        assert!(check(&int, &json!(0)).is_err());
        assert!(check(&int, &json!("5")).is_err());
        assert_eq!(check(&int, &json!(5)).unwrap(), json!(5));
        assert!(is_date("2028-02-29") && !is_date("2027-02-29") && !is_date("2027-13-01"));
        let h = &find(HOLIDAYS).unwrap().kind;
        assert_eq!(
            check(h, &json!([{"date": "2027-01-01", "name": " New Year "}])).unwrap(),
            json!([{"date": "2027-01-01", "name": "New Year"}])
        );
        let e = check(
            h,
            &json!([{"date": "2027-01-01", "name": "a"}, {"date": "1 May"}]),
        )
        .unwrap_err();
        assert_eq!(e, "row 2, Date: must be a date written as YYYY-MM-DD");
        assert!(check(h, &json!([{"date": "2027-01-01", "name": "a", "x": 1}])).is_err());
    }

    #[sqlx::test]
    async fn who_sets_what(db: PgPool) {
        crate::dev::ensure_admin(&db).await.unwrap();
        crate::dev::ensure_demo_users(&db).await.unwrap();
        let user = |n: &'static str| {
            let db = db.clone();
            async move {
                let id: Uuid = sqlx::query_scalar("select id from users where username = $1")
                    .bind(n)
                    .fetch_one(&db)
                    .await
                    .unwrap();
                Actor::user(&db, id).await.unwrap()
            }
        };
        let (admin, mia) = (user("admin").await, user("mia").await);
        // Users see and set only personal settings.
        let seen = list(&db, &mia).await.unwrap();
        assert!(seen.iter().all(|i| i.scope == "personal"));
        assert!(matches!(
            set(&db, &mia, IDLE_MINUTES, Level::System, &json!(60)).await,
            Err(AppError::Forbidden(_))
        ));
        assert!(matches!(
            set(&db, &admin, IDLE_MINUTES, Level::Mine, &json!(60)).await,
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            set(&db, &admin, "no.such", Level::System, &json!(1)).await,
            Err(AppError::NotFound(_))
        ));
        assert!(
            set(&db, &admin, IDLE_MINUTES, Level::System, &json!(1))
                .await
                .is_err()
        );
        set(&db, &admin, IDLE_MINUTES, Level::System, &json!(60))
            .await
            .unwrap();
        assert_eq!(int(&db, IDLE_MINUTES).await.unwrap(), 60);
        // A personal setting: the administrator's default, then the user's own.
        set(&db, &admin, THEME, Level::System, &json!("dark"))
            .await
            .unwrap();
        assert_eq!(
            for_user(&db, mia.user_id, THEME).await.unwrap(),
            json!("dark")
        );
        set(&db, &mia, THEME, Level::Mine, &json!("light"))
            .await
            .unwrap();
        assert_eq!(
            for_user(&db, mia.user_id, THEME).await.unwrap(),
            json!("light")
        );
        assert_eq!(
            for_user(&db, admin.user_id, THEME).await.unwrap(),
            json!("dark")
        );
        let t = list(&db, &mia)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.key == THEME)
            .unwrap();
        assert_eq!(
            (t.default, t.mine, t.system),
            (json!("dark"), Some(json!("light")), None)
        );
        reset(&db, &mia, THEME, Level::Mine).await.unwrap();
        assert_eq!(
            for_user(&db, mia.user_id, THEME).await.unwrap(),
            json!("dark")
        );
        // Scripts see what is marked for them, and nothing else.
        set(
            &db,
            &admin,
            HOLIDAYS,
            Level::System,
            &json!([{"date": "2027-12-25", "name": "Christmas"}]),
        )
        .await
        .unwrap();
        assert_eq!(
            for_scripts(&db).await.unwrap(),
            json!({
                "calendar.holidays": [{"date": "2027-12-25", "name": "Christmas"}],
                "calendar.week_start": "monday",
                "ui.time_zone": "",
            })
        );
    }
}
