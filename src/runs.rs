//! Workflow runs: starting one, performing steps, attachments and history.
//!
//! A run follows the newest published version of the major version it was
//! started with. A step is done by a user with that user's rights; the
//! workflow has none of its own. See `docs/workflow.md`.

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    access::{self, Actor, READ, WRITE, has, need},
    error::{AppError, AppResult},
    owners,
    script::{self, Function},
    tree::{self, object_rights},
    workflow::{self, Action, Definition, Version},
};

/// Where a run stands, with the definition it follows now.
struct Run {
    id: Uuid,
    workflow: Uuid,
    state: String,
    step: i32,
    main_form: Uuid,
    version: Version,
    frozen: Value,
    def: Definition,
}

impl Run {
    /// The actions offered in the run's state; none means it is finished.
    fn offered(&self) -> impl Iterator<Item = &Action> {
        self.def.actions_in(&self.state)
    }

    fn finished(&self) -> bool {
        self.offered().next().is_none()
    }
}

pub async fn is_run(db: &PgPool, id: Uuid) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar("select exists (select 1 from workflow_runs where run_id = $1)")
            .bind(id)
            .fetch_one(db)
            .await?,
    )
}

async fn load(db: &PgPool, id: Uuid) -> AppResult<Run> {
    let row: Option<(Uuid, i32, String, i32, Uuid)> = sqlx::query_as(
        "select workflow_id, major, state, step, main_form from workflow_runs where run_id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let (workflow, major, state, step, main_form) =
        row.ok_or_else(|| AppError::BadRequest("that object is not a workflow run".into()))?;
    let (version, frozen) = workflow::newest(db, workflow, Some(major))
        .await?
        .ok_or_else(|| AppError::Conflict("the workflow of this run has no version".into()))?;
    let def = workflow::parse(&frozen)?;
    Ok(Run {
        id,
        workflow,
        state,
        step,
        main_form,
        version,
        frozen,
        def,
    })
}

/// One row of `workflow_steps`, about to be written.
#[derive(Default)]
struct NewStep<'a> {
    action: &'a str,
    result: &'a str,
    to: &'a str,
    input: Option<&'a Value>,
    input_form: Option<&'a Value>,
    automatic: bool,
    handed_to: Option<&'a str>,
    /// What the script said with `explain` while choosing the result.
    explained: Vec<String>,
    /// The relations the script made and removed, as the history keeps
    /// them.
    relations: Vec<Value>,
    /// The policy the state entered names, and the objects (of the run and
    /// its main form) not under it yet, which the step puts under it.
    policy: Option<(Uuid, Vec<Uuid>)>,
}

/// Moves the run on and records the step, if the run is still where `run`
/// says it is; false when someone else was faster.
async fn advance(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    who: &Actor,
    by: &str,
    run: &Run,
    s: NewStep<'_>,
) -> AppResult<bool> {
    // The lock is held to the end of the transaction, so steps of one run
    // follow each other.
    let now: (String, i32) =
        sqlx::query_as("select state, step from workflow_runs where run_id = $1 for update")
            .bind(run.id)
            .fetch_one(&mut **tx)
            .await?;
    let (v, _) = workflow::newest(&mut **tx, run.workflow, Some(run.version.major))
        .await?
        .ok_or_else(|| AppError::Conflict("the workflow of this run has no version".into()))?;
    if now != (run.state.clone(), run.step) || v != run.version {
        return Ok(false);
    }
    sqlx::query("update workflow_runs set state = $2, step = step + 1 where run_id = $1")
        .bind(run.id)
        .bind(s.to)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "insert into workflow_steps (run_id, step, user_id, by_name, version, from_state, \
         action, result, to_state, input, input_form, automatic, handed_to, policy_id, explained, \
         relations) \
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
    )
    .bind(run.id)
    .bind(run.step + 1)
    .bind(who.user_id)
    .bind(by)
    .bind(run.version.to_string())
    .bind(&run.state)
    .bind(s.action)
    .bind(s.result)
    .bind(s.to)
    .bind(s.input)
    .bind(s.input_form)
    .bind(s.automatic)
    .bind(s.handed_to)
    .bind(s.policy.as_ref().map(|(p, _)| *p))
    .bind(&s.explained)
    .bind(Value::Array(s.relations))
    .execute(&mut **tx)
    .await?;
    if let Some((policy, objects)) = &s.policy {
        sqlx::query("update objects set acl_id = $2 where id = any($1)")
            .bind(objects)
            .bind(policy)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query("update objects set updated_at = now() where id = $1")
        .bind(run.id)
        .execute(&mut **tx)
        .await?;
    Ok(true)
}

