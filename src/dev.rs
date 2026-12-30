//! Development-only helpers. Never reached in release builds.

use anyhow::anyhow;
use argon2::{Argon2, PasswordHasher};
use serde_json::json;
use sqlx::PgPool;

use crate::{
    access::{self, ADMINISTRATORS, Ace, Actor, EVERYONE, OWNER_ROLE, SYSTEM_ACL, Target},
    groups,
    tree::{self, Content},
};

const ADMIN_USER: &str = "admin";
const ADMIN_PASSWORD: &str = "admin";

/// Creates an `admin` user with a known password when the database has no
/// users yet. Two-factor authentication is set up on the account page.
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

    sqlx::query("insert into users (username, password_hash) values ($1, $2)")
        .bind(ADMIN_USER)
        .bind(&hash)
        .execute(db)
        .await?;

    let id: uuid::Uuid = sqlx::query_scalar("select id from users where username = $1")
        .bind(ADMIN_USER)
        .fetch_one(db)
        .await?;
    access::add_member(db, ADMINISTRATORS, id).await?;

    tracing::warn!("development user created: {ADMIN_USER} / {ADMIN_PASSWORD}");
    Ok(())
}

/// Development users without 2FA, each the password of their own name, to
/// see what other people see: sophie, sally, saul and smaug in Sales; frank,
/// francis and fmungo in Finance; mia, marius and mikola in Managers; paul,
/// peter, panni and pmoss in Production. smaug, fmungo and pmoss are managers too. Adds what is missing on every start.
pub async fn ensure_demo_users(db: &PgPool) -> anyhow::Result<()> {
    let sales = groups::ensure_group(db, "group", "Sales").await?;
    let finance = groups::ensure_group(db, "group", "Finance").await?;
    let managers = groups::ensure_group(db, "group", "Managers").await?;
    // Production makes what the company sells.
    let production = groups::ensure_group(db, "group", "Production").await?;
    // A role: whoever a filled form names in its "approver" field.
    groups::ensure_group(db, "role", "Approver").await?;
    // A group of groups: who approves, named for what it is for rather than
    // as "Finance and Managers". Its members are set when it is made; later
    // changes to it stay.
    let made: bool = sqlx::query_scalar(
        "select exists (select 1 from principals where kind = 'group' and name = 'Approval authority')",
    )
    .fetch_one(db)
    .await?;
    let approval = groups::ensure_group(db, "group", "Approval authority").await?;
    if !made {
        for g in [finance, managers] {
            access::add_member(db, approval, g).await?;
        }
    }
    // The Sales user was called anna before: s for Sales, like f for Finance
    // and m for Managers. Rename her in databases made before.
    sqlx::query(
        "update users set username = 'sophie' where username = 'anna' \
         and not exists (select 1 from users where username = 'sophie')",
    )
    .execute(db)
    .await?;
    // The first letter says the department: S Sales, F Finance, M Managers,
    // P Production. smaug, fmungo and pmoss also belong to Managers.
    let people: &[(&str, &[uuid::Uuid])] = &[
        ("sophie", &[sales]),
        ("sally", &[sales]),
        ("saul", &[sales]),
        ("smaug", &[sales, managers]),
        ("frank", &[finance]),
        ("francis", &[finance]),
        ("fmungo", &[finance, managers]),
        ("mia", &[managers]),
        ("marius", &[managers]),
        ("mikola", &[managers]),
        ("paul", &[production]),
        ("peter", &[production]),
        ("panni", &[production]),
        ("pmoss", &[production, managers]),
    ];
    for (name, groups) in people {
        // Not an upsert: the trigger that makes the user's principal runs
        // before the conflict is detected, and would collide on a restart.
        // Existing users keep their password, so a start hashes only for
        // new ones.
        let existing: Option<uuid::Uuid> =
            sqlx::query_scalar("select id from users where username = $1")
                .bind(name)
                .fetch_optional(db)
                .await?;
        let id = match existing {
            Some(id) => id,
            None => {
                let hash = Argon2::default()
                    .hash_password(name.as_bytes())
                    .map_err(|e| anyhow!("cannot hash password: {e}"))?
                    .to_string();
                sqlx::query_scalar(
                    "insert into users (username, password_hash) values ($1, $2) returning id",
                )
                .bind(name)
                .bind(&hash)
                .fetch_one(db)
                .await?
            }
        };
        for g in *groups {
            access::add_member(db, *g, id).await?;
        }
    }
    Ok(())
}

fn ace(principal: uuid::Uuid, rights: &[&str]) -> Ace {
    Ace {
        principal_id: principal,
        principal_kind: None,
        principal_name: None,
        rights: rights.iter().map(|r| r.to_string()).collect(),
        policy_targets: None,
    }
}

const DEFINITION_TYPES: [&str; 5] = [
    "workflow-script",
    "workflow-test",
    "workflow-definition",
    "form-definition",
    "workflow-action-form",
];

