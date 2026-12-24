//! Logging in: a password, then a code from an authenticator app when the
//! user has set one up (TOTP, RFC 6238), and a session cookie.
//!
//! The cookie holds a random token; the database keeps only its SHA-256.
//! A session lasts while it is used: it ends after a while without a
//! request, and some time after the login in any case. Between the password
//! and the code a session is not yet verified and only lets the code be
//! entered, for a few minutes. The settings `login.*` say how long each is.

use anyhow::anyhow;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::{
    extract::{FromRequestParts, Request, State},
    http::{HeaderMap, header, request::Parts},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    AppState,
    access::{self, ADMINISTRATORS},
    error::{AppError, AppResult},
};

/// The name of the session cookie.
pub const COOKIE: &str = "officia_session";
/// How long sessions last, as SQL intervals: without a request, at most,
/// and for entering the code.
async fn lifetimes(db: &PgPool) -> AppResult<(String, String, String)> {
    use crate::settings::{CODE_MINUTES, IDLE_MINUTES, LONGEST_HOURS};
    let v = crate::settings::system(db, &[IDLE_MINUTES, LONGEST_HOURS, CODE_MINUTES]).await?;
    let n = |i: usize| v[i].as_i64().unwrap_or(1);
    Ok((
        format!("{} minutes", n(0)),
        format!("{} hours", n(1)),
        format!("{} minutes", n(2)),
    ))
}

/// Refuses a new password shorter than the setting `login.password_min_length`.
pub async fn long_enough(db: &PgPool, password: &str) -> AppResult<()> {
    let min = crate::settings::int(db, crate::settings::PASSWORD_MIN).await?;
    if (password.chars().count() as i64) < min {
        return Err(AppError::BadRequest(format!(
            "a password needs at least {min} characters"
        )));
    }
    Ok(())
}
/// The issuer an authenticator app shows next to the user name.
const ISSUER: &str = "Officia";
/// Seconds in one TOTP step.
const STEP: i64 = 30;

/// The logged-in user, as the session says. The middleware [`require`] puts
/// it into every request of the data API.
#[derive(Clone, Debug)]
pub struct Login {
    pub id: Uuid,
    pub name: String,
}

impl FromRequestParts<AppState> for Login {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _: &AppState) -> AppResult<Self> {
        parts
            .extensions
            .get::<Login>()
            .cloned()
            .ok_or_else(|| AppError::Unauthorized("please log in".into()))
    }
}

/// The session token in the request's cookies.
pub fn token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
}

pub fn hash_token(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn random(n: usize) -> AppResult<Vec<u8>> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| AppError::Internal(anyhow!("no random source: {e}")))?;
    Ok(b)
}

/// The `Set-Cookie` value that holds a session, or that ends it when
/// `token` is empty. HttpOnly, so scripts cannot read it; SameSite=Strict, so
/// other sites cannot send requests with it; Secure except in development,
/// which runs on plain HTTP.
pub fn cookie(token: &str, secure: bool) -> String {
    let end = if token.is_empty() { "; Max-Age=0" } else { "" };
    let sec = if secure { "; Secure" } else { "" };
    format!("{COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict{sec}{end}")
}

/// Hashes a new password; a password needs at least 8 characters.
pub fn hash_password(password: &str) -> AppResult<String> {
    if password.chars().count() < 8 {
        return Err(AppError::BadRequest(
            "a password needs at least 8 characters".into(),
        ));
    }
    Ok(Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| AppError::Internal(anyhow!("cannot hash password: {e}")))?
        .to_string())
}

/// Whether `password` matches a stored hash. Slow on purpose, so it runs
/// off the request threads.
async fn password_ok(stored: String, password: String) -> AppResult<bool> {
    tokio::task::spawn_blocking(move || {
        PasswordHash::new(&stored)
            .map(|h| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &h)
                    .is_ok()
            })
            .unwrap_or(false)
    })
    .await
    .map_err(|e| AppError::Internal(anyhow!("password check failed: {e}")))
}