/// The policy a step of `action` into `to` gives the run and its main form,
/// with those of the two not under it yet; refused unless the user could
/// put each of them under it by hand. Staying in a state changes nothing.
async fn policy_switch(
    db: &PgPool,
    who: &Actor,
    run: &Run,
    to: &str,
    action: &str,
) -> AppResult<Option<(Uuid, Vec<Uuid>)>> {
    let Some(policy) = run.def.policy(to).filter(|_| to != run.state) else {
        return Ok(None);
    };
    let now: Vec<(Uuid, Uuid)> =
        sqlx::query_as("select id, acl_id from objects where id = any($1)")
            .bind([run.id, run.main_form])
            .fetch_all(db)
            .await?;
    let mut change = Vec::new();
    for (object, acl) in now {
        if acl == policy {
            continue;
        }
        if let Err(e) = access::may_set_acl(db, who, access::Target::Object, object, policy).await {
            return Err(AppError::Forbidden(format!(
                "“{action}” leads to “{}”, which puts the run under the policy {}; {}",
                run.def.state_title(to),
                access::policy_label(db, who, policy).await?,
                switch_reason(&e)
            )));
        }
        change.push(object);
    }
    Ok((!change.is_empty()).then_some((policy, change)))
}

/// Why a policy may not be switched, as the end of a sentence.
fn switch_reason(e: &AppError) -> String {
    match e {
        AppError::NotFound(m) if m.contains("policy") => "you may not read that policy".into(),
        AppError::NotFound(_) => "you may not see the run or its form".into(),
        AppError::Forbidden(m) => m.clone(),
        e => e.to_string(),
    }
}

/// Loads a run, first performing a due epsilon action in a transaction of
/// its own. There is at most one: they do not chain.
async fn settled(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Run> {
    let run = load(db, id).await?;
    let Some(e) = run.offered().find(|a| a.epsilon) else {
        return Ok(run);
    };
    let result = e.first_result();
    let Some(to) = run.def.next(&run.state, &e.key, result) else {
        return Ok(run);
    };
    // An automatic step switches the policy like any other, on behalf of
    // the user it happens for; one who may not waits for one who may.
    let Ok(policy) = policy_switch(db, who, &run, to, &e.title).await else {
        return Ok(run);
    };
    let by = who.signature(db).await?;
    let mut tx = db.begin().await?;
    let step = NewStep {
        action: &e.key,
        result,
        to,
        automatic: true,
        policy,
        ..Default::default()
    };
    // When someone else was faster, they did the same.
    if advance(&mut tx, who, &by, &run, step).await? {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    load(db, id).await
}

/// Starts a run of a workflow in a folder: the run and its empty main form
/// are placed there, with the folder's policy. Needs write on the folder and
/// read on the workflow. When the start state names a policy, the run and
/// its form get that one instead, which the starter must be allowed to do
/// under the folder's policy, as the owner they become.
pub async fn start(
    db: &PgPool,
    who: &Actor,
    node_id: Uuid,
    workflow_id: Uuid,
    name: &str,
) -> AppResult<tree::Leaf> {
    let name = tree::clean_name(name)?;
    let n = tree::node(db, who, node_id).await?;
    need(&n.rights, WRITE, "put things into this folder")?;
    object_rights(db, who, workflow_id)
        .await
        .map_err(|_| AppError::BadRequest("there is no such workflow you may read".into()))?;
    let (version, frozen) = workflow::newest(db, workflow_id, None)
        .await?
        .ok_or_else(|| {
            AppError::BadRequest("this workflow is not published yet, so it cannot be run".into())
        })?;
    let def = workflow::parse(&frozen)?;
    let (Some(form), Some(state)) = (def.form, def.start.as_deref()) else {
        return Err(AppError::BadRequest(
            "this workflow has no main form or no start state".into(),
        ));
    };
    let form_title: Option<String> = sqlx::query_scalar(
        "select coalesce(nullif(btrim(form_data ->> 'title'), ''), name) from objects \
         where id = $1 and type = 'form-definition'",
    )
    .bind(form)
    .fetch_optional(db)
    .await?;
    let form_title = form_title.ok_or_else(|| {
        AppError::Conflict("the main form of this workflow is no longer a form definition".into())
    })?;
    // Both names fit: the run's is shortened for the form if it must be.
    let short: String = name.chars().take(120).collect();
    let title: String = form_title.chars().take(120).collect();
    let form_name = tree::clean_name(&format!("{short}: {title}"))?;
    let by = who.signature(db).await?;
    let policy = def.policy(state).filter(|p| *p != n.acl_id);
    if let Some(p) = policy
        && let Err(e) = access::may_set_new_acl(db, who, n.acl_id, p).await
    {
        return Err(AppError::Forbidden(format!(
            "a run of this workflow starts under the policy {}; {} in this folder",
            access::policy_label(db, who, p).await?,
            switch_reason(&e)
        )));
    }
    let object_acl = policy.unwrap_or(n.acl_id);

    let mut tx = db.begin().await?;
    let mut place = async |ty: &str, name: &str, schema: Uuid| -> AppResult<(Uuid, Uuid)> {
        let object: Uuid = sqlx::query_scalar(
            "insert into objects (kind, type, name, owner_id, content_type, form_data, form_schema, acl_id) \
             values ('form', $1, $2, $3, 'application/json', '{}', $4, $5) returning id",
        )
        .bind(ty)
        .bind(name)
        .bind(who.user_id)
        .bind(schema)
        .bind(object_acl)
        .fetch_one(&mut *tx)
        .await?;
        let leaf: Uuid = sqlx::query_scalar(
            "insert into leaves (node_id, object_id, name, acl_id) values ($1, $2, $3, $4) returning id",
        )
        .bind(node_id)
        .bind(object)
        .bind(name)
        .bind(n.acl_id)
        .fetch_one(&mut *tx)
        .await?;
        Ok((object, leaf))
    };
    let (run_id, leaf_id) = place("workflow-instance", &name, workflow_id).await?;
    let (form_id, _) = place("form-data", &form_name, form).await?;
    sqlx::query(
        "insert into workflow_runs (run_id, workflow_id, major, state, main_form) \
         values ($1, $2, $3, $4, $5)",
    )
    .bind(run_id)
    .bind(workflow_id)
    .bind(version.major)
    .bind(state)
    .bind(form_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "insert into workflow_steps (run_id, step, user_id, by_name, version, to_state, policy_id) \
         values ($1, 0, $2, $3, $4, $5, $6)",
    )
    .bind(run_id)
    .bind(who.user_id)
    .bind(by)
    .bind(version.to_string())
    .bind(state)
    .bind(policy)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tree::leaf(db, who, leaf_id).await
}

/// Whom a step can offer a run to.
#[derive(Debug, Serialize)]
pub struct Candidate {
    pub id: Uuid,
    pub name: String,
    /// They own the run and its form already: nothing is handed over.
    pub owner: bool,
}

/// What a step does with the ownership of the run and its main form.
enum Next {
    Stays,
    Person(Candidate),
    Group(Uuid, String),
}

async fn need_hand_over(db: &PgPool, who: &Actor, run: &Run) -> AppResult<()> {
    for object in [run.id, run.main_form] {
        let r = object_rights(db, who, object).await?;
        need(&r, owners::HAND_OVER, "hand this run and its form over")?;
    }
    Ok(())
}

async fn owns(db: &PgPool, run: &Run, user: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "select bool_and(owner_id is not distinct from $1) from objects where id = any($2)",
    )
    .bind(user)
    .bind([run.id, run.main_form])
    .fetch_one(db)
    .await?)
}

