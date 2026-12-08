//! Development-only helpers. Never reached in release builds.

use anyhow::anyhow;
use argon2::{Argon2, PasswordHasher};
use sqlx::PgPool;

const ADMIN_USER: &str = "admin";
const ADMIN_PASSWORD: &str = "admin";

/// Creates an `admin` user with a known password when the database has no
/// users yet, and prints the 2FA setup details to the console.
pub async fn ensure_admin(db: &PgPool) -> anyhow::Result<()> {
    let users: i64 = sqlx::query_scalar("select count(*) from users")
        .fetch_one(db)
        .await?;
    if users > 0 {
        return Ok(());
    }

    let hash = Argon2::default()
        .hash_password(ADMIN_PASSWORD.as_bytes())
        .map_err(|e| anyhow!("cannot hash password: {e}"))?
        .to_string();

    // 160-bit TOTP secret, the size RFC 4226 recommends.
    // TODO: encrypt TOTP secrets at rest before this leaves development.
    let mut secret = [0u8; 20];
    getrandom::fill(&mut secret).map_err(|e| anyhow!("no random source: {e}"))?;
    let secret = data_encoding::BASE32_NOPAD.encode(&secret);

    sqlx::query("insert into users (username, password_hash, totp_secret) values ($1, $2, $3)")
        .bind(ADMIN_USER)
        .bind(&hash)
        .bind(&secret)
        .execute(db)
        .await?;

    tracing::warn!(
        "development user created: {ADMIN_USER} / {ADMIN_PASSWORD}\n  \
         2FA secret: {secret}\n  \
         authenticator URL: otpauth://totp/Officia:{ADMIN_USER}?secret={secret}&issuer=Officia"
    );
    Ok(())
}