/// The user's id when the password is theirs. An unknown user costs the
/// same time as a wrong password, so the answer does not tell which it was.
async fn check_password(db: &PgPool, username: &str, password: &str) -> AppResult<Option<Uuid>> {
    let row: Option<(Uuid, String)> =
        sqlx::query_as("select id, password_hash from users where username = $1")
            .bind(username.trim())
            .fetch_optional(db)
            .await?;
    let (id, stored) = match row {
        Some(r) => (Some(r.0), r.1),
        None => (None, dummy_hash()),
    };
    Ok(match password_ok(stored, password.to_string()).await? {
        true => id,
        false => None,
    })
}

/// A hash no password matches, to spend the time of a real check.
fn dummy_hash() -> String {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| {
        Argon2::default()
            .hash_password(b"no user has this password")
            .map(|h| h.to_string())
            .unwrap_or_default()
    })
    .clone()
}

/// What a login attempt leads to.
#[derive(Debug, Serialize)]
pub struct Started {
    /// The session token, for the cookie.
    #[serde(skip)]
    pub token: String,
    /// The user must enter a code from their authenticator next.
    pub need_code: bool,
}

// ---------- locking after wrong tries ----------

fn lock_key(username: &str) -> String {
    username.trim().to_lowercase()
}

fn locked_error(minutes: i64) -> AppError {
    AppError::Unauthorized(format!(
        "too many wrong tries: logging in with this user name is locked for {} more minute{}",
        minutes.max(1),
        if minutes > 1 { "s" } else { "" }
    ))
}

/// The minutes a login with this user name is still locked for, if it is.
async fn locked_for(db: &PgPool, username: &str) -> AppResult<Option<i64>> {
    let secs: Option<f64> = sqlx::query_scalar(
        "select extract(epoch from locked_until - now())::float8 from login_failures \
         where username = $1 and locked_until > now()",
    )
    .bind(lock_key(username))
    .fetch_optional(db)
    .await?;
    Ok(secs.map(|s| (s / 60.0).ceil() as i64))
}

/// Counts a wrong password or code. Returns the lock it caused, in minutes.
/// Tries further back than the lock time do not count.
async fn count_failure(db: &PgPool, username: &str) -> AppResult<Option<i64>> {
    use crate::settings::{LOCKOUT_MINUTES, MAX_FAILURES};
    let v = crate::settings::system(db, &[MAX_FAILURES, LOCKOUT_MINUTES]).await?;
    let (max, minutes) = (v[0].as_i64().unwrap_or(0), v[1].as_i64().unwrap_or(15));
    if max == 0 {
        return Ok(None);
    }
    let window = format!("{minutes} minutes");
    let n: i32 = sqlx::query_scalar(
        "insert into login_failures (username, failures) values ($1, 1) \
         on conflict (username) do update set \
           failures = case when login_failures.last_at < now() - $2::interval then 1 \
                      else login_failures.failures + 1 end, \
           last_at = now() \
         returning failures",
    )
    .bind(lock_key(username))
    .bind(&window)
    .fetch_one(db)
    .await?;
    if i64::from(n) < max {
        return Ok(None);
    }
    sqlx::query(
        "update login_failures set failures = 0, locked_until = now() + $2::interval \
         where username = $1",
    )
    .bind(lock_key(username))
    .bind(&window)
    .execute(db)
    .await?;
    log_event(db, username, "login locked", 401).await;
    Ok(Some(minutes))
}

async fn clear_failures(db: &PgPool, username: &str) -> AppResult<()> {
    sqlx::query("delete from login_failures where username = $1")
        .bind(lock_key(username))
        .execute(db)
        .await?;
    Ok(())
}

