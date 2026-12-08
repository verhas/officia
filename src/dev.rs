//! Development-only helpers. Never reached in release builds.

use anyhow::anyhow;
use argon2::{Argon2, PasswordHasher};
use serde_json::json;
use sqlx::PgPool;

use crate::tree::{self, Content};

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

/// On a database without trees, creates two sample trees that share objects:
/// "Company" arranged by department and "Customers" arranged by customer.
pub async fn seed_trees(db: &PgPool) -> anyhow::Result<()> {
    if !tree::list_trees(db).await?.is_empty() {
        return Ok(());
    }
    let owner: uuid::Uuid = sqlx::query_scalar("select id from users where username = $1")
        .bind(ADMIN_USER)
        .fetch_one(db)
        .await?;
    let add = |node, ty: &'static str, name: &'static str, content| async move {
        tree::add_object(db, node, owner, ty, name, content).await
    };
    let text = |s: &str| Content::Text(s.to_string());
    let file = |ctype: &str, s: &str| Content::File {
        content_type: Some(ctype.to_string()),
        bytes: s.as_bytes().to_vec(),
    };

    let company = tree::create_tree(db, "Company").await?;
    let root = company.root_id;
    let sales = tree::create_node(db, root, "Sales").await?.id;
    let offers = tree::create_node(db, sales, "Offers").await?.id;
    let contracts = tree::create_node(db, sales, "Contracts").await?.id;
    let finance = tree::create_node(db, root, "Finance").await?.id;
    let invoices = tree::create_node(db, finance, "Invoices 2026").await?.id;
    let forms = tree::create_node(db, root, "Forms").await?.id;
    let workflows = tree::create_node(db, root, "Workflows").await?.id;
    tree::create_node(db, root, "HR").await?;

    add(root, "note", "Read me", text("Sample data, created on the first start in development mode.\nRun `just reset` to start over.")).await?;
    add(forms, "form-definition", "Purchase request", Content::Form(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Purchase request", "type": "object",
        "properties": {
            "requested_by": { "title": "Requested by", "type": "string" },
            "amount": { "title": "Amount", "type": "number", "multipleOf": 0.01, "x-ui": { "widget": "money", "currency": "EUR" } }
        },
        "required": ["requested_by"], "additionalProperties": false
    }))).await?;
    add(forms, "form-definition", "Offer", Content::Form(json!({
        "title": "Offer", "type": "object",
        "properties": { "customer": { "title": "Customer", "type": "string" }, "total": { "title": "Total", "type": "number" } }
    }))).await?;
    let acme_offer = add(
        offers,
        "form-data",
        "Offer ACME 2026-114",
        Content::Form(json!({ "customer": "ACME Ltd", "total": 18400 })),
    )
    .await?;
    let globex_offer = add(
        offers,
        "form-data",
        "Offer Globex 2026-120",
        Content::Form(json!({ "customer": "Globex", "total": 5250.5 })),
    )
    .await?;
    let acme_contract = add(contracts, "file", "Framework contract ACME.txt", file("text/plain", "Framework contract between ACME Ltd and the Company.\nValid 2026-01-01 to 2027-12-31.\n")).await?;
    add(invoices, "workflow-instance", "Invoice approval #1042", Content::Form(json!({ "workflow": "invoice-approval", "step": "manager", "invoice": "2026-1042", "amount": 3120 }))).await?;
    add(
        invoices,
        "file",
        "Price list 2026.csv",
        file("text/csv", "item,price\nChair,129.00\nDesk,349.00\n"),
    )
    .await?;
    add(finance, "acl", "Finance team access", Content::Form(json!({ "allow": [{ "group": "finance", "rights": ["read", "write"] }, { "group": "managers", "rights": ["read"] }] }))).await?;
    add(workflows, "workflow-definition", "Invoice approval", text("def on_submit(invoice):\n    if invoice.amount > 1000:\n        return route_to(\"manager\")\n    return approve()\n")).await?;

    let customers = tree::create_tree(db, "Customers").await?;
    let acme = tree::create_node(db, customers.root_id, "ACME Ltd")
        .await?
        .id;
    let globex = tree::create_node(db, customers.root_id, "Globex").await?.id;
    tree::create_node(db, customers.root_id, "Initech").await?;
    tree::link_leaves(db, acme, &[acme_offer.id, acme_contract.id]).await?;
    tree::link_leaves(db, globex, &[globex_offer.id]).await?;

    tracing::info!("sample trees created: Company and Customers");
    Ok(())
}