/// The members of `group` who may own the run and its main form.
async fn candidates(db: &PgPool, run: &Run, group: Uuid) -> AppResult<Vec<Candidate>> {
    let mut out = Vec::new();
    for u in access::group_users(db, group).await? {
        let owner = owns(db, run, u.id).await?;
        if owner
            || owners::may_accept(db, u.id, run.id).await?
                && owners::may_accept(db, u.id, run.main_form).await?
        {
            out.push(Candidate {
                id: u.id,
                name: u.name,
                owner,
            });
        }
    }
    Ok(out)
}

async fn group_name(db: &PgPool, id: Uuid) -> AppResult<String> {
    let n: Option<String> = sqlx::query_scalar("select name from principals where id = $1")
        .bind(id)
        .fetch_optional(db)
        .await?;
    Ok(n.unwrap_or_else(|| "a deleted group".into()))
}

/// The form an action asks for, as published. Who may act may see it.
fn action_form(run: &Run, a: &Action) -> AppResult<Option<Value>> {
    let Some(id) = a.form else { return Ok(None) };
    let form = run.def.forms.get(&id).cloned();
    form.map(Some).ok_or_else(|| {
        AppError::Conflict(format!(
            "version {} of the workflow has no copy of the form of “{}”; publish it again",
            run.version, a.title
        ))
    })
}

/// Refuses to change the main form of a finished run. Holds the run until the
/// end of the transaction, so a step cannot finish it meanwhile.
pub async fn lock_open_form(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    form: Uuid,
) -> AppResult<()> {
    let run: Option<(Uuid, i32, String)> = sqlx::query_as(
        "select workflow_id, major, state from workflow_runs where main_form = $1 for update",
    )
    .bind(form)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((workflow, major, state)) = run else {
        return Ok(());
    };
    let Some((_, def)) = workflow::newest(&mut **tx, workflow, Some(major)).await? else {
        return Ok(());
    };
    if workflow::parse(&def)?.actions_in(&state).next().is_none() {
        return Err(AppError::Conflict(
            "its workflow run is finished, so this form does not change any more".into(),
        ));
    }
    Ok(())
}

/// Whether an object is the main form of a finished run. Needs read.
pub async fn form_locked(db: &PgPool, who: &Actor, form: Uuid) -> AppResult<bool> {
    object_rights(db, who, form).await?;
    let mut tx = db.begin().await?;
    match lock_open_form(&mut tx, form).await {
        Ok(()) => Ok(false),
        Err(AppError::Conflict(_)) => Ok(true),
        Err(e) => Err(e),
    }
}