/// Checks the user name and password and starts a session: a verified one,
/// or, for a user with 2FA, one that waits for the code. Too many wrong
/// tries lock the user name for a while (settings `login.max_failures`,
/// `login.lockout_minutes`).
pub async fn login(db: &PgPool, username: &str, password: &str) -> AppResult<Started> {
    if let Some(m) = locked_for(db, username).await? {
        return Err(locked_error(m));
    }
    let Some(id) = check_password(db, username, password).await? else {
        if let Some(m) = count_failure(db, username).await? {
            return Err(locked_error(m));
        }
        return Err(AppError::Unauthorized(
            "the user name or the password is wrong".into(),
        ));
    };
    let has_2fa: bool =
        sqlx::query_scalar("select totp_secret is not null from users where id = $1")
            .bind(id)
            .fetch_one(db)
            .await?;
    if !has_2fa {
        clear_failures(db, username).await?;
    }
    let token = data_encoding::BASE64URL_NOPAD.encode(&random(32)?);
    sqlx::query("insert into sessions (token_hash, user_id, verified) values ($1, $2, $3)")
        .bind(hash_token(&token))
        .bind(id)
        .bind(!has_2fa)
        .execute(db)
        .await?;
    // Old sessions are cleared now and then, here.
    let (idle, longest, code_wait) = lifetimes(db).await?;
    sqlx::query(
        "delete from sessions where (verified and (seen_at < now() - $1::interval \
         or created_at < now() - $2::interval)) \
         or (not verified and created_at < now() - $3::interval)",
    )
    .bind(&idle)
    .bind(&longest)
    .bind(&code_wait)
    .execute(db)
    .await?;
    Ok(Started {
        token,
        need_code: has_2fa,
    })
}

/// The second step of a login: the code from the authenticator.
pub async fn enter_code(db: &PgPool, token: &str, code: &str) -> AppResult<Login> {
    let (_, _, code_wait) = lifetimes(db).await?;
    let row: Option<(Uuid, String, Option<String>)> = sqlx::query_as(
        "select u.id, u.username, u.totp_secret from sessions s join users u on u.id = s.user_id \
         where s.token_hash = $1 and not s.verified and s.created_at > now() - $2::interval",
    )
    .bind(hash_token(token))
    .bind(&code_wait)
    .fetch_optional(db)
    .await?;
    let Some((id, name, Some(secret))) = row else {
        return Err(AppError::Unauthorized(
            "the login has expired; enter the password again".into(),
        ));
    };
    if let Some(m) = locked_for(db, &name).await? {
        return Err(locked_error(m));
    }
    if !use_code(db, id, &secret, code).await? {
        if let Some(m) = count_failure(db, &name).await? {
            // Locked: the login starts over with the password, later.
            sqlx::query("delete from sessions where token_hash = $1")
                .bind(hash_token(token))
                .execute(db)
                .await?;
            return Err(locked_error(m));
        }
        return Err(AppError::Unauthorized("the code is wrong".into()));
    }
    clear_failures(db, &name).await?;
    sqlx::query("update sessions set verified = true, seen_at = now() where token_hash = $1")
        .bind(hash_token(token))
        .execute(db)
        .await?;
    Ok(Login { id, name })
}

/// The session's user, and whether the session is verified. Notes the use,
/// which keeps the session alive.
pub async fn session(db: &PgPool, token: &str) -> AppResult<Option<(Login, bool)>> {
    let (idle, longest, code_wait) = lifetimes(db).await?;
    let row: Option<(Uuid, String, bool)> = sqlx::query_as(
        "update sessions s set seen_at = now() from users u \
         where s.token_hash = $1 and u.id = s.user_id and ( \
           (s.verified and s.seen_at > now() - $2::interval \
              and s.created_at > now() - $3::interval) \
           or (not s.verified and s.created_at > now() - $4::interval)) \
         returning u.id, u.username, s.verified",
    )
    .bind(hash_token(token))
    .bind(&idle)
    .bind(&longest)
    .bind(&code_wait)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(id, name, v)| (Login { id, name }, v)))
}

pub async fn logout(db: &PgPool, token: &str) -> AppResult<()> {
    sqlx::query("delete from sessions where token_hash = $1")
        .bind(hash_token(token))
        .execute(db)
        .await?;
    Ok(())
}

/// The middleware in front of the data API: only a verified session gets
/// through, and the request carries its [`Login`].
pub async fn require(State(s): State<AppState>, mut req: Request, next: Next) -> Response {
    let found = match token(req.headers()) {
        Some(t) => session(&s.db, &t).await,
        None => Ok(None),
    };
    match found {
        Ok(Some((login, true))) => {
            match missing_2fa(&s.db, &login, req.uri().path()).await {
                Ok(Some(refused)) => return refused,
                Ok(None) => {}
                Err(e) => return e.into_response(),
            }
            req.extensions_mut().insert(login);
            next.run(req).await
        }
        Ok(_) => AppError::Unauthorized("please log in".into()).into_response(),
        Err(e) => e.into_response(),
    }
}

