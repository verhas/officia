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
pub const SCRIPT_KIB: &str = "scripts.max_kib";
pub const HOLIDAYS: &str = "calendar.holidays";
pub const MCP_ACCESS: &str = "mcp.access";
pub const MCP_MINE: &str = "mcp.agent_access";
pub const THEME: &str = "ui.theme";
pub const INBOX_REFRESH: &str = "ui.inbox_refresh_seconds";

const ACCESS: &[(&str, &str)] = &[
    ("off", "Off"),
    ("read", "Read only"),
    ("write", "Read and change"),
];

pub static SETTINGS: &[Setting] = &[
    Setting {
        key: IDLE_MINUTES,
        title: "Log out after inactivity",
        description: "A session ends when it has not been used for this long, and \
            the user logs in again.",
        scope: Scope::System,
        kind: Kind::Int {
            min: 5,
            max: 10080,
            unit: "minutes",
        },
        default: "480",
        scripts: false,
    },
    Setting {
        key: LONGEST_HOURS,
        title: "Longest session",
        description: "A session ends this long after the login even if it is in use.",
        scope: Scope::System,
        kind: Kind::Int {
            min: 1,
            max: 2160,
            unit: "hours",
        },
        default: "168",
        scripts: false,
    },
    Setting {
        key: CODE_MINUTES,
        title: "Time to enter the 2FA code",
        description: "After the password, how long the login waits for the code \
            from the authenticator app.",
        scope: Scope::System,
        kind: Kind::Int {
            min: 1,
            max: 30,
            unit: "minutes",
        },
        default: "5",
        scripts: false,
    },
    Setting {
        key: PASSWORD_MIN,
        title: "Shortest password",
        description: "New passwords need at least this many characters. Passwords \
            set before keep working.",
        scope: Scope::System,
        kind: Kind::Int {
            min: 8,
            max: 128,
            unit: "characters",
        },
        default: "8",
        scripts: false,
    },
    Setting {
        key: SCRIPT_KIB,
        title: "Largest workflow script",
        description: "A workflow script may be at most this big. Scripts are meant to \
            stay small: what needs more belongs in the application. Larger scripts \
            already saved stay, but cannot be published again until they are \
            shorter. 64 KiB is the most the server allows.",
        scope: Scope::System,
        kind: Kind::Int {
            min: 1,
            max: 64,
            unit: "KiB",
        },
        default: "64",
        scripts: false,
    },
    Setting {
        key: HOLIDAYS,
        title: "Public holidays",
        description: "Days off besides the weekends. Workflow scripts read them as \
            run.config[\"calendar.holidays\"]; the leave request does not count them \
            as working days.",
        scope: Scope::System,
        kind: Kind::List {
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
        default: "[]",
        scripts: true,
    },
    Setting {
        key: MCP_ACCESS,
        title: "AI agents (MCP)",
        description: "What AI agents connected over MCP may do, at most, for anyone: \
            nothing, only read what their user may read, or also change it as \
            their user may. Each user can narrow it for their own agents. The MCP \
            server is not built yet; it will follow this.",
        scope: Scope::System,
        kind: Kind::Choice(ACCESS),
        default: "\"off\"",
        scripts: false,
    },
    Setting {
        key: MCP_MINE,
        title: "My AI agents (MCP)",
        description: "What AI agents acting for you may do. The system-wide \
            setting mcp.access is the most they can, whatever is chosen here.",
        scope: Scope::Personal,
        kind: Kind::Choice(ACCESS),
        default: "\"read\"",
        scripts: false,
    },
    Setting {
        key: THEME,
        title: "Colours",
        description: "Light or dark pages, or as the computer is set.",
        scope: Scope::Personal,
        kind: Kind::Choice(&[
            ("auto", "As the system"),
            ("light", "Light"),
            ("dark", "Dark"),
        ]),
        default: "\"auto\"",
        scripts: false,
    },
    Setting {
        key: INBOX_REFRESH,
        title: "Inbox refresh",
        description: "How often the tree page looks for new entries in the inbox, \
            such as offers to a group that someone else took.",
        scope: Scope::Personal,
        kind: Kind::Int {
            min: 5,
            max: 3600,
            unit: "seconds",
        },
        default: "20",
        scripts: false,
    },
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

/// The personal settings the pages apply, for the actor.
pub async fn ui(db: &PgPool, who: &Actor) -> AppResult<Value> {
    Ok(json!({
        "theme": for_user(db, who.user_id, THEME).await?,
        "inbox_refresh_seconds": for_user(db, who.user_id, INBOX_REFRESH).await?,
    }))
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
        // Scripts see the holidays, and nothing else.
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
            json!({"calendar.holidays": [{"date": "2027-12-25", "name": "Christmas"}]})
        );
    }
}
