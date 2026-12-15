//! Development-only helpers. Never reached in release builds.

use anyhow::anyhow;
use argon2::{Argon2, PasswordHasher};
use serde_json::json;
use sqlx::PgPool;

use crate::{
    access::{self, ADMINISTRATORS, Ace, Actor, EVERYONE, SYSTEM_ACL, Target},
    groups,
    tree::{self, Content},
};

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

    let id: uuid::Uuid = sqlx::query_scalar("select id from users where username = $1")
        .bind(ADMIN_USER)
        .fetch_one(db)
        .await?;
    access::add_member(db, ADMINISTRATORS, id).await?;

    tracing::warn!(
        "development user created: {ADMIN_USER} / {ADMIN_PASSWORD}\n  \
         2FA secret: {secret}\n  \
         authenticator URL: otpauth://totp/Officia:{ADMIN_USER}?secret={secret}&issuer=Officia"
    );
    Ok(())
}

/// Development users without 2FA, each the password of their own name, to
/// see what other people see: anna in Sales, frank in Finance, mia in the
/// Managers role. Adds what is missing on every start.
pub async fn ensure_demo_users(db: &PgPool) -> anyhow::Result<()> {
    let sales = groups::ensure_group(db, "group", "Sales").await?;
    let finance = groups::ensure_group(db, "group", "Finance").await?;
    let managers = groups::ensure_group(db, "role", "Managers").await?;
    for (name, group) in [("anna", sales), ("frank", finance), ("mia", managers)] {
        let hash = Argon2::default()
            .hash_password(name.as_bytes())
            .map_err(|e| anyhow!("cannot hash password: {e}"))?
            .to_string();
        let id: uuid::Uuid = sqlx::query_scalar(
            "insert into users (username, password_hash) values ($1, $2) \
             on conflict (username) do update set username = excluded.username returning id",
        )
        .bind(name)
        .bind(&hash)
        .fetch_one(db)
        .await?;
        access::add_member(db, group, id).await?;
    }
    Ok(())
}

fn ace(principal: uuid::Uuid, rights: &[&str]) -> Ace {
    Ace {
        principal_id: principal,
        principal_kind: None,
        principal_name: None,
        rights: rights.iter().map(|r| r.to_string()).collect(),
    }
}