/// What a script sees as `run`: the run as the user may see it. Its main
/// form is `None` when the user may not read it, and only the attachments
/// the user may read are there.
async fn script_view(db: &PgPool, who: &Actor, run: &Run) -> AppResult<Value> {
    let name: String = sqlx::query_scalar("select name from objects where id = $1")
        .bind(run.id)
        .fetch_one(db)
        .await?;
    let form: Option<Value> = if has(&rights_or_none(db, who, run.main_form).await?, READ) {
        sqlx::query_scalar("select form_data from objects where id = $1")
            .bind(run.main_form)
            .fetch_one(db)
            .await?
    } else {
        None
    };
    let history: Vec<Value> = sqlx::query_scalar(
        "select jsonb_build_object('step', step, 'at', to_char(at at time zone 'UTC',          'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), 'by', by_name, 'from_state', from_state,          'action', action, 'result', result, 'to_state', to_state, 'input', input,          'automatic', automatic) from workflow_steps where run_id = $1 order by step",
    )
    .bind(run.id)
    .fetch_all(db)
    .await?;
    type Row = (Uuid, String, String, Option<Value>, Option<String>);
    let rows: Vec<Row> = sqlx::query_as(
        "select o.id, o.name, o.type, o.form_data, o.text_content from workflow_attachments a \
         join objects o on o.id = a.object_id where a.run_id = $1 order by a.at",
    )
    .bind(run.id)
    .fetch_all(db)
    .await?;
    let mut attachments = Vec::new();
    for (id, name, ty, data, text) in rows {
        if has(&rights_or_none(db, who, id).await?, READ) {
            let data = data.or(text.map(Value::String));
            attachments.push(json!({"id": id, "name": name, "type": ty, "data": data}));
        }
    }
    let user: Option<String> = match who.user_id {
        Some(id) => {
            sqlx::query_scalar("select username from users where id = $1")
                .bind(id)
                .fetch_optional(db)
                .await?
        }
        None => None,
    };
    let groups: Vec<String> = sqlx::query_scalar(
        "select name from principals where id = any($1) and kind <> 'user' order by name",
    )
    .bind(who.p().unwrap_or_default())
    .fetch_all(db)
    .await?;
    let related = crate::relations::for_script(db, who, run.id, run.main_form).await?;
    Ok(json!({
        "id": run.id,
        "name": name,
        "state": run.state,
        "step": run.step,
        "version": run.version.to_string(),
        "form_id": run.main_form,
        "form": form,
        "history": history,
        "attachments": attachments,
        "related": related,
        "user": {
            "id": who.user_id.map(|u| u.to_string()),
            "name": user.unwrap_or_else(|| "system".into()),
            "groups": groups,
        },
        "config": crate::settings::for_scripts(db).await?,
    }))
}

/// Calls a function of the script of an action, as its version holds it;
/// `None` when the action has no script.
async fn call_script(
    db: &PgPool,
    who: &Actor,
    run: &Run,
    a: &Action,
    f: Function,
    view: &Value,
    input: Option<Value>,
) -> AppResult<Option<Result<script::Called, String>>> {
    let Some(id) = a.script else { return Ok(None) };
    let s = run.def.scripts.get(&id).ok_or_else(|| {
        AppError::Conflict(format!(
            "version {} of the workflow has no copy of the script of “{}”; publish it again",
            run.version, a.title
        ))
    })?;
    let limits = script::limits(db).await?;
    let called = script::call(
        s.source.clone(),
        f,
        view.clone(),
        input,
        limits,
        Some(lookup(db, who)),
    )
    .await?;
    Ok(Some(called.map_err(
        |e| match e.strip_prefix(script::SAYS) {
            Some(said) => format!("{}: {said}", a.title),
            None => format!("the script of “{}” failed, {e}", a.title),
        },
    )))
}

/// How a script's `related(…)` finds relations: in the database, with the
/// rights of the user it runs for. The script waits for the answer on its
/// own thread.
fn lookup(db: &PgPool, who: &Actor) -> script::Lookup {
    let (db, who) = (db.clone(), who.clone());
    let rt = tokio::runtime::Handle::current();
    Box::new(move |id, kind| {
        rt.block_on(crate::relations::of_object(&db, &who, id, kind))
            .map_err(|e| e.to_string())
    })
}

/// Whether the script of an action offers it now, and what it explained:
/// `Err` says why it cannot tell.
async fn script_offers(
    db: &PgPool,
    who: &Actor,
    run: &Run,
    a: &Action,
    view: &Value,
) -> AppResult<Result<(bool, Vec<String>), String>> {
    Ok(
        match call_script(db, who, run, a, Function::Offered, view, None).await? {
            None => Ok((true, Vec::new())),
            Some(Ok(c)) => Ok((
                c.returned.and_then(|v| v.as_bool()).unwrap_or(true),
                c.explained,
            )),
            Some(Err(e)) => Err(e),
        },
    )
}

/// The changes a script made to the main form, field by field: a field set
/// to `None` was removed. Fields the main form does not have are refused.
fn form_changes(
    a: &Action,
    schema: Option<&Value>,
    before: &Value,
    after: &Value,
) -> AppResult<Vec<(String, Option<Value>)>> {
    let empty = serde_json::Map::new();
    let (old, new) = (
        before.as_object().unwrap_or(&empty),
        after.as_object().unwrap_or(&empty),
    );
    let mut out = Vec::new();
    for (k, v) in new {
        if old.get(k) != Some(v) {
            out.push((k.clone(), Some(v.clone())));
        }
    }
    for k in old.keys().filter(|k| !new.contains_key(*k)) {
        out.push((k.clone(), None));
    }
    if let Some(props) = schema.and_then(|s| s["properties"].as_object())
        && let Some((k, _)) = out.iter().find(|(k, _)| !props.contains_key(k))
    {
        return Err(AppError::Conflict(format!(
            "the script of “{}” sets “{k}”, which the main form does not have",
            a.title
        )));
    }
    Ok(out)
}