/// The id of a sample definition: the same in every database.
pub fn sample_id(ty: &str, name: &str) -> uuid::Uuid {
    const NS: uuid::Uuid = uuid::Uuid::from_u128(0x6f66_6669_6369_6100_0000_0000_0000_0001);
    uuid::Uuid::new_v5(&NS, format!("officia-sample/{ty}/{name}").as_bytes())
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
    // A few public holidays, which the leave request does not count.
    crate::settings::set(
        db,
        sys,
        crate::settings::HOLIDAYS,
        crate::settings::Level::System,
        &serde_json::json!([
            {"date": "2027-01-01", "name": "New Year's Day"},
            {"date": "2027-03-29", "name": "Easter Monday"},
            {"date": "2027-12-25", "name": "Christmas Day"},
            {"date": "2027-12-26", "name": "Boxing Day"},
        ]),
    )
    .await?;
    let group = |name: &'static str| async move {
        sqlx::query_scalar::<_, uuid::Uuid>(
            "select id from principals where name = $1 and kind <> 'user'",
        )
        .bind(name)
        .fetch_one(db)
        .await
    };
    let (sales_g, finance_g, managers, approver, approval) = (
        group("Sales").await?,
        group("Finance").await?,
        group("Managers").await?,
        group("Approver").await?,
        group("Approval authority").await?,
    );
    const OWN: &[&str] = &["read", "write", "delete", "hand-over", "relate"];
    const ALL: &[&str] = &[
        "read",
        "write",
        "delete",
        "change-policy",
        "relate",
        "publish",
        "import",
    ];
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
            ace(sales_g, &["read", "write", "delete", "accept-ownership"]),
            ace(managers, &["read", "accept-ownership"]),
            ace(OWNER_ROLE, OWN),
            ace(approver, &["read", "approve"]),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    let finance_acl = acl(
        "Finance team",
        vec![
            ace(finance_g, &["read", "write", "delete", "accept-ownership"]),
            ace(managers, &["read", "approve"]),
            ace(OWNER_ROLE, OWN),
            ace(approver, &["read", "approve"]),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    // Policies a workflow's states name must be readable when it is
    // published: everyone may read them (as all policies, further down).
    let readable = |id| access::set_acl(db, sys, Target::Object, id, everyone_reads, false);
    // New folders and items take their folder's ACL, so setting a folder's ACL
    // before filling it is enough.
    let set = |id, acl| access::set_acl(db, sys, Target::Node, id, acl, false);

    // Definitions get the same ids in every database, so that a linked
    // directory filled from another sample database names the same objects.
    let add = |node, ty: &'static str, name: &'static str, content| async move {
        let id = DEFINITION_TYPES.contains(&ty).then(|| sample_id(ty, name));
        tree::add_object_with_id(db, sys, node, ty, name, content, id).await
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

    add(root, "note", "Read me", text("Sample data, created on the first start in development mode.\nRun `just reset` to start over.\n\nSwitch the user at the top right to see what sophie (Sales), frank (Finance) and mia (Managers) see.")).await?;
    let purchase_form = add(forms, "form-definition", "Purchase request", Content::Form(json!({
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
            "approver": { "title": "Approver", "type": "string", "format": "x-user-ref", "x-group": managers.to_string(), "x-ui": { "widget": "role" } },
            "total": { "title": "Total", "type": "number", "multipleOf": 0.01, "x-ui": { "widget": "money", "currency": "EUR" } }
        },
        "required": ["customer"], "x-order": ["customer", "total", "approver"], "additionalProperties": false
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
    // Many more form definitions, the way a real company collects them, to
    // try choosing among dozens of forms.
    for (area, forms_in) in SAMPLE_FORMS {
        let folder = tree::create_node(db, sys, forms, area).await?.id;
        for (name, fields) in *forms_in {
            tree::add_object_with_id(
                db,
                sys,
                folder,
                "form-definition",
                name,
                Content::Form(sample_form(name, fields)),
                Some(sample_id("form-definition", &format!("{area}/{name}"))),
            )
            .await?;
        }
    }
    // The offers fill in the Offer form.
    for o in [&acme_offer, &globex_offer] {
        tree::set_form_schema(db, sys, o.object_id, offer_form.object_id).await?;
    }
    // sophie owns the offers and mia approves the ACME one.
    let user = |name: &'static str| async move {
        sqlx::query_scalar::<_, uuid::Uuid>("select id from users where username = $1")
            .bind(name)
            .fetch_one(db)
            .await
    };
    let (sophie, mia) = (user("sophie").await?, user("mia").await?);
    for o in [&acme_offer, &globex_offer] {
        crate::owners::set_owner(db, sys, o.object_id, sophie).await?;
    }
    tree::set_content(
        db,
        sys,
        acme_offer.object_id,
        json!({ "customer": "ACME Ltd", "total": 18400, "approver": mia.to_string() }),
    )
    .await?;
    let acme_contract = add(contracts, "file", "Framework contract ACME.txt", file("text/plain", "Framework contract between ACME Ltd and the Company.\nValid 2026-01-01 to 2027-12-31.\n")).await?;
    let invoice = add(
        invoices,
        "file",
        "Invoice 2026-1042.txt",
        file("text/plain", "Invoice 2026-1042\nAmount: EUR 3120.00\n"),
    )
    .await?;
    // Relation kinds, each with a name for both sides, in a folder of their
    // own, and a few relations between the samples: see docs/forest.md.
    let kinds = tree::create_node(db, sys, root, "Relation kinds").await?.id;
    tree::set_types(db, sys, kinds, &["relation-kind".into()], true, false).await?;
    for (name, title, inverse, description) in [
        (
            "belongs-to",
            "belongs to",
            "has",
            "An offer, order or invoice under a contract or a project.",
        ),
        (
            "bills",
            "bills",
            "billed by",
            "An invoice and what it charges for, such as an order. The script of the \
             supplier invoice's Match keeps these.",
        ),
        (
            "contains",
            "contains",
            "contained by",
            "A whole and its parts.",
        ),
        (
            "parent-of",
            "parent of",
            "child of",
            "A parent and its child, such as a project and a subproject.",
        ),
        (
            "supersedes",
            "supersedes",
            "superseded by",
            "A new version in place of an old one.",
        ),
        (
            "related-to",
            "related to",
            "related to",
            "Related, the same both ways.",
        ),
    ] {
        crate::relations::create_kind(
            db,
            sys,
            kinds,
            &crate::relations::KindIn {
                name: Some(name.into()),
                title: Some(title.into()),
                inverse_title: Some(inverse.into()),
                description: Some(description.into()),
                from_types: None,
                to_types: None,
                parallel: None,
            },
        )
        .await?;
    }
    for (from, to) in [
        (acme_offer.object_id, acme_contract.object_id),
        (invoice.object_id, acme_contract.object_id),
    ] {
        crate::relations::relate(
            db,
            sys,
            &crate::relations::NewRelation {
                kind: "belongs-to".into(),
                from_id: from,
                to_id: to,
            },
        )
        .await?;
    }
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
    let reason_form = add(
        workflows,
        "workflow-action-form",
        "Reason for a decision",
        Content::Form(json!({
            "title": "Reason", "type": "object",
            "properties": { "reason": { "title": "Reason", "type": "string", "x-ui": { "widget": "textarea" } } },
            "required": ["reason"], "x-order": ["reason"], "additionalProperties": false
        })),
    )
    .await?;
    // AI briefs: people describe what an AI agent should make (docs/mcp.md).
    let brief_form = add(
        forms,
        "form-definition",
        "AI brief",
        Content::Form(crate::mcp::brief_form()),
    )
    .await?;
    let briefs_acl = acl(
        "AI briefs",
        vec![
            ace(EVERYONE, &["read", "write"]),
            ace(OWNER_ROLE, OWN),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    let briefs = tree::create_node(db, sys, root, "AI briefs").await?.id;
    set(briefs, briefs_acl).await?;
    let travel = add(
        briefs,
        "form-data",
        "Business travel request",
        Content::Form(json!({
            "title": "Business travel",
            "description": "Before a business trip the traveller asks for approval: where to, from and until when, why, and the estimated cost in EUR (travel, hotel, other).\n\nTheir manager (someone in Managers) approves it or sends it back with a reason. Trips over 2,000 EUR also need Finance, and that cannot be the same person who approved first.\n\nAfter the trip the traveller attaches the receipts and closes it.",
            "folder": workflows.to_string(),
            "status": "new"
        })),
    )
    .await?;
    tree::set_form_schema(db, sys, travel.object_id, brief_form.object_id).await?;

    // Anyone may ask for a purchase, the Approval authority (Finance and
    // Managers) approves. The folder takes runs and their forms only, and
    // offers a run first.
    let purchases_acl = acl(
        "Purchases",
        vec![
            ace(EVERYONE, &["read", "write"]),
            ace(approval, &["approve", "accept-ownership"]),
            // Matching a supplier invoice relates it to the orders it bills.
            ace(finance_g, &["relate"]),
            ace(OWNER_ROLE, OWN),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    readable(purchases_acl).await?;
    // A run is under it from the start, wherever it is started.
    let purchase = add(
        workflows,
        "workflow-definition",
        "Purchase approval",
        Content::Form(name_policy(
            sample_workflow(purchase_form.object_id, reason_form.object_id, approval),
            "draft",
            purchases_acl,
        )),
    )
    .await?;
    crate::workflow::publish(db, sys, purchase.object_id, "1.0.0").await?;
    let purchases = tree::create_node(db, sys, root, "Purchases").await?.id;
    set(purchases, purchases_acl).await?;
    let takes = ["workflow-instance".to_string(), "form-data".to_string()];
    tree::set_types(db, sys, purchases, &takes, true, false).await?;
    let run = crate::runs::start(db, sys, purchases, purchase.object_id, "Desk for Sally").await?;
    let form: uuid::Uuid =
        sqlx::query_scalar("select main_form from workflow_runs where run_id = $1")
            .bind(run.object_id)
            .fetch_one(db)
            .await?;
    let sally = user("sally").await?;
    for o in [run.object_id, form] {
        crate::owners::set_owner(db, sys, o, sally).await?;
    }
    tree::set_content(
        db,
        sys,
        form,
        json!({ "requested_by": "sally", "amount": 349 }),
    )
    .await?;

    // Workflows with scripts: samples/scripts, explained in docs/scripts.md.
    let script = |name: &'static str, source: &'static str| async move {
        add(workflows, "workflow-script", name, text(source))
            .await
            .map(|l| l.object_id)
    };
    let not_own = script("Not on your own request", NOT_OWN).await?;
    // Requests: anyone files one, the Approval authority decides. A leave
    // request that needs the payroll moves under "Payroll", where Finance
    // decides; each side may switch to the other policy and to no other.
    let payroll_acl = acl(
        "Payroll",
        vec![
            ace(EVERYONE, &["read"]),
            ace(
                finance_g,
                &["read", "write", "approve", "accept-ownership", "hand-over"],
            ),
            ace(OWNER_ROLE, &["read"]),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    readable(payroll_acl).await?;
    let requests_acl = acl(
        "Requests",
        vec![
            ace(EVERYONE, &["read", "write"]),
            ace_to(
                approval,
                &["approve", "accept-ownership", "hand-over", "change-policy"],
                &[payroll_acl],
            ),
            ace(OWNER_ROLE, OWN),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    readable(requests_acl).await?;
    // Sent back from the payroll, a request is a draft under Requests again.
    sqlx::query(
        "update aces set rights = array_append(rights, 'change-policy'), policy_targets = array[$3::uuid] \
         where acl_id = $1 and principal_id = $2",
    )
    .bind(payroll_acl)
    .bind(finance_g)
    .bind(requests_acl)
    .execute(db)
    .await?;
    let requests = tree::create_node(db, sys, root, "Requests").await?.id;
    set(requests, requests_acl).await?;
    tree::set_types(db, sys, requests, &takes, true, false).await?;

    let expense_form = add(
        forms,
        "form-definition",
        "Expense claim",
        Content::Form(with_hidden(
            sample_form(
                "Expense claim",
                &[
                    "employee:Employee:person",
                    "*amount:Amount:money",
                    "category:Category:Travel|Meals|Lodging|Supplies|Other",
                    "*description:What for:textarea",
                    "receipt:Receipt attached:yes",
                    "approvals:Approved by:text",
                ],
            ),
            &["approvals"],
        )),
    )
    .await?;
    let expense = add(
        workflows,
        "workflow-definition",
        "Expense claim",
        Content::Form(name_policy(
            expense_workflow(
                expense_form.object_id,
                reason_form.object_id,
                script("Expense claim: submit", EXPENSE_SUBMIT).await?,
                script("Expense claim: approve", EXPENSE_APPROVE).await?,
                not_own,
                approval,
                finance_g,
            ),
            "draft",
            requests_acl,
        )),
    )
    .await?;
    crate::workflow::publish(db, sys, expense.object_id, "1.0.0").await?;

    let leave_form = add(
        forms,
        "form-definition",
        "Leave",
        Content::Form(with_hidden(
            sample_form(
                "Leave",
                &[
                    "employee:Employee:person",
                    "kind:Kind of leave:Annual|Sick|Unpaid|Parental",
                    "*first_day:First day:date",
                    "*last_day:Last day:date",
                    "days:Working days:number",
                    "note:Note:textarea",
                ],
            ),
            &["days"],
        )),
    )
    .await?;
    let leave = add(
        workflows,
        "workflow-definition",
        "Leave request",
        Content::Form(name_policy(
            name_policy(
                leave_workflow(
                    leave_form.object_id,
                    reason_form.object_id,
                    script("Leave request: submit", LEAVE_SUBMIT).await?,
                    script("Leave request: approve", LEAVE_APPROVE).await?,
                    not_own,
                    managers,
                    finance_g,
                ),
                "draft",
                requests_acl,
            ),
            "payroll",
            payroll_acl,
        )),
    )
    .await?;
    crate::workflow::publish(db, sys, leave.object_id, "1.0.0").await?;

    let invoice_form = add(
        forms,
        "form-definition",
        "Supplier invoice",
        Content::Form(with_hidden(
            sample_form(
                "Supplier invoice",
                &[
                    "*supplier:Supplier:text",
                    "*number:Invoice number:text",
                    "*amount:Amount:money",
                    "due:Due date:date",
                    "match_note:Matching:textarea",
                    "approved_by:Approved by:text",
                ],
            ),
            &["match_note", "approved_by"],
        )),
    )
    .await?;
    let invoices_acl = acl(
        "Supplier invoices",
        vec![
            // Relate: matching relates the invoice to the orders it bills.
            ace(
                finance_g,
                &[
                    "read",
                    "write",
                    "approve",
                    "accept-ownership",
                    "hand-over",
                    "relate",
                ],
            ),
            // Write too: the approval script signs the invoice's main form.
            ace(
                managers,
                &["read", "write", "approve", "accept-ownership", "hand-over"],
            ),
            ace(OWNER_ROLE, OWN),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    readable(invoices_acl).await?;
    let invoice_wf = add(
        workflows,
        "workflow-definition",
        "Supplier invoice",
        Content::Form(name_policy(
            invoice_workflow(
                invoice_form.object_id,
                reason_form.object_id,
                script("Supplier invoice: match", INVOICE_MATCH).await?,
                script("Supplier invoice: clarified", INVOICE_CLARIFIED).await?,
                script("Supplier invoice: approve", INVOICE_APPROVE).await?,
                not_own,
                approval,
                managers,
            ),
            "received",
            invoices_acl,
        )),
    )
    .await?;
    crate::workflow::publish(db, sys, invoice_wf.object_id, "1.0.0").await?;
    // The tests of the scripts, next to them: samples/tests, explained in
    // docs/script-tests.md. Each sample shows another way of testing.
    for (name, source) in SCRIPT_TESTS {
        add(workflows, crate::script_test::TYPE, name, text(source)).await?;
    }
    let supplier_invoices = tree::create_node(db, sys, finance, "Supplier invoices")
        .await?
        .id;
    set(supplier_invoices, invoices_acl).await?;
    tree::set_types(db, sys, supplier_invoices, &takes, true, false).await?;

    // A run of each, started by the people they are from.
    let as_user = |name: &'static str| async move {
        let id = user(name).await?;
        Actor::user(db, id).await.map_err(anyhow::Error::from)
    };
    let main_form = |run: uuid::Uuid| async move {
        sqlx::query_scalar::<_, uuid::Uuid>("select main_form from workflow_runs where run_id = $1")
            .bind(run)
            .fetch_one(db)
            .await
    };
    let saul = as_user("saul").await?;
    let r = crate::runs::start(db, &saul, requests, expense.object_id, "Trade fair Vienna").await?;
    tree::set_content(
        db,
        &saul,
        main_form(r.object_id).await?,
        json!({
            "amount": 1840, "category": "Travel", "receipt": true,
            "description": "Train, hotel and fair tickets for the trade fair in Vienna"
        }),
    )
    .await?;
    let peter = as_user("peter").await?;
    let r =
        crate::runs::start(db, &peter, requests, leave.object_id, "Leave peter January").await?;
    tree::set_content(
        db,
        &peter,
        main_form(r.object_id).await?,
        json!({
            "kind": "Annual", "first_day": "2027-01-04", "last_day": "2027-01-15"
        }),
    )
    .await?;
    let frank = as_user("frank").await?;
    let r = crate::runs::start(
        db,
        &frank,
        supplier_invoices,
        invoice_wf.object_id,
        "Office Depot 2026-3317",
    )
    .await?;
    tree::set_content(
        db,
        &frank,
        main_form(r.object_id).await?,
        json!({
            "supplier": "Office Depot", "number": "2026-3317", "amount": 349, "due": "2027-01-31"
        }),
    )
    .await?;
    // It matches Sally's purchase request.
    crate::runs::attach(db, sys, r.object_id, form).await?;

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
    // Sales sees this leaf, but the invoice itself is Finance's: sophie sees the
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
    // Managers keep the department groups up to date; the others only see them.
    let managed = acl(
        "Managers edit groups",
        vec![
            ace(EVERYONE, &["read"]),
            ace(managers, &["read", "write"]),
            ace(ADMINISTRATORS, ALL),
        ],
    )
    .await?;
    let rows: Vec<(uuid::Uuid, String, String)> = sqlx::query_as(
        "select object_id, kind::text, name from principals where kind <> 'user' order by name",
    )
    .fetch_all(db)
    .await?;
    for (object_id, kind, name) in rows {
        let node = if kind == "role" {
            roles_node
        } else {
            groups_node
        };
        tree::link_object(db, sys, node, object_id, None).await?;
        // Everyone may see who is in a group; Administrators change it, and
        // Managers change the department groups.
        let policy = if matches!(name.as_str(), "Sales" | "Finance" | "Production") {
            managed
        } else {
            everyone_reads
        };
        access::set_acl(db, sys, Target::Object, object_id, policy, false).await?;
    }

    // Everyone reads the policies: whoever may change who has access to a
    // thing must be able to see the policies to choose from. Administrators
    // still change them.
    access::set_acl(
        db,
        sys,
        Target::Node,
        policies.root_id,
        everyone_reads,
        true,
    )
    .await?;
    let all_acls: Vec<uuid::Uuid> = sqlx::query_scalar("select id from objects where kind = 'acl'")
        .fetch_all(db)
        .await?;
    for id in all_acls {
        access::set_acl(db, sys, Target::Object, id, everyone_reads, false).await?;
    }

    // Each department has two policies of its own, in a folder of its own
    // under Access policies:
    //   "G public":  G does anything, everyone else reads;
    //   "G private": G does anything, nobody else gets in.
    // The folder and both policies are under "G public", so the department
    // manages its own policies and makes new ones in its folder.
    const EVERYTHING: &[&str] = &[
        "read",
        "write",
        "delete",
        "change-policy",
        "hand-over",
        "accept-ownership",
    ];
    let mut public_of = std::collections::HashMap::new();
    let mut folder_of = std::collections::HashMap::new();
    for dept in ["Sales", "Finance", "Managers", "Production"] {
        let g = group(dept).await?;
        let folder = tree::create_node(db, sys, policies.root_id, dept).await?.id;
        let make = |name: String, aces: Vec<Ace>| async move {
            tree::add_object(db, sys, folder, "acl", &name, Content::Acl(aces))
                .await
                .map(|l| l.object_id)
        };
        let public = make(
            format!("{dept} public"),
            vec![
                ace(g, EVERYTHING),
                ace(EVERYONE, &["read"]),
                ace(ADMINISTRATORS, ALL),
            ],
        )
        .await?;
        let private = make(
            format!("{dept} private"),
            vec![ace(g, EVERYTHING), ace(ADMINISTRATORS, ALL)],
        )
        .await?;
        access::set_acl(db, sys, Target::Node, folder, public, true).await?;
        for id in [public, private] {
            access::set_acl(db, sys, Target::Object, id, public, false).await?;
        }
        public_of.insert(dept, public);
        folder_of.insert(dept, folder);
    }

    // Production's own corner of the company.
    let prod = tree::create_node(db, sys, root, "Production").await?.id;
    access::set_acl(db, sys, Target::Node, prod, public_of["Production"], false).await?;

    // Finance may switch what "Finance team" controls, but only to its own
    // policies: those in Access policies / Finance.
    sqlx::query(
        "update aces set rights = array_append(rights, 'change-policy'), policy_targets = array[$3::uuid] \
         where acl_id = $1 and principal_id = $2 and not 'change-policy' = any(rights)",
    )
    .bind(finance_acl)
    .bind(finance_g)
    .bind(folder_of["Finance"])
    .execute(db)
    .await?;
    add(
        prod,
        "note",
        "Bill of materials: Desk",
        text("Desk top, 4 legs, 16 screws, 1 manual."),
    )
    .await?;

    tracing::info!("sample trees created: Access policies, Company, Customers and People");
    Ok(())
}

/// A purchase request: submitted, then approved, rejected or sent back by
/// the Approval authority.
fn sample_workflow(
    form: uuid::Uuid,
    reason: uuid::Uuid,
    approval: uuid::Uuid,
) -> serde_json::Value {
    let ok = json!([{ "key": "ok", "title": "OK" }]);
    json!({
        "title": "Purchase approval",
        "description": "Someone asks for a purchase, the Approval authority decides.",
        "form": form,
        "start": "draft",
        "states": [
            { "key": "draft", "title": "Draft", "x": 40, "y": 160 },
            { "key": "waiting", "title": "Waiting for approval", "handover": approval, "x": 310, "y": 160 },
            { "key": "approved", "title": "Approved", "x": 600, "y": 60 },
            { "key": "rejected", "title": "Rejected", "x": 600, "y": 260 }
        ],
        "actions": [
            { "key": "submit", "title": "Submit", "right": "write", "states": ["draft"], "results": ok },
            { "key": "approve", "title": "Approve", "right": "approve", "states": ["waiting"], "results": ok },
            { "key": "reject", "title": "Reject", "right": "approve", "form": reason, "states": ["waiting"], "results": ok },
            { "key": "send_back", "title": "Send back", "right": "approve", "form": reason, "states": ["waiting"], "results": ok }
        ],
        "transitions": [
            { "state": "draft", "action": "submit", "result": "ok", "to": "waiting" },
            { "state": "waiting", "action": "approve", "result": "ok", "to": "approved" },
            { "state": "waiting", "action": "reject", "result": "ok", "to": "rejected" },
            { "state": "waiting", "action": "send_back", "result": "ok", "to": "draft" }
        ]
    })
}

const NOT_OWN: &str = include_str!("../samples/scripts/not-own.star");
const EXPENSE_SUBMIT: &str = include_str!("../samples/scripts/expense-submit.star");
const EXPENSE_APPROVE: &str = include_str!("../samples/scripts/expense-approve.star");
const LEAVE_SUBMIT: &str = include_str!("../samples/scripts/leave-submit.star");
const LEAVE_APPROVE: &str = include_str!("../samples/scripts/leave-approve.star");
const INVOICE_MATCH: &str = include_str!("../samples/scripts/invoice-match.star");
const INVOICE_CLARIFIED: &str = include_str!("../samples/scripts/invoice-clarified.star");
const INVOICE_APPROVE: &str = include_str!("../samples/scripts/invoice-approve.star");
/// The sample tests, by the name they get, in the order to read them.
pub const SCRIPT_TESTS: [(&str, &str); 8] = [
    (
        "Not on your own request, tests",
        include_str!("../samples/tests/not-own.test.star"),
    ),
    (
        "Expense claim: submit, tests",
        include_str!("../samples/tests/expense-submit.test.star"),
    ),
    (
        "Expense claim: approve, tests",
        include_str!("../samples/tests/expense-approve.test.star"),
    ),
    (
        "Leave request: submit, tests",
        include_str!("../samples/tests/leave-submit.test.star"),
    ),
    (
        "Leave request: approve, tests",
        include_str!("../samples/tests/leave-approve.test.star"),
    ),
    (
        "Supplier invoice: match, tests",
        include_str!("../samples/tests/invoice-match.test.star"),
    ),
    (
        "Supplier invoice: clarified, tests",
        include_str!("../samples/tests/invoice-clarified.test.star"),
    ),
    (
        "Supplier invoice: approve, tests",
        include_str!("../samples/tests/invoice-approve.test.star"),
    ),
];

/// Makes fields hidden until a workflow shows them: adds `X_visible`.
fn with_hidden(mut form: serde_json::Value, keys: &[&str]) -> serde_json::Value {
    for k in keys {
        let title = form["properties"][k]["title"]
            .as_str()
            .unwrap_or(k)
            .to_string();
        form["properties"][format!("{k}_visible")] = json!({
            "type": "boolean", "default": false, "title": format!("{title}: visible"),
            "x-technical": true
        });
    }
    form
}

/// An entry giving change-policy, towards the policies listed only.
fn ace_to(principal: uuid::Uuid, rights: &[&str], targets: &[uuid::Uuid]) -> Ace {
    let mut a = ace(principal, rights);
    a.policy_targets = Some(targets.to_vec());
    a
}

/// Makes a step into `state` put the run under `policy`.
fn name_policy(mut wf: serde_json::Value, state: &str, policy: uuid::Uuid) -> serde_json::Value {
    for s in wf["states"].as_array_mut().into_iter().flatten() {
        if s["key"] == state {
            s["policy"] = json!(policy);
        }
    }
    wf
}

fn state(key: &str, title: &str, x: i32, y: i32) -> serde_json::Value {
    json!({ "key": key, "title": title, "x": x, "y": y })
}

/// `(state, action, result, to)` as transitions.
fn transitions(t: &[(&str, &str, &str, &str)]) -> serde_json::Value {
    t.iter()
        .map(|(s, a, r, to)| json!({ "state": s, "action": a, "result": r, "to": to }))
        .collect()
}

fn results(keys: &[(&str, &str)]) -> serde_json::Value {
    keys.iter()
        .map(|(k, t)| json!({ "key": k, "title": t }))
        .collect()
}

/// An expense claim: approved at once when small, by the Approval authority
/// up to 1,000 EUR, by Finance above, by two people of Finance above 5,000.
fn expense_workflow(
    form: uuid::Uuid,
    reason: uuid::Uuid,
    submit: uuid::Uuid,
    approve: uuid::Uuid,
    not_own: uuid::Uuid,
    approval: uuid::Uuid,
    finance: uuid::Uuid,
) -> serde_json::Value {
    let ok = results(&[("ok", "OK")]);
    let mut waiting = state("waiting", "Waiting for approval", 290, 60);
    waiting["handover"] = json!(approval);
    waiting["handover_all"] = json!(true);
    let mut check = state("finance", "Finance check", 290, 380);
    check["handover"] = json!(finance);
    check["handover_all"] = json!(true);
    json!({
        "title": "Expense claim",
        "description": "Small claims with a receipt are approved at once; larger ones by the Approval authority, then Finance; the largest by two people of Finance.",
        "form": form,
        "start": "draft",
        "states": [
            state("draft", "Draft", 20, 220), waiting, check,
            state("approved", "Approved", 580, 60), state("rejected", "Rejected", 580, 380)
        ],
        "actions": [
            { "key": "submit", "title": "Submit", "right": "write", "script": submit, "states": ["draft"],
              "results": results(&[("ok", "To approval"), ("auto", "Approved at once")]) },
            { "key": "approve", "title": "Approve", "right": "approve", "script": approve, "states": ["waiting", "finance"],
              "results": results(&[("approved", "Approved"), ("finance", "To Finance"), ("more", "One more approval")]) },
            { "key": "reject", "title": "Reject", "right": "approve", "script": not_own, "form": reason,
              "states": ["waiting", "finance"], "results": ok },
            { "key": "send_back", "title": "Send back", "right": "approve", "script": not_own, "form": reason,
              "states": ["waiting", "finance"], "results": ok }
        ],
        "transitions": transitions(&[
            ("draft", "submit", "ok", "waiting"),
            ("draft", "submit", "auto", "approved"),
            ("waiting", "approve", "approved", "approved"),
            ("waiting", "approve", "finance", "finance"),
            ("waiting", "approve", "more", "waiting"),
            ("finance", "approve", "approved", "approved"),
            ("finance", "approve", "finance", "finance"),
            ("finance", "approve", "more", "finance"),
            ("waiting", "reject", "ok", "rejected"),
            ("finance", "reject", "ok", "rejected"),
            ("waiting", "send_back", "ok", "draft"),
            ("finance", "send_back", "ok", "draft"),
        ])
    })
}

/// A leave request: to a manager the requester picks; unpaid or long leave
/// to Finance as well, for the payroll.
fn leave_workflow(
    form: uuid::Uuid,
    reason: uuid::Uuid,
    submit: uuid::Uuid,
    approve: uuid::Uuid,
    not_own: uuid::Uuid,
    managers: uuid::Uuid,
    finance: uuid::Uuid,
) -> serde_json::Value {
    let ok = results(&[("ok", "OK")]);
    let mut manager = state("manager", "With the manager", 290, 60);
    manager["handover"] = json!(managers);
    let mut payroll = state("payroll", "Payroll check", 290, 380);
    payroll["handover"] = json!(finance);
    payroll["handover_all"] = json!(true);
    json!({
        "title": "Leave request",
        "description": "The requester picks a manager; unpaid leave and leave of more than 10 working days go to Finance too.",
        "form": form,
        "start": "draft",
        "states": [
            state("draft", "Draft", 20, 220), manager, payroll,
            state("approved", "Approved", 580, 60), state("rejected", "Rejected", 580, 380)
        ],
        "actions": [
            { "key": "submit", "title": "Submit", "right": "write", "script": submit, "states": ["draft"], "results": ok },
            { "key": "approve", "title": "Approve", "right": "approve", "script": approve, "states": ["manager", "payroll"],
              "results": results(&[("approved", "Approved"), ("payroll", "To payroll")]) },
            { "key": "reject", "title": "Reject", "right": "approve", "script": not_own, "form": reason,
              "states": ["manager", "payroll"], "results": ok },
            { "key": "send_back", "title": "Send back", "right": "approve", "script": not_own, "form": reason,
              "states": ["manager", "payroll"], "results": ok }
        ],
        "transitions": transitions(&[
            ("draft", "submit", "ok", "manager"),
            ("manager", "approve", "approved", "approved"),
            ("manager", "approve", "payroll", "payroll"),
            ("payroll", "approve", "approved", "approved"),
            ("payroll", "approve", "payroll", "payroll"),
            ("manager", "reject", "ok", "rejected"),
            ("payroll", "reject", "ok", "rejected"),
            ("manager", "send_back", "ok", "draft"),
            ("payroll", "send_back", "ok", "draft"),
        ])
    })
}

/// A supplier invoice: matched against the attached order, clarified with
/// the supplier when it differs (escalated the third time), then approved
/// by someone other than who matched it.
#[allow(clippy::too_many_arguments)]
fn invoice_workflow(
    form: uuid::Uuid,
    reason: uuid::Uuid,
    matcher: uuid::Uuid,
    clarified: uuid::Uuid,
    approve: uuid::Uuid,
    not_own: uuid::Uuid,
    approval: uuid::Uuid,
    managers: uuid::Uuid,
) -> serde_json::Value {
    let ok = results(&[("ok", "OK")]);
    let mut waiting = state("approval", "Waiting for approval", 290, 60);
    waiting["handover"] = json!(approval);
    waiting["handover_all"] = json!(true);
    let mut escalated = state("escalated", "Escalated", 290, 400);
    escalated["handover"] = json!(managers);
    escalated["handover_all"] = json!(true);
    json!({
        "title": "Supplier invoice",
        "description": "Matched against the order attached to it; differences are clarified, the third time escalated; then approved by someone who did not match it.",
        "form": form,
        "start": "received",
        "states": [
            state("received", "Received", 20, 60), state("clarify", "Clarifying", 20, 400), waiting, escalated,
            state("approved", "Approved for payment", 580, 60), state("rejected", "Rejected", 580, 400)
        ],
        "actions": [
            { "key": "match", "title": "Match with the order", "right": "write", "script": matcher, "states": ["received"],
              "results": results(&[("matched", "Matches"), ("mismatch", "Differs")]) },
            { "key": "clarified", "title": "Clarified", "right": "write", "script": clarified, "form": reason,
              "states": ["clarify"], "results": results(&[("ok", "Match again"), ("escalate", "Escalate")]) },
            { "key": "approve", "title": "Approve for payment", "right": "approve", "script": approve,
              "states": ["approval", "escalated"], "results": ok },
            { "key": "reject", "title": "Reject", "right": "approve", "script": not_own, "form": reason,
              "states": ["approval", "escalated"], "results": ok }
        ],
        "transitions": transitions(&[
            ("received", "match", "matched", "approval"),
            ("received", "match", "mismatch", "clarify"),
            ("clarify", "clarified", "ok", "received"),
            ("clarify", "clarified", "escalate", "escalated"),
            ("approval", "approve", "ok", "approved"),
            ("escalated", "approve", "ok", "approved"),
            ("approval", "reject", "ok", "rejected"),
            ("escalated", "reject", "ok", "rejected"),
        ])
    })
}

/// Sample form definitions by area. A field is `key:Title:kind`, where kind is
/// text, textarea, number, money, date, email, yes (a checkbox) or a list of
/// choices separated by `|`. A leading `*` marks a required field.
/// A form's name and its fields.
type SampleForm = (&'static str, &'static [&'static str]);

const SAMPLE_FORMS: &[(&str, &[SampleForm])] = &[
    (
        "Human resources",
        &[
            (
                "Leave request",
                &[
                    "*employee:Employee:text",
                    "*from:First day:date",
                    "*to:Last day:date",
                    "kind:Kind of leave:Annual|Sick|Unpaid|Parental",
                    "note:Note:textarea",
                ],
            ),
            (
                "Overtime claim",
                &[
                    "*employee:Employee:text",
                    "*date:Date:date",
                    "*hours:Hours:number",
                    "reason:Reason:textarea",
                ],
            ),
            (
                "New hire onboarding",
                &[
                    "*name:Full name:text",
                    "*start:Start date:date",
                    "*role:Role:text",
                    "email:Private email:email",
                    "laptop:Needs a laptop:yes",
                ],
            ),
            (
                "Exit interview",
                &[
                    "*name:Employee:text",
                    "last:Last day:date",
                    "reason:Main reason for leaving:Pay|Career|Management|Relocation|Other",
                    "comments:Comments:textarea",
                ],
            ),
            (
                "Training request",
                &[
                    "*employee:Employee:text",
                    "*course:Course:text",
                    "cost:Cost:money",
                    "date:Date:date",
                ],
            ),
            (
                "Performance review",
                &[
                    "*employee:Employee:text",
                    "*period:Period:text",
                    "rating:Rating:Below|Meets|Exceeds",
                    "goals:Goals for next period:textarea",
                ],
            ),
            (
                "Home office request",
                &[
                    "*employee:Employee:text",
                    "days:Days per week:number",
                    "from:From:date",
                ],
            ),
            (
                "Address change",
                &[
                    "*employee:Employee:text",
                    "*address:New address:textarea",
                    "from:Valid from:date",
                ],
            ),
        ],
    ),
    (
        "Finance",
        &[
            (
                "Expense report",
                &[
                    "*employee:Employee:text",
                    "*date:Date:date",
                    "*amount:Amount:money",
                    "category:Category:Travel|Meals|Lodging|Supplies|Other",
                    "receipt:Receipt attached:yes",
                ],
            ),
            (
                "Travel advance",
                &[
                    "*employee:Employee:text",
                    "*trip:Trip:text",
                    "*amount:Amount:money",
                    "depart:Departure:date",
                ],
            ),
            (
                "Invoice approval",
                &[
                    "*supplier:Supplier:text",
                    "*number:Invoice number:text",
                    "*amount:Amount:money",
                    "due:Due date:date",
                ],
            ),
            (
                "Budget change",
                &[
                    "*department:Department:text",
                    "*amount:Change:money",
                    "reason:Reason:textarea",
                ],
            ),
            (
                "Credit note request",
                &[
                    "*customer:Customer:text",
                    "*invoice:Invoice:text",
                    "*amount:Amount:money",
                    "reason:Reason:textarea",
                ],
            ),
            (
                "New supplier",
                &[
                    "*name:Company name:text",
                    "vat:VAT number:text",
                    "iban:IBAN:text",
                    "email:Billing email:email",
                ],
            ),
            (
                "Petty cash",
                &[
                    "*employee:Employee:text",
                    "*amount:Amount:money",
                    "purpose:Purpose:text",
                ],
            ),
            (
                "Write-off request",
                &[
                    "*asset:Asset:text",
                    "value:Book value:money",
                    "reason:Reason:textarea",
                ],
            ),
        ],
    ),
    (
        "Procurement",
        &[
            (
                "Supplier evaluation",
                &[
                    "*supplier:Supplier:text",
                    "quality:Quality:Poor|Fair|Good|Excellent",
                    "delivery:Delivery:Poor|Fair|Good|Excellent",
                    "notes:Notes:textarea",
                ],
            ),
            (
                "Request for quotation",
                &[
                    "*item:Item:text",
                    "*quantity:Quantity:number",
                    "needed:Needed by:date",
                    "spec:Specification:textarea",
                ],
            ),
            (
                "Contract renewal",
                &[
                    "*contract:Contract:text",
                    "*ends:Ends on:date",
                    "renew:Renew:yes",
                    "value:Yearly value:money",
                ],
            ),
            (
                "Goods receipt",
                &[
                    "*order:Order number:text",
                    "*received:Received on:date",
                    "complete:Complete delivery:yes",
                    "issues:Issues:textarea",
                ],
            ),
            (
                "Return to supplier",
                &[
                    "*supplier:Supplier:text",
                    "*item:Item:text",
                    "quantity:Quantity:number",
                    "reason:Reason:Damaged|Wrong item|Late|Other",
                ],
            ),
        ],
    ),
    (
        "IT",
        &[
            (
                "Access request",
                &[
                    "*user:User:text",
                    "*system:System:ERP|CRM|Email|VPN|File share",
                    "level:Level:Read|Write|Admin",
                    "until:Until:date",
                ],
            ),
            (
                "Hardware request",
                &[
                    "*user:User:text",
                    "*item:Item:Laptop|Monitor|Phone|Headset|Other",
                    "reason:Reason:textarea",
                ],
            ),
            (
                "Incident report",
                &[
                    "*reporter:Reported by:text",
                    "*when:When:date",
                    "severity:Severity:Low|Medium|High|Critical",
                    "*what:What happened:textarea",
                ],
            ),
            (
                "Software install",
                &[
                    "*user:User:text",
                    "*software:Software:text",
                    "licence:Licence needed:yes",
                ],
            ),
            (
                "Change request",
                &[
                    "*title:Title:text",
                    "*system:System:text",
                    "planned:Planned for:date",
                    "risk:Risk:Low|Medium|High",
                    "rollback:Rollback plan:textarea",
                ],
            ),
            ("Password reset", &["*user:User:text", "system:System:text"]),
        ],
    ),
    (
        "Sales",
        &[
            (
                "Customer registration",
                &[
                    "*name:Company name:text",
                    "vat:VAT number:text",
                    "contact:Contact person:text",
                    "email:Email:email",
                ],
            ),
            (
                "Discount approval",
                &[
                    "*customer:Customer:text",
                    "*discount:Discount (%):number",
                    "deal:Deal value:money",
                    "reason:Reason:textarea",
                ],
            ),
            (
                "Sales visit report",
                &[
                    "*customer:Customer:text",
                    "*date:Date:date",
                    "outcome:Outcome:Order|Follow-up|No interest",
                    "notes:Notes:textarea",
                ],
            ),
            (
                "Lead qualification",
                &[
                    "*company:Company:text",
                    "budget:Budget:money",
                    "decision:Decision by:date",
                    "fit:Fit:Poor|Fair|Good",
                ],
            ),
            (
                "Complaint",
                &[
                    "*customer:Customer:text",
                    "*date:Date:date",
                    "*complaint:Complaint:textarea",
                    "refund:Refund requested:yes",
                ],
            ),
        ],
    ),
    (
        "Facilities",
        &[
            (
                "Meeting room booking",
                &[
                    "*room:Room:Aurora|Borealis|Cosmos|Delta",
                    "*date:Date:date",
                    "people:People:number",
                ],
            ),
            (
                "Maintenance request",
                &[
                    "*location:Location:text",
                    "*problem:Problem:textarea",
                    "urgent:Urgent:yes",
                ],
            ),
            (
                "Parking permit",
                &[
                    "*employee:Employee:text",
                    "*plate:Licence plate:text",
                    "from:From:date",
                ],
            ),
            (
                "Key request",
                &["*employee:Employee:text", "*door:Door or area:text"],
            ),
            (
                "Visitor registration",
                &[
                    "*visitor:Visitor:text",
                    "company:Company:text",
                    "*date:Date:date",
                    "host:Host:text",
                ],
            ),
        ],
    ),
    (
        "Quality and legal",
        &[
            (
                "Non-conformity report",
                &[
                    "*product:Product:text",
                    "*found:Found on:date",
                    "*description:Description:textarea",
                    "action:Corrective action:textarea",
                ],
            ),
            (
                "Audit finding",
                &[
                    "*audit:Audit:text",
                    "severity:Severity:Minor|Major|Critical",
                    "*finding:Finding:textarea",
                    "due:Fix by:date",
                ],
            ),
            (
                "NDA request",
                &[
                    "*party:Other party:text",
                    "purpose:Purpose:textarea",
                    "mutual:Mutual:yes",
                ],
            ),
            (
                "Data protection request",
                &[
                    "*person:Data subject:text",
                    "*kind:Request:Access|Correction|Deletion|Portability",
                    "received:Received on:date",
                ],
            ),
            (
                "Safety incident",
                &[
                    "*where:Where:text",
                    "*when:When:date",
                    "injured:Anyone injured:yes",
                    "*what:What happened:textarea",
                ],
            ),
        ],
    ),
];

/// Builds a form definition from the compact field list of SAMPLE_FORMS.
fn sample_form(title: &str, fields: &[&str]) -> serde_json::Value {
    let mut props = serde_json::Map::new();
    let (mut order, mut required) = (Vec::new(), Vec::new());
    for f in fields {
        let (req, f) = match f.strip_prefix('*') {
            Some(rest) => (true, rest),
            None => (false, *f),
        };
        let mut parts = f.splitn(3, ':');
        let (key, label, kind) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        let p = match kind {
            "text" => json!({ "title": label, "type": "string" }),
            "textarea" => {
                json!({ "title": label, "type": "string", "x-ui": { "widget": "textarea" } })
            }
            "number" => json!({ "title": label, "type": "number" }),
            "money" => {
                json!({ "title": label, "type": "number", "multipleOf": 0.01, "x-ui": { "widget": "money", "currency": "EUR" } })
            }
            "date" => json!({ "title": label, "type": "string", "format": "date" }),
            "email" => json!({ "title": label, "type": "string", "format": "email" }),
            "yes" => json!({ "title": label, "type": "boolean" }),
            // Anyone: a person of the group Everyone.
            "person" => json!({
                "title": label, "type": "string", "format": "x-user-ref",
                "x-group": EVERYONE.to_string(), "x-ui": { "widget": "person" }
            }),
            choices => {
                json!({ "title": label, "type": "string", "enum": choices.split('|').collect::<Vec<_>>() })
            }
        };
        props.insert(key.to_string(), p);
        order.push(key);
        if req {
            required.push(key);
        }
    }
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": title, "type": "object", "properties": props,
        "required": required, "x-order": order, "additionalProperties": false
    })
}