/// What a user who must use 2FA (setting `login.require_2fa`) and has not
/// set it up yet may still reach: their account, to set it up.
const WITHOUT_2FA: &[&str] = &[
    "/api/me",
    "/api/me/totp",
    "/api/me/totp/confirm",
    "/api/me/password",
    "/api/settings/ui",
];

/// The header that tells the pages to send the user to set up 2FA.
pub const NEED_2FA: &str = "x-officia-need-2fa";

/// Refuses a request of a user who must set up 2FA first.
pub async fn missing_2fa(db: &PgPool, login: &Login, path: &str) -> AppResult<Option<Response>> {
    let rule = crate::settings::system(db, &[crate::settings::REQUIRE_2FA]).await?;
    let rule = rule[0].as_str().unwrap_or("none");
    if rule == "none" || WITHOUT_2FA.contains(&path) || has_totp(db, login.id).await? {
        return Ok(None);
    }
    if rule == "admins" && !crate::access::Actor::user(db, login.id).await?.is_admin() {
        return Ok(None);
    }
    let who = if rule == "admins" {
        "administrators"
    } else {
        "everyone"
    };
    Ok(Some(
        (
            axum::http::StatusCode::FORBIDDEN,
            [(NEED_2FA, "1")],
            axum::Json(serde_json::json!({
                "error": format!(
                    "two-factor authentication is required for {who}: set it up on your account page first"
                )
            })),
        )
            .into_response(),
    ))
}

/// Writes a login event to the activity log: there is no session yet for
/// the log's middleware to see.
pub async fn log_event(db: &PgPool, name: &str, action: &str, status: u16) {
    let name: String = name.trim().chars().take(63).collect();
    let r = sqlx::query(
        "insert into activity_log (login_id, login_name, actor_id, actor_name, action, method, route, status) \
         values ((select id from users where username = $1), $1, \
                 (select id from users where username = $1), $1, $2, 'POST', '/api/login', $3)",
    )
    .bind(&name)
    .bind(action)
    .bind(i32::from(status))
    .execute(db)
    .await;
    if let Err(e) = r {
        tracing::error!("cannot write the activity log: {e}");
    }
}

// ---------- TOTP ----------

/// The HOTP value of RFC 4226 for one counter, as six digits.
fn hotp(secret: &[u8], counter: u64) -> u32 {
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(secret).expect("HMAC takes any key");
    mac.update(&counter.to_be_bytes());
    let h = mac.finalize().into_bytes();
    let o = usize::from(h[h.len() - 1] & 0x0f);
    let bin = u32::from_be_bytes([h[o] & 0x7f, h[o + 1], h[o + 2], h[o + 3]]);
    bin % 1_000_000
}

/// The step a code belongs to: the current one, or the one before or after,
/// for clocks a little off.
fn code_step(secret: &[u8], code: &str, now: i64) -> Option<i64> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    if code.len() != 6 || !code.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let want: u32 = code.parse().ok()?;
    let step = now / STEP;
    [step, step - 1, step + 1]
        .into_iter()
        .find(|&s| s >= 0 && hotp(secret, s as u64) == want)
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

/// Checks a code against a secret and marks its step used: a code is
/// accepted once, and none from an earlier step after it.
async fn use_code(db: &PgPool, user: Uuid, secret: &str, code: &str) -> AppResult<bool> {
    let Ok(key) = data_encoding::BASE32_NOPAD.decode(secret.as_bytes()) else {
        return Ok(false);
    };
    let Some(step) = code_step(&key, code, now()) else {
        return Ok(false);
    };
    let n = sqlx::query(
        "update users set totp_last_step = $2 \
         where id = $1 and (totp_last_step is null or totp_last_step < $2)",
    )
    .bind(user)
    .bind(step)
    .execute(db)
    .await?;
    Ok(n.rows_affected() == 1)
}