/// Writes what a script changed into the main form, onto the form as it is
/// now. Changed fields that track who filled them are signed.
async fn apply_form_changes(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    form: Uuid,
    schema: Option<&Value>,
    changes: Vec<(String, Option<Value>)>,
    signature: &str,
) -> AppResult<()> {
    let now: Option<Value> =
        sqlx::query_scalar("select form_data from objects where id = $1 for update")
            .bind(form)
            .fetch_one(&mut **tx)
            .await?;
    let mut data = match now {
        Some(Value::Object(o)) => o,
        _ => serde_json::Map::new(),
    };
    let props = schema.and_then(|s| s["properties"].as_object());
    for (k, v) in changes {
        let by = format!("{k}_filled_by");
        if props.is_some_and(|p| p.contains_key(&by)) && !k.ends_with("_visible") {
            data.insert(by, Value::String(signature.to_string()));
        }
        match v {
            Some(v) => data.insert(k, v),
            None => data.remove(&k),
        };
    }
    sqlx::query("update objects set form_data = $2, updated_at = now() where id = $1")
        .bind(form)
        .bind(Value::Object(data))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn main_form_schema(db: &PgPool, form: Uuid) -> AppResult<Option<Value>> {
    Ok(sqlx::query_scalar(
        "select d.form_data from objects o join objects d on d.id = o.form_schema \
         where o.id = $1",
    )
    .bind(form)
    .fetch_optional(db)
    .await?
    .flatten())
}

/// Checks what was filled in for a step: the fields of the form, and nothing
/// missing that the form requires. Signs tracked fields.
fn clean_input(form: &Value, input: Option<Value>, signature: &str) -> AppResult<Value> {
    let Some(mut input @ Value::Object(_)) = input else {
        return Err(AppError::BadRequest("fill in the form of this step".into()));
    };
    tree::guard_level(form, None, &mut input, signature);
    let empty = serde_json::Map::new();
    let props = form["properties"].as_object().unwrap_or(&empty);
    let title = |k: &str| props[k]["title"].as_str().unwrap_or(k).to_string();
    let fields = input.as_object().unwrap_or(&empty);
    if let Some(k) = fields.keys().find(|k| !props.contains_key(*k)) {
        return Err(AppError::BadRequest(format!("the form has no field `{k}`")));
    }
    let required = form["required"].as_array().into_iter().flatten();
    for k in required.filter_map(Value::as_str) {
        let missing = match fields.get(k) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.trim().is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            _ => false,
        };
        // A hidden field cannot be filled in.
        if missing && props.contains_key(k) && !props.contains_key(&format!("{k}_visible")) {
            return Err(AppError::BadRequest(format!("“{}” is required", title(k))));
        }
    }
    Ok(input)
}