/// On a database without trees, creates sample trees that share objects and
/// show access control: "Access policies" holds the ACLs, "Company" is
/// arranged by department and "Customers" by customer.
pub async fn seed_trees(db: &PgPool) -> anyhow::Result<()> {
    let sys = Actor::system();
    if !tree::list_trees(db, &sys).await?.is_empty() {
        return Ok(());
    }
    let sys = &sys;
    let group = |name: &'static str| async move {
        sqlx::query_scalar::<_, uuid::Uuid>(
            "select id from principals where name = $1 and kind <> 'user'",
        )
        .bind(name)
        .fetch_one(db)
        .await
    };
    let (sales_g, finance_g, managers) = (
        group("Sales").await?,
        group("Finance").await?,
        group("Managers").await?,
    );
    const ALL: &[&str] = &["read", "write", "delete", "change-policy"];
    const WORK: &[&str] = &["read", "write", "delete"];
    // A custom action: nothing in the core checks it; workflow scripts do.
    sqlx::query(
        "insert into actions (name, title, description) values ('approve', 'Approve', \
         'Sign off a step of a workflow, such as an invoice approval.') on conflict do nothing",
    )
    .execute(db)
    .await?;
    // Approving makes sense for filled forms and workflow runs.
    sqlx::query(
        "insert into object_type_actions (type_name, action_name) values \
         ('form-data', 'approve'), ('workflow-instance', 'approve') on conflict do nothing",
    )
    .execute(db)
    .await?;

    // The policies live in a tree of their own, controlled by the system ACL.
    let policies = tree::create_tree(db, sys, "Access policies").await?;
    tree::link_object(db, sys, policies.root_id, SYSTEM_ACL, None).await?;
    let acl = |name: &'static str, aces: Vec<Ace>| async move {
        tree::add_object(db, sys, policies.root_id, "acl", name, Content::Acl(aces))
            .await
            .map(|l| l.object_id)
    };
    let everyone_reads = acl(
        "Everyone reads",
        vec![ace(EVERYONE, &["read"]), ace(ADMINISTRATORS, ALL)],
    )
    .await?;
    let sales_acl = acl(
        "Sales team",
        vec![
            ace(sales_g, WORK),
            ace(managers, &["read"]),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    let finance_acl = acl(
        "Finance team",
        vec![
            ace(finance_g, WORK),
            ace(managers, &["read", "approve"]),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    // New folders and items take their folder's ACL, so setting a folder's ACL
    // before filling it is enough.
    let set = |id, acl| access::set_acl(db, sys, Target::Node, id, acl, false);

    let add = |node, ty: &'static str, name: &'static str, content| async move {
        tree::add_object(db, sys, node, ty, name, content).await
    };
    let text = |s: &str| Content::Text(s.to_string());
    let file = |ctype: &str, s: &str| Content::File {
        content_type: Some(ctype.to_string()),
        bytes: s.as_bytes().to_vec(),
    };

    let company = tree::create_tree(db, sys, "Company").await?;
    let root = company.root_id;
    set(root, everyone_reads).await?;
    let sales = tree::create_node(db, sys, root, "Sales").await?.id;
    set(sales, sales_acl).await?;
    let offers = tree::create_node(db, sys, sales, "Offers").await?.id;
    let contracts = tree::create_node(db, sys, sales, "Contracts").await?.id;
    let finance = tree::create_node(db, sys, root, "Finance").await?.id;
    set(finance, finance_acl).await?;
    let invoices = tree::create_node(db, sys, finance, "Invoices 2026")
        .await?
        .id;
    let forms = tree::create_node(db, sys, root, "Forms").await?.id;
    let workflows = tree::create_node(db, sys, root, "Workflows").await?.id;
    let hr = tree::create_node(db, sys, root, "HR").await?.id;
    set(hr, SYSTEM_ACL).await?;

    add(root, "note", "Read me", text("Sample data, created on the first start in development mode.\nRun `just reset` to start over.\n\nSwitch the user at the top right to see what anna (Sales), frank (Finance) and mia (Managers) see.")).await?;
    add(forms, "form-definition", "Purchase request", Content::Form(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Purchase request", "type": "object",
        "properties": {
            "requested_by": { "title": "Requested by", "type": "string" },
            "amount": { "title": "Amount", "type": "number", "multipleOf": 0.01, "x-ui": { "widget": "money", "currency": "EUR" } }
        },
        "required": ["requested_by"], "x-order": ["requested_by", "amount"], "additionalProperties": false
    }))).await?;
    let offer_form = add(forms, "form-definition", "Offer", Content::Form(json!({
        "title": "Offer", "type": "object",
        "properties": {
            "customer": { "title": "Customer", "type": "string" },
            "total": { "title": "Total", "type": "number", "multipleOf": 0.01, "x-ui": { "widget": "money", "currency": "EUR" } }
        },
        "required": ["customer"], "x-order": ["customer", "total"], "additionalProperties": false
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
    // The offers fill in the Offer form.
    for o in [&acme_offer, &globex_offer] {
        tree::set_form_schema(db, sys, o.object_id, offer_form.object_id).await?;
    }
    let acme_contract = add(contracts, "file", "Framework contract ACME.txt", file("text/plain", "Framework contract between ACME Ltd and the Company.\nValid 2026-01-01 to 2027-12-31.\n")).await?;
    let invoice = add(invoices, "workflow-instance", "Invoice approval #1042", Content::Form(json!({ "workflow": "invoice-approval", "step": "manager", "invoice": "2026-1042", "amount": 3120 }))).await?;
    add(
        invoices,
        "file",
        "Price list 2026.csv",
        file("text/csv", "item,price\nChair,129.00\nDesk,349.00\n"),
    )
    .await?;
    add(
        hr,
        "note",
        "Salaries 2026",
        text("Visible to Administrators only."),
    )
    .await?;
    add(workflows, "workflow-definition", "Invoice approval", text("def on_submit(invoice):\n    if invoice.amount > 1000:\n        return route_to(\"manager\")\n    return approve()\n")).await?;

    let customers = tree::create_tree(db, sys, "Customers").await?;
    set(customers.root_id, sales_acl).await?;
    let acme = tree::create_node(db, sys, customers.root_id, "ACME Ltd")
        .await?
        .id;
    let globex = tree::create_node(db, sys, customers.root_id, "Globex")
        .await?
        .id;
    tree::create_node(db, sys, customers.root_id, "Initech").await?;
    tree::link_leaves(db, sys, acme, &[acme_offer.id, acme_contract.id]).await?;
    tree::link_leaves(db, sys, globex, &[globex_offer.id]).await?;
    // Sales sees this leaf, but the invoice itself is Finance's: anna sees the
    // name and cannot open it.
    tree::link_leaves(db, sys, globex, &[invoice.id]).await?;

    // Groups and roles are objects too, filed in a tree of their own.
    let people = tree::create_tree(db, sys, "People").await?;
    set(people.root_id, everyone_reads).await?;
    let groups_node = tree::create_node(db, sys, people.root_id, "Groups")
        .await?
        .id;
    let roles_node = tree::create_node(db, sys, people.root_id, "Roles")
        .await?
        .id;
    let rows: Vec<(uuid::Uuid, String)> = sqlx::query_as(
        "select object_id, kind::text from principals where kind <> 'user' order by name",
    )
    .fetch_all(db)
    .await?;
    for (object_id, kind) in rows {
        let node = if kind == "role" {
            roles_node
        } else {
            groups_node
        };
        tree::link_object(db, sys, node, object_id, None).await?;
        // Everyone may see who is in a group; Administrators change it.
        access::set_acl(db, sys, Target::Object, object_id, everyone_reads, false).await?;
    }

    tracing::info!("sample trees created: Access policies, Company, Customers and People");
    Ok(())
}