/// What setting up 2FA shows: the secret as a QR code and as text.
#[derive(Debug, Serialize)]
pub struct Setup {
    pub secret: String,
    pub url: String,
    /// The QR code of `url`, as an SVG image.
    pub svg: String,
}

async fn need_password(db: &PgPool, login: &Login, password: &str) -> AppResult<()> {
    match check_password(db, &login.name, password).await? {
        Some(id) if id == login.id => Ok(()),
        _ => Err(AppError::Forbidden("the password is wrong".into())),
    }
}

/// Starts setting up 2FA: a new secret, kept aside until a code confirms
/// it. Knowing the password is enough for now.
pub async fn totp_start(db: &PgPool, login: &Login, password: &str) -> AppResult<Setup> {
    need_password(db, login, password).await?;
    // 160 bits, the size RFC 4226 recommends.
    // TODO: encrypt TOTP secrets at rest.
    let secret = data_encoding::BASE32_NOPAD.encode(&random(20)?);
    sqlx::query("update users set totp_pending = $2 where id = $1")
        .bind(login.id)
        .bind(&secret)
        .execute(db)
        .await?;
    let label = format!("{ISSUER}:{}", login.name);
    let url = format!(
        "otpauth://totp/{}?secret={secret}&issuer={ISSUER}&algorithm=SHA1&digits=6&period={STEP}",
        percent(&label)
    );
    let svg = qrcode::QrCode::new(url.as_bytes())
        .map_err(|e| AppError::Internal(anyhow!("cannot make the QR code: {e}")))?
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .build();
    Ok(Setup { secret, url, svg })
}

/// Finishes setting up 2FA: a code from the new secret makes it the one in
/// use, replacing any earlier one.
pub async fn totp_confirm(db: &PgPool, login: &Login, code: &str) -> AppResult<()> {
    let pending: Option<String> =
        sqlx::query_scalar("select totp_pending from users where id = $1")
            .bind(login.id)
            .fetch_one(db)
            .await?;
    let Some(secret) = pending else {
        return Err(AppError::Conflict(
            "start setting up two-factor authentication first".into(),
        ));
    };
    // Steps count per secret: a new secret starts afresh.
    let key = data_encoding::BASE32_NOPAD
        .decode(secret.as_bytes())
        .map_err(|e| AppError::Internal(anyhow!("bad secret: {e}")))?;
    let Some(step) = code_step(&key, code, now()) else {
        return Err(AppError::BadRequest(
            "the code is wrong; check the time on the phone".into(),
        ));
    };
    sqlx::query(
        "update users set totp_secret = totp_pending, totp_pending = null, totp_last_step = $2 \
         where id = $1",
    )
    .bind(login.id)
    .bind(step)
    .execute(db)
    .await?;
    Ok(())
}

/// Turns 2FA off for oneself: the password and a current code.
pub async fn totp_remove(db: &PgPool, login: &Login, password: &str, code: &str) -> AppResult<()> {
    need_password(db, login, password).await?;
    let secret: Option<String> = sqlx::query_scalar("select totp_secret from users where id = $1")
        .bind(login.id)
        .fetch_one(db)
        .await?;
    let Some(secret) = secret else {
        return Err(AppError::Conflict(
            "two-factor authentication is not set up".into(),
        ));
    };
    if !use_code(db, login.id, &secret, code).await? {
        return Err(AppError::Forbidden("the code is wrong".into()));
    }
    sqlx::query("update users set totp_secret = null, totp_pending = null where id = $1")
        .bind(login.id)
        .execute(db)
        .await?;
    Ok(())
}

/// Whether the user has 2FA set up.
pub async fn has_totp(db: &PgPool, user: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "select coalesce((select totp_secret is not null from users where id = $1), false)",
    )
    .bind(user)
    .fetch_one(db)
    .await?)
}