/// Performs `action` on the run, in one transaction. What counts is the
/// state the run is in when its turn comes, not what the user saw: when
/// someone else was faster, the action is checked again in the new state.
pub async fn step(
    db: &PgPool,
    who: &Actor,
    id: Uuid,
    action: &str,
    input: Option<Value>,
    hand_to: Option<Uuid>,
) -> AppResult<()> {
    let by = who.signature(db).await?;
    for _ in 0..20 {
        let rights = object_rights(db, who, id).await?;
        let run = settled(db, who, id).await?;
        let state = run.def.state_title(&run.state);
        if run.finished() {
            return Err(AppError::Conflict(format!(
                "this run is finished: it is “{state}”"
            )));
        }
        let Some(a) = run.offered().find(|a| a.key == action && !a.epsilon) else {
            return Err(AppError::Conflict(format!(
                "the run is now “{state}”, which does not offer this action"
            )));
        };
        need(
            &rights,
            a.right.as_deref().unwrap_or(WRITE),
            &format!("do “{}”", a.title),
        )?;
        let form = action_form(&run, a)?;
        let input = match &form {
            Some(f) => Some(clean_input(f, input.clone(), &by)?),
            None if input.as_ref().is_some_and(|i| !i.is_null()) => {
                return Err(AppError::BadRequest("this step asks for no form".into()));
            }
            None => None,
        };
        // The script says whether the action is offered, and its result.
        let mut result = a.first_result().to_string();
        let mut changes = Vec::new();
        let mut explained = Vec::new();
        let mut planned = Vec::new();
        let schema = main_form_schema(db, run.main_form).await?;
        if a.script.is_some() {
            let view = script_view(db, who, &run).await?;
            match script_offers(db, who, &run, a, &view).await? {
                Ok((true, _)) => {}
                Ok((false, why)) => {
                    let why = if why.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", why.join(" "))
                    };
                    return Err(AppError::Conflict(format!(
                        "“{}” is not offered now{why}",
                        a.title
                    )));
                }
                Err(e) => return Err(AppError::Conflict(e)),
            }
            let called = call_script(db, who, &run, a, Function::Result, &view, input.clone())
                .await?
                .unwrap_or_else(|| Err("it is missing".into()))
                .map_err(AppError::Conflict)?;
            if let Some(Value::String(r)) = called.returned {
                if !a.has_result(&r) {
                    return Err(AppError::Conflict(format!(
                        "the script of “{}” chose the result “{r}”, which the action does not have",
                        a.title
                    )));
                }
                result = r;
            }
            changes = form_changes(a, schema.as_ref(), &view["form"], &called.form)?;
            explained = called.explained;
            // The relations it makes and removes need the same rights as
            // by hand; checked now, done with the step.
            planned = crate::relations::plan(db, who, &called.changes)
                .await
                .map_err(|e| script_relation_error(&a.title, e))?;
            if !changes.is_empty() {
                let r = rights_or_none(db, who, run.main_form).await?;
                need(
                    &r,
                    WRITE,
                    &format!("change the main form, as “{}” does", a.title),
                )?;
            }
        }
        let result = result.as_str();
        let to = run
            .def
            .next(&run.state, &a.key, result)
            .ok_or_else(|| AppError::Conflict("this step leads nowhere".into()))?;
        // The person was chosen before the result was known: it counts only
        // when the result leads where a person is chosen.
        let several = run.def.targets(&run.state, a).len() > 1;
        let hand_to = hand_to.filter(|_| !several || run.def.handover(to).is_some_and(|h| !h.all));
        // Entering a state that names a policy switches to it: part of the
        // step, so a switch the user may not make refuses the step.
        let policy = policy_switch(db, who, &run, to, &a.title).await?;

        let mut next = Next::Stays;
        match (run.def.handover(to), hand_to) {
            // A step that stays in its state leaves the offer, or the owner
            // who has taken it, as they are.
            (Some(h), None) if h.all => {
                if to != run.state {
                    if !candidates(db, &run, h.group)
                        .await?
                        .iter()
                        .any(|c| !c.owner)
                    {
                        return Err(AppError::Conflict(format!(
                            "nobody else in {} may take over this run and its form",
                            group_name(db, h.group).await?
                        )));
                    }
                    need_hand_over(db, who, &run).await?;
                    next = Next::Group(h.group, group_name(db, h.group).await?);
                }
            }
            (Some(h), Some(user)) if !h.all => {
                let c = candidates(db, &run, h.group).await?;
                let c = c.into_iter().find(|c| c.id == user).ok_or_else(|| {
                    AppError::BadRequest(
                        "that person is not in the group, or may not own this run and its form"
                            .into(),
                    )
                })?;
                if !c.owner {
                    need_hand_over(db, who, &run).await?;
                    next = Next::Person(c);
                }
            }
            (Some(h), None) => {
                return Err(AppError::BadRequest(format!(
                    "choose who in {} gets this next",
                    group_name(db, h.group).await?
                )));
            }
            (_, Some(_)) => {
                return Err(AppError::BadRequest(
                    "this step does not hand the run over to a person".into(),
                ));
            }
            (None, None) => {}
        }

        let mut tx = db.begin().await?;
        let new = NewStep {
            action: &a.key,
            result,
            to,
            input: input.as_ref(),
            input_form: form.as_ref(),
            automatic: false,
            handed_to: match &next {
                Next::Stays => None,
                Next::Person(c) => Some(&c.name),
                Next::Group(_, name) => Some(name),
            },
            explained,
            relations: planned.iter().map(|p| p.record()).collect(),
            policy,
        };
        if !advance(&mut tx, who, &by, &run, new).await? {
            tx.rollback().await?;
            continue;
        }
        crate::relations::apply(&mut tx, who, &by, &planned)
            .await
            .map_err(|e| script_relation_error(&a.title, e))?;
        if !changes.is_empty() {
            apply_form_changes(&mut tx, run.main_form, schema.as_ref(), changes, &by).await?;
        }
        for object in [run.id, run.main_form] {
            match &next {
                Next::Person(c) => owners::propose(&mut tx, who, object, c.id).await?,
                Next::Group(g, _) => owners::propose_group(&mut tx, who, object, *g).await?,
                // An offer made for the state the run has left is over.
                Next::Stays if to != run.state => owners::withdraw(&mut tx, object).await?,
                Next::Stays => {}
            }
        }
        tx.commit().await?;
        return Ok(());
    }
    Err(AppError::Conflict(
        "many people are working on this run; try again".into(),
    ))
}

/// A relation a script could not make or remove, said as the script's
/// failure: the step is refused.
fn script_relation_error(action: &str, e: AppError) -> AppError {
    let say = |m: &str| format!("the script of “{action}” cannot change a relation: {m}");
    match e {
        AppError::NotFound(m) | AppError::BadRequest(m) | AppError::Conflict(m) => {
            AppError::Conflict(say(&m))
        }
        AppError::Forbidden(m) => AppError::Forbidden(say(&m)),
        e => e,
    }
}

async fn need_open_run(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Run> {
    let rights = object_rights(db, who, id).await?;
    let run = settled(db, who, id).await?;
    need(&rights, WRITE, "change what is attached")?;
    if run.finished() {
        return Err(AppError::Conflict(
            "this run is finished, so it does not change".into(),
        ));
    }
    Ok(run)
}

/// Attaches an object the user may read. Needs write on the run.
pub async fn attach(db: &PgPool, who: &Actor, id: Uuid, object: Uuid) -> AppResult<()> {
    let run = need_open_run(db, who, id).await?;
    object_rights(db, who, object).await?;
    if object == run.id || object == run.main_form {
        return Err(AppError::BadRequest(
            "the run and its main form belong together already".into(),
        ));
    }
    sqlx::query(
        "insert into workflow_attachments (run_id, object_id, step, by_name) \
         values ($1, $2, $3, $4) on conflict do nothing",
    )
    .bind(id)
    .bind(object)
    .bind(run.step)
    .bind(who.signature(db).await?)
    .execute(db)
    .await?;
    Ok(())
}

/// Takes an attachment off; the object stays where it is.
pub async fn detach(db: &PgPool, who: &Actor, id: Uuid, object: Uuid) -> AppResult<()> {
    need_open_run(db, who, id).await?;
    let n = sqlx::query("delete from workflow_attachments where run_id = $1 and object_id = $2")
        .bind(id)
        .bind(object)
        .execute(db)
        .await?
        .rows_affected();
    if n == 0 {
        return Err(AppError::NotFound("that is not attached".into()));
    }
    Ok(())
}

/// An action the script does not offer now, and why.
#[derive(Debug, Serialize)]
pub struct NotOffered {
    pub key: String,
    pub title: String,
    pub why: Vec<String>,
}

/// An action as the run offers it to the user.
#[derive(Debug, Serialize)]
pub struct Offer {
    pub key: String,
    pub title: String,
    /// The right it needs, and whether the user has it.
    pub right: String,
    pub allowed: bool,
    /// The form to fill in for it.
    pub form: Option<Value>,
    /// Why it cannot be done: its script failed.
    pub error: Option<String>,
    /// What its script explained when it offered it.
    pub why: Vec<String>,
    /// Where it leads; when it hands over to a chosen person, that state.
    pub to: String,
    /// Every state it can lead to, as its script chooses.
    pub targets: Vec<String>,
    /// When the step hands the run over: to whom it can.
    pub group: Option<String>,
    /// It goes to the whole group, so nobody is picked.
    pub to_all: bool,
    pub candidates: Vec<Candidate>,
    /// Whether the user may hand the run and its form over; without that the
    /// step can only leave them with someone who owns them already.
    pub may_hand_over: bool,
}

#[derive(Debug, Serialize, FromRow)]
pub struct StepInfo {
    pub step: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub by_name: String,
    pub version: String,
    pub from_state: Option<String>,
    pub action: Option<String>,
    pub result: Option<String>,
    pub to_state: String,
    pub input: Option<Value>,
    pub input_form: Option<Value>,
    pub automatic: bool,
    pub handed_to: Option<String>,
    /// The step put the run under the policy its new state names.
    pub switched_policy: bool,
    /// That policy's name, when the user may read it.
    pub policy: Option<String>,
    /// What the script said with `explain` about the result.
    pub explained: Vec<String>,
    /// The relations the script made and removed: as kept, with `from` and
    /// `to` as `{"id", "name"}`, the name none when the user may not read
    /// the object.
    pub relations: Value,
}

#[derive(Debug, FromRow)]
struct AttachedRow {
    object_id: Uuid,
    name: String,
    #[sqlx(rename = "type")]
    object_type: String,
    form_schema: Option<Uuid>,
    step: i32,
    at: OffsetDateTime,
    by_name: String,
}

#[derive(Debug, Serialize)]
pub struct Attached {
    pub object_id: Uuid,
    /// Nothing but the fact that it is attached when the user may not read it.
    pub readable: bool,
    pub rights: Vec<String>,
    pub name: Option<String>,
    pub object_type: Option<String>,
    pub form_schema: Option<Uuid>,
    pub step: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub by_name: String,
}

/// Everything the run's screen shows.
#[derive(Debug, Serialize)]
pub struct View {
    pub name: String,
    pub rights: Vec<String>,
    pub owner: Option<String>,
    pub proposed_owner: Option<String>,
    pub proposed_group: Option<String>,
    /// Whether the run is offered to the user, alone or in a group.
    pub offered_to_me: bool,
    pub workflow: Value,
    pub version: String,
    pub definition: Value,
    pub state: String,
    pub step: i32,
    pub finished: bool,
    pub main_form: Uuid,
    /// The user's rights on the main form; none when it is not readable.
    pub form_rights: Vec<String>,
    pub actions: Vec<Offer>,
    /// Actions of the state that the scripts do not offer the user now,
    /// with what they explained; those they explain nothing about are not
    /// here.
    pub not_offered: Vec<NotOffered>,
    pub attachments: Vec<Attached>,
    pub steps: Vec<StepInfo>,
}

async fn rights_or_none(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Vec<String>> {
    match object_rights(db, who, id).await {
        Err(AppError::NotFound(_)) => Ok(Vec::new()),
        r => r,
    }
}

pub async fn view(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<View> {
    let rights = object_rights(db, who, id).await?;
    let run = settled(db, who, id).await?;
    let groups = match who.user_id {
        Some(me) => Actor::user(db, me).await?.p(),
        None => None,
    };
    let (name, owner, proposed_owner, proposed_group, offered_to_me): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
    ) = sqlx::query_as(
        "select o.name, (select username from users where id = o.owner_id), \
                (select username from users where id = o.proposed_owner), \
                (select p.name from principals p where p.id = g.group_id), \
                coalesce(o.proposed_owner = $2, false) or coalesce(g.group_id = any($3) \
                    and o.owner_id is distinct from $2, false) \
         from objects o left join group_offers g on g.object_id = o.id where o.id = $1",
    )
    .bind(id)
    .bind(who.user_id)
    .bind(groups)
    .fetch_one(db)
    .await?;
    let form_rights = rights_or_none(db, who, run.main_form).await?;
    let may_hand_over = has(&rights, owners::HAND_OVER) && has(&form_rights, owners::HAND_OVER);
    let mut actions = Vec::new();
    let mut not_offered = Vec::new();
    let mut seen = None;
    for a in run.offered().filter(|a| !a.epsilon) {
        let right = a.right.clone().unwrap_or_else(|| WRITE.into());
        let mut error = None;
        let mut why = Vec::new();
        if a.script.is_some() {
            if seen.is_none() {
                seen = Some(script_view(db, who, &run).await?);
            }
            match script_offers(db, who, &run, a, seen.as_ref().unwrap_or(&Value::Null)).await? {
                Ok((true, said)) => why = said,
                Ok((false, said)) => {
                    if !said.is_empty() {
                        not_offered.push(NotOffered {
                            key: a.key.clone(),
                            title: a.title.clone(),
                            why: said,
                        });
                    }
                    continue;
                }
                Err(e) => error = Some(e),
            }
        }
        let allowed = has(&rights, &right) && error.is_none();
        let targets: Vec<String> = run
            .def
            .targets(&run.state, a)
            .into_iter()
            .map(str::to_string)
            .collect();
        let to = targets
            .iter()
            .find(|t| run.def.handover(t).is_some_and(|h| !h.all))
            .or(targets.first())
            .cloned()
            .unwrap_or_default();
        // See `step`: staying in a state does not offer the run anew.
        let handover = run
            .def
            .handover(&to)
            .filter(|h| allowed && !(h.all && to == run.state));
        let (group, to_all) = (handover.map(|h| h.group), handover.is_some_and(|h| h.all));
        actions.push(Offer {
            key: a.key.clone(),
            title: a.title.clone(),
            allowed,
            right,
            form: if allowed { action_form(&run, a)? } else { None },
            error,
            why,
            targets,
            candidates: match group {
                Some(g) => {
                    let mut c = candidates(db, &run, g).await?;
                    c.retain(|c| {
                        if to_all {
                            may_hand_over && !c.owner
                        } else {
                            may_hand_over || c.owner
                        }
                    });
                    c
                }
                None => Vec::new(),
            },
            group: match group {
                Some(g) => Some(group_name(db, g).await?),
                None => None,
            },
            to,
            to_all,
            may_hand_over,
        });
    }
    let rows: Vec<AttachedRow> = sqlx::query_as(
        "select a.object_id, o.name, o.type, o.form_schema, a.step, a.at, a.by_name \
         from workflow_attachments a join objects o on o.id = a.object_id \
         where a.run_id = $1 order by a.at",
    )
    .bind(id)
    .fetch_all(db)
    .await?;
    let mut attachments = Vec::new();
    for a in rows {
        let rights = rights_or_none(db, who, a.object_id).await?;
        let readable = has(&rights, READ);
        attachments.push(Attached {
            object_id: a.object_id,
            readable,
            rights,
            name: readable.then_some(a.name),
            object_type: readable.then_some(a.object_type),
            form_schema: a.form_schema.filter(|_| readable),
            step: a.step,
            at: a.at,
            by_name: a.by_name,
        });
    }
    let steps = sqlx::query_as(concat!(
        "select step, at, by_name, version, from_state, action, result, to_state, input, \
         input_form, automatic, handed_to, policy_id is not null as switched_policy, explained, \
         relations, \
         (select o.name from objects o where o.id = policy_id and ",
        crate::can!("o.acl_id", "read", "$2"),
        ") as policy from workflow_steps where run_id = $1 order by step"
    ))
    .bind(id)
    .bind(who.p())
    .fetch_all(db)
    .await?;
    let mut steps: Vec<StepInfo> = steps;
    for s in &mut steps {
        crate::relations::name_ends(db, who, &mut s.relations).await?;
    }
    let readable = has(&rights_or_none(db, who, run.workflow).await?, READ);
    Ok(View {
        name,
        rights,
        owner,
        proposed_owner,
        proposed_group,
        offered_to_me,
        workflow: json!({ "id": run.workflow, "readable": readable }),
        version: run.version.to_string(),
        finished: run.finished(),
        form_rights,
        main_form: run.main_form,
        state: run.state,
        step: run.step,
        definition: workflow::without_copies(run.frozen),
        actions,
        not_offered,
        attachments,
        steps,
    })
}

/// A workflow that can be started.
#[derive(Debug, Serialize)]
pub struct Startable {
    pub id: Uuid,
    pub name: String,
    pub folder: Option<String>,
}

/// The published workflows the user may read.
pub async fn startable(db: &PgPool, who: &Actor) -> AppResult<Vec<Startable>> {
    let all = tree::objects_of_type(db, who, "workflow-definition").await?;
    let published: Vec<Uuid> =
        sqlx::query_scalar("select distinct workflow_id from workflow_versions")
            .fetch_all(db)
            .await?;
    Ok(all
        .into_iter()
        .filter(|o| published.contains(&o.id))
        .map(|o| Startable {
            id: o.id,
            name: o.name,
            folder: o.folder,
        })
        .collect())
}