/// Changes one's own password. Other sessions of the user end.
pub async fn change_password(
    db: &PgPool,
    login: &Login,
    token: Option<&str>,
    old: &str,
    new: &str,
) -> AppResult<()> {
    need_password(db, login, old).await?;
    long_enough(db, new).await?;
    let hash = hash_password(new)?;
    let mut tx = db.begin().await?;
    sqlx::query("update users set password_hash = $2 where id = $1")
        .bind(login.id)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from sessions where user_id = $1 and token_hash is distinct from $2")
        .bind(login.id)
        .bind(token.map(hash_token))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Outside development there are no demo users: when the database has no
/// user at all, this makes `admin` with a random password, shown once in
/// the server's log.
pub async fn ensure_first_admin(db: &PgPool) -> anyhow::Result<()> {
    let users: i64 = sqlx::query_scalar("select count(*) from users")
        .fetch_one(db)
        .await?;
    if users > 0 {
        return Ok(());
    }
    let password = data_encoding::BASE64URL_NOPAD.encode(&random(12).map_err(|e| anyhow!("{e}"))?);
    let hash = hash_password(&password).map_err(|e| anyhow!("{e}"))?;
    let id: Uuid = sqlx::query_scalar(
        "insert into users (username, password_hash) values ('admin', $1) returning id",
    )
    .bind(hash)
    .fetch_one(db)
    .await?;
    access::add_member(db, ADMINISTRATORS, id).await?;
    tracing::warn!(
        "first user created: admin, password {password}\n  \
         Log in, change the password and set up two-factor authentication."
    );
    Ok(())
}

/// Percent-encodes what is not a letter, digit or one of `-._~`.
fn percent(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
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

    /// RFC 6238, appendix B, SHA-1: the last six digits of each value.
    #[test]
    fn totp_matches_the_rfc() {
        let key = b"12345678901234567890";
        for (t, want) in [
            (59_u64, 287_082),
            (1_111_111_109, 81_804),
            (1_111_111_111, 50_471),
            (1_234_567_890, 5_924),
            (2_000_000_000, 279_037),
            (20_000_000_000, 353_130),
        ] {
            assert_eq!(hotp(key, t / 30), want, "at {t}");
        }
        assert_eq!(code_step(key, "287 082", 59), Some(1));
        assert_eq!(code_step(key, "287082", 89), Some(1), "one step late");
        assert_eq!(code_step(key, "287082", 150), None, "too late");
        assert_eq!(code_step(key, "28708", 59), None);
    }

    #[test]
    fn the_cookie_is_found() {
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            "a=1; officia_session=xyz; b=2".parse().unwrap(),
        );
        assert_eq!(token(&h).as_deref(), Some("xyz"));
    }

    fn code_now(secret: &str) -> String {
        let key = data_encoding::BASE32_NOPAD
            .decode(secret.as_bytes())
            .unwrap();
        format!("{:06}", hotp(&key, (now() / STEP) as u64))
    }

    #[sqlx::test]
    async fn logging_in_with_a_second_factor(db: PgPool) {
        sqlx::query("insert into users (username, password_hash) values ('ann', $1)")
            .bind(hash_password("secret-1").unwrap())
            .execute(&db)
            .await
            .unwrap();
        assert!(login(&db, "ann", "wrong-one").await.is_err());
        assert!(login(&db, "nobody", "secret-1").await.is_err());

        // Without 2FA the password is enough.
        let s = login(&db, "ann", "secret-1").await.unwrap();
        assert!(!s.need_code);
        let (ann, verified) = session(&db, &s.token).await.unwrap().unwrap();
        assert!(verified);
        assert_eq!(ann.name, "ann");

        // Setting it up takes the password, then a code from the new secret.
        assert!(totp_start(&db, &ann, "wrong-one").await.is_err());
        let setup = totp_start(&db, &ann, "secret-1").await.unwrap();
        assert!(setup.svg.contains("<svg"));
        assert!(
            setup
                .url
                .starts_with("otpauth://totp/Officia%3Aann?secret=")
        );
        assert!(!has_totp(&db, ann.id).await.unwrap());
        assert!(totp_confirm(&db, &ann, "000000x").await.is_err());
        totp_confirm(&db, &ann, &code_now(&setup.secret))
            .await
            .unwrap();
        assert!(has_totp(&db, ann.id).await.unwrap());

        // Now the password alone gives a session that is not verified.
        let s = login(&db, "ann", "secret-1").await.unwrap();
        assert!(s.need_code);
        assert!(!session(&db, &s.token).await.unwrap().unwrap().1);
        assert!(enter_code(&db, &s.token, "123").await.is_err());
        // The code that confirmed the setup was used already.
        assert!(
            enter_code(&db, &s.token, &code_now(&setup.secret))
                .await
                .is_err()
        );
        // The next step's code is accepted, once.
        sqlx::query("update users set totp_last_step = totp_last_step - 5 where id = $1")
            .bind(ann.id)
            .execute(&db)
            .await
            .unwrap();
        enter_code(&db, &s.token, &code_now(&setup.secret))
            .await
            .unwrap();
        assert!(session(&db, &s.token).await.unwrap().unwrap().1);
        let again = login(&db, "ann", "secret-1").await.unwrap();
        assert!(
            enter_code(&db, &again.token, &code_now(&setup.secret))
                .await
                .is_err()
        );

        // A new password ends the other sessions.
        change_password(&db, &ann, Some(&s.token), "secret-1", "secret-2")
            .await
            .unwrap();
        assert!(session(&db, &s.token).await.unwrap().is_some());
        assert!(session(&db, &again.token).await.unwrap().is_none());
        logout(&db, &s.token).await.unwrap();
        assert!(session(&db, &s.token).await.unwrap().is_none());
    }

    #[sqlx::test]
    async fn wrong_tries_lock_and_2fa_can_be_required(db: PgPool) {
        use crate::settings::{self, LOCKOUT_MINUTES, Level, MAX_FAILURES, REQUIRE_2FA};
        let sys = crate::access::Actor::system();
        sqlx::query("insert into users (username, password_hash) values ('ann', $1)")
            .bind(hash_password("secret-1").unwrap())
            .execute(&db)
            .await
            .unwrap();
        settings::set(
            &db,
            &sys,
            MAX_FAILURES,
            Level::System,
            &serde_json::json!(3),
        )
        .await
        .unwrap();
        settings::set(
            &db,
            &sys,
            LOCKOUT_MINUTES,
            Level::System,
            &serde_json::json!(5),
        )
        .await
        .unwrap();
        // Two wrong tries, then the right one: it clears the count.
        for _ in 0..2 {
            assert!(login(&db, "ann", "nope-nope").await.is_err());
        }
        login(&db, "ann", "secret-1").await.unwrap();
        // Three in a row lock, the right password too, and the case of the
        // name does not matter. Unknown names lock alike.
        for _ in 0..3 {
            let _ = login(&db, "Ann", "nope-nope").await;
        }
        let e = login(&db, "ann", "secret-1")
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("locked for 5 more minutes"), "{e}");
        for _ in 0..3 {
            let _ = login(&db, "nobody", "nope-nope").await;
        }
        assert!(
            login(&db, "nobody", "x")
                .await
                .err()
                .unwrap()
                .to_string()
                .contains("locked")
        );
        // The lock ends.
        sqlx::query("update login_failures set locked_until = now() - interval '1 second'")
            .execute(&db)
            .await
            .unwrap();
        let s = login(&db, "ann", "secret-1").await.unwrap();
        let (ann, _) = session(&db, &s.token).await.unwrap().unwrap();

        // Required 2FA: without it ann reaches only her account.
        settings::set(
            &db,
            &sys,
            REQUIRE_2FA,
            Level::System,
            &serde_json::json!("everyone"),
        )
        .await
        .unwrap();
        let refused = missing_2fa(&db, &ann, "/api/trees").await.unwrap().unwrap();
        assert_eq!(refused.status(), axum::http::StatusCode::FORBIDDEN);
        assert!(refused.headers().contains_key(NEED_2FA));
        assert!(
            missing_2fa(&db, &ann, "/api/me/totp")
                .await
                .unwrap()
                .is_none()
        );
        // For administrators only, she is not concerned.
        settings::set(
            &db,
            &sys,
            REQUIRE_2FA,
            Level::System,
            &serde_json::json!("admins"),
        )
        .await
        .unwrap();
        assert!(
            missing_2fa(&db, &ann, "/api/trees")
                .await
                .unwrap()
                .is_none()
        );
    }
}
