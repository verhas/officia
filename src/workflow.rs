//! Workflow definitions: the draft, its checks, and published versions.
//!
//! The draft is the content of a `workflow-definition` object, JSON edited
//! like any other content. Publishing freezes it as a version `M.m.p` in
//! `workflow_versions`. See `docs/workflow.md`.

use std::{
    collections::{HashMap, HashSet},
    fmt,
    str::FromStr,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    access::{self, Actor, EVERYONE, READ, need},
    error::{AppError, AppResult},
    script,
    tree::object_rights,
};

/// The right on a workflow that publishing needs.
pub const PUBLISH: &str = "publish";

/// A workflow definition. A draft may be incomplete, so everything has a
/// default; [`check`] says what is missing before publishing.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Definition {
    /// The form definition of the run's main form.
    pub form: Option<Uuid>,
    pub start: Option<String>,
    states: Vec<State>,
    actions: Vec<Action>,
    transitions: Vec<Transition>,
    /// The version the draft was made from. Not part of a published version.
    based_on: Option<String>,
    /// Only in a published version: its action forms, as they were then.
    #[serde(default)]
    pub forms: HashMap<Uuid, Value>,
    /// Only in a published version: its scripts, as they were then.
    #[serde(default)]
    pub scripts: HashMap<Uuid, FrozenScript>,
}

/// A script as a version holds it; its name is there for people.
#[derive(Debug, Deserialize)]
pub struct FrozenScript {
    pub source: String,
}

#[derive(Debug, Deserialize)]
struct State {
    key: String,
    #[serde(default)]
    title: String,
    /// A step into this state offers the run to someone of this group.
    #[serde(default)]
    handover: Option<Uuid>,
    /// The run is offered to the whole group: the first to take it gets it.
    /// Otherwise the user who does the step picks a person from it.
    #[serde(default)]
    handover_all: bool,
    /// A step into this state puts the run and its main form under this
    /// access policy, if the user doing it could do so by hand.
    #[serde(default)]
    policy: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct Action {
    pub key: String,
    #[serde(default)]
    pub title: String,
    /// Performed automatically; changes nothing but the state.
    #[serde(default)]
    pub epsilon: bool,
    /// The action of the access policy a user needs on the run.
    #[serde(default)]
    pub right: Option<String>,
    /// The form definition asking for the input of the step.
    #[serde(default)]
    pub form: Option<Uuid>,
    /// The script that decides when it is offered and what its result is.
    #[serde(default)]
    pub script: Option<Uuid>,
    /// The states that offer this action.
    #[serde(default)]
    states: Vec<String>,
    #[serde(default)]
    results: Vec<Outcome>,
}

#[derive(Debug, Deserialize)]
struct Outcome {
    key: String,
    #[serde(default)]
    title: String,
}

#[derive(Debug, Deserialize)]
struct Transition {
    state: String,
    action: String,
    result: String,
    to: String,
}

impl Action {
    /// The result of a step while there are no scripts to choose one.
    pub fn first_result(&self) -> &str {
        self.results.first().map_or("ok", |r| r.key.as_str())
    }

    /// Whether `key` is one of its results.
    pub fn has_result(&self, key: &str) -> bool {
        self.results.iter().any(|r| r.key == key)
    }

    /// The keys of its results, the first being the default.
    pub fn result_keys(&self) -> Vec<&str> {
        match self.results.as_slice() {
            [] => vec!["ok"],
            all => all.iter().map(|r| r.key.as_str()).collect(),
        }
    }
}

/// Whom a step into a state hands the run over to.
#[derive(Clone, Copy, Debug)]
pub struct Handover {
    pub group: Uuid,
    /// To the whole group, rather than to a person picked from it.
    pub all: bool,
}

impl Definition {
    /// The actions offered in a state.
    pub fn actions_in(&self, state: &str) -> impl Iterator<Item = &Action> {
        self.actions
            .iter()
            .filter(move |a| a.states.iter().any(|s| s == state))
    }

    /// The state a result leads to.
    pub fn next(&self, state: &str, action: &str, result: &str) -> Option<&str> {
        self.transitions
            .iter()
            .find(|t| t.state == state && t.action == action && t.result == result)
            .map(|t| t.to.as_str())
    }

    fn state(&self, key: &str) -> Option<&State> {
        self.states.iter().find(|s| s.key == key)
    }

    pub fn state_title(&self, key: &str) -> String {
        self.state(key).map_or(key, |s| &s.title).to_string()
    }

    /// The states a step of `action` from `state` can lead to, in the order
    /// of its results, each once.
    pub fn targets(&self, state: &str, a: &Action) -> Vec<&str> {
        let mut out = Vec::new();
        for r in a.result_keys() {
            if let Some(to) = self.next(state, &a.key, r)
                && !out.contains(&to)
            {
                out.push(to);
            }
        }
        out
    }

    /// The access policy a step into this state gives the run and its main
    /// form, if the state names one.
    pub fn policy(&self, state: &str) -> Option<Uuid> {
        self.state(state)?.policy
    }

    /// The group a step into this state hands the run over to.
    pub fn handover(&self, state: &str) -> Option<Handover> {
        let s = self.state(state)?;
        s.handover.map(|group| Handover {
            group,
            all: s.handover_all,
        })
    }
}

/// Reads a definition; used on every save, so that a stored workflow always
/// has the right shape.
pub fn parse(v: &Value) -> AppResult<Definition> {
    Definition::deserialize(v)
        .map_err(|e| AppError::BadRequest(format!("this is not a workflow definition: {e}")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: i32,
    pub minor: i32,
    pub patch: i32,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for Version {
    type Err = AppError;

    fn from_str(s: &str) -> AppResult<Self> {
        let n: Option<Vec<i32>> = s
            .trim()
            .split('.')
            .map(|p| {
                let digits = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
                digits.then(|| p.parse().ok()).flatten()
            })
            .collect();
        match n.as_deref() {
            Some(&[major, minor, patch]) => Ok(Version {
                major,
                minor,
                patch,
            }),
            _ => Err(AppError::BadRequest(format!(
                "`{s}` is not a version: use three numbers, like 1.0.0"
            ))),
        }
    }
}

/// Something wrong with a definition, and where.
#[derive(Debug, Serialize)]
pub struct Problem {
    pub message: String,
    pub state: Option<String>,
    pub action: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    /// These prevent publishing.
    pub errors: Vec<Problem>,
    pub warnings: Vec<Problem>,
    /// The version number to publish the draft as.
    pub suggested: String,
    /// States of the version the draft follows that the draft does not have;
    /// with any, the draft is a new major version.
    pub missing_states: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct VersionInfo {
    pub version: String,
    #[serde(with = "time::serde::rfc3339")]
    pub published_at: OffsetDateTime,
    pub published_by: String,
    /// Keys of its states, for telling which ones a draft must keep.
    pub states: Vec<String>,
}

/// Everything the editor needs to open a workflow.
#[derive(Debug, Serialize)]
pub struct Overview {
    pub name: String,
    pub rights: Vec<String>,
    pub draft: Value,
    /// Newest first.
    pub versions: Vec<VersionInfo>,
    pub report: Report,
}

/// What [`check`] looks up in the database before judging a definition.
#[derive(Default)]
struct Known {
    /// Type of each form definition the user may read.
    forms: HashMap<Uuid, String>,
    /// Kind of each principal.
    principals: HashMap<Uuid, String>,
    /// Policy actions, and whether the policy editor lists them for runs.
    rights: HashMap<String, bool>,
    /// The content of the action forms, to freeze.
    asks: HashMap<Uuid, Value>,
    scripts: HashMap<Uuid, KnownScript>,
    /// The policies the states name that the user may read.
    policies: HashMap<Uuid, KnownPolicy>,
    /// The users each principal of those policies stands for: a user
    /// itself, a group its members, nested ones too, and Everyone all users.
    /// Roles are not here: who has one depends on the run.
    users: HashMap<Uuid, HashSet<Uuid>>,
}

struct KnownPolicy {
    name: String,
    entries: Vec<KnownEntry>,
    /// The principals that may read the policy itself.
    readers: Vec<Uuid>,
}

struct KnownEntry {
    principal: Uuid,
    /// A role, such as Owner, rather than a user or group.
    role: bool,
    /// The role's or group's name, for messages.
    name: String,
    rights: Vec<String>,
    /// For change-policy: the policies it may switch to; none means any.
    targets: Option<Vec<Uuid>>,
}

struct KnownScript {
    name: String,
    source: String,
    checked: script::Checked,
}

async fn known(db: &PgPool, who: &Actor, d: &Definition) -> AppResult<Known> {
    let mut k = Known::default();
    let ids = d.form.iter().chain(d.actions.iter().flat_map(|a| &a.form));
    for id in ids.copied().collect::<HashSet<_>>() {
        // A form the user may not read counts as missing.
        if object_rights(db, who, id).await.is_ok() {
            let (ty, data): (String, Option<Value>) =
                sqlx::query_as("select type, form_data from objects where id = $1")
                    .bind(id)
                    .fetch_one(db)
                    .await?;
            if ty == "workflow-action-form" {
                k.asks.insert(id, data.unwrap_or_default());
            }
            k.forms.insert(id, ty);
        }
    }
    let ids = d.actions.iter().filter_map(|a| a.script);
    for id in ids.collect::<HashSet<_>>() {
        if object_rights(db, who, id).await.is_err() {
            continue;
        }
        let row: Option<(String, String)> = sqlx::query_as(
            "select name, coalesce(text_content, '') from objects \
             where id = $1 and type = 'workflow-script'",
        )
        .bind(id)
        .fetch_optional(db)
        .await?;
        if let Some((name, source)) = row {
            let checked = script::check(source.clone(), script::max_size(db).await?).await?;
            let known = KnownScript {
                name,
                source,
                checked,
            };
            k.scripts.insert(id, known);
        }
    }
    let groups: Vec<Uuid> = d.states.iter().filter_map(|s| s.handover).collect();
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("select id, kind::text from principals where id = any($1)")
            .bind(groups)
            .fetch_all(db)
            .await?;
    k.principals = rows.into_iter().collect();
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "select a.name, a.builtin or exists (select 1 from object_type_actions t \
             where t.type_name = 'workflow-instance' and t.action_name = a.name) from actions a",
    )
    .fetch_all(db)
    .await?;
    k.rights = rows.into_iter().collect();

    let named: HashSet<Uuid> = d.states.iter().filter_map(|s| s.policy).collect();
    let mut principals = HashSet::new();
    for id in named {
        // A policy the user may not read counts as missing.
        if access::may_read_policy(db, who, id).await? {
            let name: String = sqlx::query_scalar("select name from objects where id = $1")
                .bind(id)
                .fetch_one(db)
                .await?;
            type Row = (Uuid, bool, String, Vec<String>, Option<Vec<Uuid>>);
            let rows: Vec<Row> = sqlx::query_as(
                "select a.principal_id, p.kind = 'role', p.name, a.rights, a.policy_targets \
                 from aces a join principals p on p.id = a.principal_id \
                 where a.acl_id = $1 order by a.position",
            )
            .bind(id)
            .fetch_all(db)
            .await?;
            let mut entries = Vec::new();
            for (principal, role, name, rights, targets) in rows {
                let targets = match targets {
                    Some(t) => Some(access::target_policies(db, &t).await?),
                    None => None,
                };
                principals.insert(principal);
                entries.push(KnownEntry {
                    principal,
                    role,
                    name,
                    rights,
                    targets,
                });
            }
            let readers: Vec<Uuid> = sqlx::query_scalar(
                "select a.principal_id from objects o join aces a on a.acl_id = o.acl_id \
                 where o.id = $1 and 'read' = any(a.rights)",
            )
            .bind(id)
            .fetch_all(db)
            .await?;
            principals.extend(readers.iter().copied());
            k.policies.insert(
                id,
                KnownPolicy {
                    name,
                    entries,
                    readers,
                },
            );
        }
    }
    let all_users: HashSet<Uuid> = sqlx::query_scalar::<_, Uuid>("select id from users")
        .fetch_all(db)
        .await?
        .into_iter()
        .collect();
    for p in principals {
        let users: HashSet<Uuid> = if p == EVERYONE {
            all_users.clone()
        } else {
            sqlx::query_scalar::<_, Uuid>(
                "with recursive m as ( \
                     select $1::uuid as id \
                     union select ms.member_id from memberships ms join m on ms.group_id = m.id \
                 ) select id from m where id in (select id from users)",
            )
            .bind(p)
            .fetch_all(db)
            .await?
            .into_iter()
            .collect()
        };
        k.users.insert(p, users);
    }
    Ok(k)
}

#[derive(Default)]
struct Findings {
    errors: Vec<Problem>,
    warnings: Vec<Problem>,
}

fn problem(message: String, state: Option<&str>, action: Option<&str>) -> Problem {
    Problem {
        message,
        state: state.map(Into::into),
        action: action.map(Into::into),
    }
}

impl Findings {
    fn error(&mut self, m: impl Into<String>, state: Option<&str>, action: Option<&str>) {
        self.errors.push(problem(m.into(), state, action));
    }
    fn warn(&mut self, m: impl Into<String>, state: Option<&str>, action: Option<&str>) {
        self.warnings.push(problem(m.into(), state, action));
    }
}

fn good_key(k: &str) -> bool {
    k.len() <= 63
        && k.starts_with(|c: char| c.is_ascii_lowercase())
        && k.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Checks one kind of keys: well formed, unique, titled.
fn check_keys<'a>(
    what: &str,
    items: impl Iterator<Item = (&'a str, &'a str)>,
    mut report: impl FnMut(String, &'a str),
) {
    let mut seen = HashSet::new();
    for (key, title) in items {
        if !good_key(key) {
            report(
                format!(
                    "The key “{key}” of {what} must start with a letter and hold only a-z, 0-9, _ and -."
                ),
                key,
            );
        }
        if !seen.insert(key) {
            report(format!("Two {what}s have the key “{key}”."), key);
        }
        if title.trim().is_empty() {
            report(format!("The {what} “{key}” has no title."), key);
        }
    }
}

fn check_script(a: &Action, k: &Known, f: &mut Findings) {
    let act = Some(a.key.as_str());
    let Some(id) = a.script else {
        if a.results.len() > 1 {
            f.warn(
                format!(
                    "“{}” has several results but no script to choose one, so it always takes the first.",
                    a.title
                ),
                None,
                act,
            );
        }
        return;
    };
    let Some(s) = k.scripts.get(&id) else {
        f.error(
            format!(
                "The script of “{}” does not exist, or you may not read it.",
                a.title
            ),
            None,
            act,
        );
        return;
    };
    for p in &s.checked.problems {
        let line = p.line.map(|l| format!(" line {l}")).unwrap_or_default();
        f.error(
            format!("“{}”, script “{}”{line}: {}.", a.title, s.name, p.message),
            None,
            act,
        );
    }
    if a.results.len() > 1 && !s.checked.result && s.checked.problems.is_empty() {
        f.warn(
            format!(
                "“{}” has several results, but its script has no function `result` to choose one, so it always takes the first.",
                a.title
            ),
            None,
            act,
        );
    }
}

/// The person who gets the run next is chosen before the step, when its
/// result is not known yet, so one step can hand over to a chosen person in
/// one way only.
fn check_person_handover(d: &Definition, a: &Action, f: &mut Findings) {
    for state in &a.states {
        let picks: Vec<&str> = d
            .targets(state, a)
            .into_iter()
            .filter(|to| d.handover(to).is_some_and(|h| !h.all))
            .collect();
        if picks.len() > 1 {
            let names: Vec<String> = picks
                .iter()
                .map(|s| format!("“{}”", d.state_title(s)))
                .collect();
            f.error(
                format!(
                    "“{}” in “{}” can lead to {}, which each hand the run over to a person chosen in the step; only one of its results may do that.",
                    a.title,
                    d.state_title(state),
                    names.join(" and ")
                ),
                None,
                Some(a.key.as_str()),
            );
        }
    }
}

/// The rules of `docs/workflow.md`, except those about versions.
fn check(d: &Definition, k: &Known) -> Findings {
    let mut f = Findings::default();
    let states: HashMap<&str, &State> = d.states.iter().map(|s| (s.key.as_str(), s)).collect();
    let name = |key: &str| match states.get(key) {
        Some(s) if !s.title.trim().is_empty() => s.title.clone(),
        _ => key.to_string(),
    };

    match d.form.map(|id| k.forms.get(&id).map(String::as_str)) {
        None => f.error("Choose the form that holds the data of a run.", None, None),
        Some(Some("form-definition")) => {}
        Some(Some(_)) => f.error("The main form is not a form definition.", None, None),
        Some(None) => f.error(
            "The main form does not exist, or you may not read it.",
            None,
            None,
        ),
    }
    match d.start.as_deref() {
        None => f.error("No state is the start state.", None, None),
        Some(s) if !states.contains_key(s) => {
            f.error(format!("The start state “{s}” does not exist."), None, None);
        }
        _ => {}
    }
    let keys = d.states.iter().map(|s| (s.key.as_str(), s.title.as_str()));
    check_keys("state", keys, |m, key| f.error(m, Some(key), None));
    let keys = d.actions.iter().map(|a| (a.key.as_str(), a.title.as_str()));
    check_keys("action", keys, |m, key| f.error(m, None, Some(key)));

    for s in &d.states {
        if let Some(g) = s.handover
            && k.principals.get(&g).map(String::as_str) != Some("group")
        {
            f.error(
                format!("“{}” hands over to a group that does not exist.", s.title),
                Some(&s.key),
                None,
            );
        }
    }

    let mut next: HashMap<(&str, &str, &str), &str> = HashMap::new();
    for t in &d.transitions {
        let triple = (t.state.as_str(), t.action.as_str(), t.result.as_str());
        if next.insert(triple, &t.to).is_some() {
            f.error(
                format!(
                    "“{}” in “{}” has two next states for the result “{}”.",
                    t.action,
                    name(&t.state),
                    t.result
                ),
                Some(&t.state),
                Some(&t.action),
            );
        }
    }
    // State -> states its actions lead to, and the states left by an epsilon.
    let mut leads: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut epsilon_from: HashMap<&str, usize> = HashMap::new();
    let mut offered: HashMap<&str, usize> = HashMap::new();
    let mut used = 0;
    for a in &d.actions {
        let act = Some(a.key.as_str());
        let outcomes = a.results.iter().map(|r| (r.key.as_str(), r.title.as_str()));
        check_keys("result", outcomes, |m, _| {
            f.error(format!("“{}”: {m}", a.title), None, act);
        });
        if a.results.is_empty() {
            f.error(format!("“{}” has no result.", a.title), None, act);
        }
        if a.states.is_empty() {
            f.error(format!("No state offers “{}”.", a.title), None, act);
        }
        if a.epsilon {
            if a.results.len() > 1 {
                f.error(
                    format!("“{}” is automatic, so it has exactly one result.", a.title),
                    None,
                    act,
                );
            }
            if a.form.is_some() {
                f.error(
                    format!("“{}” is automatic, so it cannot ask for a form.", a.title),
                    None,
                    act,
                );
            }
            if a.script.is_some() {
                f.error(
                    format!("“{}” is automatic, so it cannot have a script.", a.title),
                    None,
                    act,
                );
            }
        } else {
            check_script(a, k, &mut f);
            check_person_handover(d, a, &mut f);
            match a.right.as_deref().map(|r| (r, k.rights.get(r))) {
                None => f.error(
                    format!("“{}” does not say which right it needs.", a.title),
                    None,
                    act,
                ),
                Some((r, None)) => f.error(
                    format!(
                        "“{}” needs the right “{r}”, which is not an action of the access policies.",
                        a.title
                    ),
                    None,
                    act,
                ),
                Some((r, Some(false))) => f.warn(
                    format!(
                        "The policy editor does not offer “{r}” for workflow runs. An administrator should add it to the type Workflow run, under Types."
                    ),
                    None,
                    act,
                ),
                _ => {}
            }
            if let Some(id) = a.form {
                match k.forms.get(&id).map(String::as_str) {
                    Some("workflow-action-form") => {}
                    Some(_) => f.error(
                        format!("The form of “{}” is not a workflow action form.", a.title),
                        None,
                        act,
                    ),
                    None => f.error(
                        format!(
                            "The form of “{}” does not exist, or you may not read it.",
                            a.title
                        ),
                        None,
                        act,
                    ),
                }
            }
        }
        let mut seen = HashSet::new();
        for s in &a.states {
            if !seen.insert(s) {
                f.error(
                    format!("“{}” is attached twice to “{}”.", a.title, name(s)),
                    Some(s),
                    act,
                );
                continue;
            }
            if !states.contains_key(s.as_str()) {
                f.error(
                    format!("“{}” is attached to “{s}”, which does not exist.", a.title),
                    None,
                    act,
                );
                continue;
            }
            *offered.entry(s).or_default() += 1;
            if a.epsilon {
                *epsilon_from.entry(s).or_default() += 1;
            }
            for r in &a.results {
                match next.get(&(s.as_str(), a.key.as_str(), r.key.as_str())) {
                    Some(to) if states.contains_key(to) => {
                        used += 1;
                        leads.entry(s).or_default().push(to);
                    }
                    Some(to) => {
                        used += 1;
                        f.error(
                            format!(
                                "“{}” in “{}” leads to “{to}”, which does not exist.",
                                a.title,
                                name(s)
                            ),
                            Some(s),
                            act,
                        );
                    }
                    None => f.error(
                        format!(
                            "“{}” in “{}” has no next state{}.",
                            a.title,
                            name(s),
                            if a.results.len() > 1 {
                                format!(" for the result “{}”", r.title)
                            } else {
                                String::new()
                            }
                        ),
                        Some(s),
                        act,
                    ),
                }
            }
        }
    }
    if f.errors.is_empty() && used != next.len() {
        f.error(
            "There are transitions for an action, state or result that is not there.",
            None,
            None,
        );
    }

    for s in &d.states {
        let key = s.key.as_str();
        let eps = epsilon_from.get(key).copied().unwrap_or(0);
        if eps == 0 {
            continue;
        }
        if eps > 1 {
            f.error(
                format!("“{}” has more than one automatic action.", s.title),
                Some(key),
                None,
            );
        }
        if offered[key] > eps {
            f.warn(
                format!(
                    "“{}” has an automatic action, so its other actions are never offered.",
                    s.title
                ),
                Some(key),
                None,
            );
        }
    }
    // No chains: an automatic action must not lead to a state with another.
    for a in d.actions.iter().filter(|a| a.epsilon) {
        for t in d.transitions.iter().filter(|t| t.action == a.key) {
            if epsilon_from.contains_key(t.to.as_str()) {
                f.error(
                    format!(
                        "The automatic action “{}” leads to “{}”, which has an automatic action itself.",
                        a.title,
                        name(&t.to)
                    ),
                    Some(&t.state),
                    Some(&a.key),
                );
            }
        }
    }

    // Reached from the start, or from a retired state an old run may be in.
    let mut reached: HashSet<&str> = epsilon_from.keys().copied().collect();
    reached.extend(d.start.as_deref());
    let mut todo: Vec<&str> = reached.iter().copied().collect();
    while let Some(s) = todo.pop() {
        for &to in leads.get(s).into_iter().flatten() {
            if reached.insert(to) {
                todo.push(to);
            }
        }
    }
    if d.start.is_some() {
        for s in d
            .states
            .iter()
            .filter(|s| !reached.contains(s.key.as_str()))
        {
            f.warn(
                format!("“{}” cannot be reached from the start state.", s.title),
                Some(&s.key),
                None,
            );
        }
    }
    if !d.states.is_empty()
        && d.states
            .iter()
            .all(|s| offered.contains_key(s.key.as_str()))
    {
        f.warn(
            "Every state offers an action, so a run never finishes.",
            None,
            None,
        );
    }
    check_policies(d, k, &reached, &mut f);
    f
}

/// Where the policy of a run in a state comes from: the folder it was
/// started in, or a state that names one.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Source {
    Folder,
    Policy(Uuid),
}

/// The users that may be someone: those of groups and users, and, with a
/// role in play, anyone, as who has a role depends on the run.
#[derive(Clone, Debug, Default)]
struct Someone {
    users: HashSet<Uuid>,
    role: bool,
}

impl Someone {
    fn of<'a>(k: &Known, entries: impl Iterator<Item = &'a KnownEntry>) -> Self {
        let mut s = Someone::default();
        for e in entries {
            if e.role {
                s.role = true;
            } else if let Some(u) = k.users.get(&e.principal) {
                s.users.extend(u);
            }
        }
        s
    }

    fn of_principals(k: &Known, principals: &[Uuid]) -> Self {
        let mut s = Someone::default();
        for p in principals {
            match k.users.get(p) {
                Some(u) => s.users.extend(u),
                // Not a user or group: a role on the policy object.
                None => s.role = true,
            }
        }
        s
    }

    /// Someone who is in both.
    fn and(&self, o: &Someone) -> Someone {
        let mut users: HashSet<Uuid> = self.users.intersection(&o.users).copied().collect();
        if self.role {
            users.extend(&o.users);
        }
        if o.role {
            users.extend(&self.users);
        }
        Someone {
            users,
            role: self.role && o.role,
        }
    }

    fn nobody(&self) -> bool {
        self.users.is_empty() && !self.role
    }
}

impl KnownEntry {
    fn grants(&self, right: &str) -> bool {
        self.rights.iter().any(|r| r == right)
    }

    /// Whether it lets its holders switch to the policy `to`.
    fn switches_to(&self, to: Uuid) -> bool {
        self.grants(access::CHANGE_POLICY) && self.targets.as_ref().is_none_or(|t| t.contains(&to))
    }
}

/// The policies of the states: that each exists and may be read, that a
/// state's policy lets someone do its actions, and that a step into a state
/// with a policy can be taken by someone who may also switch to it.
fn check_policies<'a>(d: &'a Definition, k: &Known, reached: &HashSet<&str>, f: &mut Findings) {
    let title = |key: &str| d.state_title(key);
    for s in &d.states {
        if let Some(p) = s.policy
            && !k.policies.contains_key(&p)
        {
            f.error(
                format!(
                    "“{}” names an access policy that does not exist, or that you may not read.",
                    title(&s.key)
                ),
                Some(&s.key),
                None,
            );
        }
    }

    // The policies a run can have in each state, along the transitions.
    let mut in_force: HashMap<&'a str, HashSet<Source>> = HashMap::new();
    let mut todo: Vec<&'a str> = Vec::new();
    fn add<'a>(
        d: &'a Definition,
        state: &str,
        src: Source,
        todo: &mut Vec<&'a str>,
        in_force: &mut HashMap<&'a str, HashSet<Source>>,
    ) {
        let Some(s) = d.state(state) else { return };
        let key = s.key.as_str();
        if in_force.entry(key).or_default().insert(src) {
            todo.push(key);
        }
    }
    let entered = |state: &str, from: Source| match d.policy(state) {
        Some(p) => Source::Policy(p),
        None => from,
    };
    // A run starts in its folder; an old run in a retired state may be
    // under any policy.
    for &s in reached {
        let start = d.start.as_deref() == Some(s);
        let retired = d.actions_in(s).any(|a| a.epsilon);
        if start || retired {
            add(d, s, entered(s, Source::Folder), &mut todo, &mut in_force);
        }
    }
    while let Some(s) = todo.pop() {
        let here: Vec<Source> = in_force[s].iter().copied().collect();
        for t in d.transitions.iter().filter(|t| t.state == s) {
            for &src in &here {
                let next = if t.to == s { src } else { entered(&t.to, src) };
                add(d, &t.to, next, &mut todo, &mut in_force);
            }
        }
    }

    let mut folder_states = Vec::new();
    for st in &d.states {
        let key = st.key.as_str();
        let acts: Vec<&Action> = d.actions_in(key).filter(|a| !a.epsilon).collect();
        let Some(sources) = in_force.get(key) else {
            continue;
        };
        if acts.is_empty() || d.actions_in(key).any(|a| a.epsilon) {
            continue;
        }
        let mut sources: Vec<&Source> = sources.iter().collect();
        sources.sort_by_key(|s| match s {
            Source::Folder => String::new(),
            Source::Policy(p) => k.policies.get(p).map_or(String::new(), |p| p.name.clone()),
        });
        for src in sources {
            let Source::Policy(p) = src else {
                folder_states.push(title(key));
                continue;
            };
            let Some(pol) = k.policies.get(p) else {
                continue;
            };
            let holders = Someone::of(
                k,
                pol.entries.iter().filter(|e| {
                    acts.iter()
                        .any(|a| e.grants(a.right.as_deref().unwrap_or("write")))
                }),
            );
            if holders.nobody() {
                let mut rights: Vec<&str> =
                    acts.iter().filter_map(|a| a.right.as_deref()).collect();
                rights.sort();
                rights.dedup();
                f.error(
                    format!(
                        "In “{}” the run is under “{}”, which gives nobody the right its actions need ({}): the run would stop there.",
                        title(key),
                        pol.name,
                        rights.iter().map(|r| format!("“{r}”")).collect::<Vec<_>>().join(", ")
                    ),
                    Some(key),
                    None,
                );
            } else if holders.users.is_empty() {
                let roles: Vec<&str> = pol
                    .entries
                    .iter()
                    .filter(|e| {
                        e.role
                            && acts
                                .iter()
                                .any(|a| e.grants(a.right.as_deref().unwrap_or("write")))
                    })
                    .map(|e| e.name.as_str())
                    .collect();
                f.warn(
                    format!(
                        "In “{}”, under “{}”, only {} may do its actions: a hand-over must bring the run to the right person.",
                        title(key),
                        pol.name,
                        roles.join(" and ")
                    ),
                    Some(key),
                    None,
                );
            }
        }
    }
    if !folder_states.is_empty() {
        if d.states.iter().all(|s| s.policy.is_none()) {
            f.warn(
                "No state names an access policy, so who may act depends on the folder each run is started in.",
                None,
                None,
            );
        } else {
            f.warn(
                format!(
                    "Until a state names an access policy, who may act depends on the folder a run is started in: {}.",
                    folder_states.iter().map(|t| format!("“{t}”")).collect::<Vec<_>>().join(", ")
                ),
                None,
                None,
            );
        }
    }

    // Steps into a state with a policy: someone who may take the step may
    // also switch to that policy, and read it.
    let mut said = HashSet::new();
    for t in &d.transitions {
        let (Some(q), true) = (d.policy(&t.to), t.to != t.state) else {
            continue;
        };
        let Some(a) = d.actions.iter().find(|a| a.key == t.action) else {
            continue;
        };
        let Some(qp) = k.policies.get(&q) else {
            continue;
        };
        let readers = Someone::of_principals(k, &qp.readers);
        for src in in_force.get(t.state.as_str()).into_iter().flatten() {
            let Source::Policy(p) = *src else { continue };
            let Some(pol) = k.policies.get(&p) else {
                continue;
            };
            if p == q || !said.insert((t.state.as_str(), a.key.as_str(), t.to.as_str(), p)) {
                continue;
            }
            // An automatic step is taken for whoever opens the run.
            let doers = if a.epsilon {
                Someone {
                    users: HashSet::new(),
                    role: true,
                }
            } else {
                Someone::of(
                    k,
                    pol.entries
                        .iter()
                        .filter(|e| e.grants(a.right.as_deref().unwrap_or("write"))),
                )
            };
            if doers.nobody() {
                continue; // said above
            }
            let switchers = Someone::of(k, pol.entries.iter().filter(|e| e.switches_to(q)));
            let why = if switchers.nobody() {
                Some(format!(
                    "“{}” lets nobody put it under “{}”",
                    pol.name, qp.name
                ))
            } else if switchers.and(&readers).nobody() {
                Some(format!(
                    "nobody “{}” lets put it under “{}” may read that policy",
                    pol.name, qp.name
                ))
            } else if doers.and(&switchers).and(&readers).nobody() {
                Some(format!(
                    "under “{}”, nobody who may do “{}” may also put it under “{}” and read that policy",
                    pol.name, a.title, qp.name
                ))
            } else {
                None
            };
            if let Some(why) = why {
                let m = format!(
                    "“{}” in “{}” leads to “{}”, which puts the run under “{}”, but {why}: nobody could take that step.",
                    a.title,
                    title(&t.state),
                    title(&t.to),
                    qp.name
                );
                if a.epsilon {
                    f.warn(m, Some(&t.state), Some(&a.key));
                } else {
                    f.error(m, Some(&t.state), Some(&a.key));
                }
            }
        }
    }

    // Whoever starts a run owns it; they should be able to see it.
    if let Some(start) = d.start.as_deref()
        && let Some(p) = d.policy(start)
        && let Some(pol) = k.policies.get(&p)
        && !pol.entries.iter().any(|e| {
            e.grants(READ) && (e.principal == EVERYONE || e.principal == access::OWNER_ROLE)
        })
    {
        f.warn(
            format!(
                "“{}” gives neither Owner nor Everyone “read”: whoever starts a run may not see it.",
                pol.name
            ),
            Some(start),
            None,
        );
    }
}

/// A published version with its definition.
type Published = (Version, Value);

fn state_keys(v: &Value) -> Vec<String> {
    parse(v)
        .map(|d| d.states.into_iter().map(|s| s.key).collect())
        .unwrap_or_default()
}

/// States of `old` that `new` does not have.
fn missing_states(old: &Value, new: &Definition) -> Vec<String> {
    let have: HashSet<&str> = new.states.iter().map(|s| s.key.as_str()).collect();
    state_keys(old)
        .into_iter()
        .filter(|s| !have.contains(s.as_str()))
        .collect()
}

fn newest_of(versions: &[Published], major: i32) -> Option<&Published> {
    versions
        .iter()
        .filter(|(v, _)| v.major == major)
        .max_by_key(|(v, _)| *v)
}

/// The number to publish the draft as: the next patch of the major version it
/// was made from, or a new major version when one of its states is gone.
fn suggest(versions: &[Published], d: &Definition) -> (Version, Vec<String>) {
    let top = versions.iter().max_by_key(|(v, _)| *v);
    let base = d
        .based_on
        .as_deref()
        .and_then(|b| b.parse::<Version>().ok())
        .and_then(|b| newest_of(versions, b.major))
        .or(top);
    let (Some((b, old)), Some((top, _))) = (base, top) else {
        let first = Version {
            major: 1,
            minor: 0,
            patch: 0,
        };
        return (first, Vec::new());
    };
    let missing = missing_states(old, d);
    let v = if missing.is_empty() {
        Version {
            patch: b.patch + 1,
            ..*b
        }
    } else {
        Version {
            major: top.major + 1,
            minor: 0,
            patch: 0,
        }
    };
    (v, missing)
}

/// Whether `v` may be the next version of the workflow.
fn check_version(
    versions: &[Published],
    d: &Definition,
    v: Version,
    frozen: &Value,
) -> AppResult<()> {
    let Some((newest, old)) = newest_of(versions, v.major) else {
        if let Some((top, _)) = versions.iter().max_by_key(|(x, _)| *x)
            && v.major < top.major
        {
            return Err(AppError::BadRequest(format!(
                "a new major version comes after {top}: use {}.0.0",
                top.major + 1
            )));
        }
        return Ok(());
    };
    if v <= *newest {
        return Err(AppError::Conflict(format!(
            "version {v} is not newer than {newest}, the newest version {}",
            newest.major
        )));
    }
    if old == frozen {
        return Err(AppError::Conflict(format!(
            "nothing has changed since version {newest}"
        )));
    }
    let missing = missing_states(old, d);
    if !missing.is_empty() {
        return Err(AppError::BadRequest(format!(
            "version {newest} has the state{} {}, which this one does not. Runs may be in {}: \
             keep and retire with an automatic action, or publish a new major version",
            if missing.len() == 1 { "" } else { "s" },
            missing
                .iter()
                .map(|s| format!("“{s}”"))
                .collect::<Vec<_>>()
                .join(", "),
            if missing.len() == 1 { "it" } else { "them" },
        )));
    }
    Ok(())
}

async fn published(
    db: impl sqlx::PgExecutor<'_>,
    workflow: Uuid,
) -> AppResult<Vec<(Published, OffsetDateTime, String)>> {
    let rows: Vec<(i32, i32, i32, Value, OffsetDateTime, String)> = sqlx::query_as(
        "select major, minor, patch, definition, published_at, published_by_name \
         from workflow_versions where workflow_id = $1 order by major desc, minor desc, patch desc",
    )
    .bind(workflow)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(major, minor, patch, def, at, by)| {
            let v = Version {
                major,
                minor,
                patch,
            };
            ((v, def), at, by)
        })
        .collect())
}

/// The newest published version, of one major version or of all.
pub async fn newest(
    db: impl sqlx::PgExecutor<'_>,
    workflow: Uuid,
    major: Option<i32>,
) -> AppResult<Option<(Version, Value)>> {
    let row: Option<(i32, i32, i32, Value)> = sqlx::query_as(
        "select major, minor, patch, definition from workflow_versions \
         where workflow_id = $1 and ($2::int is null or major = $2) \
         order by major desc, minor desc, patch desc limit 1",
    )
    .bind(workflow)
    .bind(major)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(major, minor, patch, def)| {
        let v = Version {
            major,
            minor,
            patch,
        };
        (v, def)
    }))
}

/// The name, draft and the user's rights; an error when it is no workflow.
async fn load(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<(String, Value, Vec<String>)> {
    let rights = object_rights(db, who, id).await?;
    need(&rights, READ, "open this")?;
    let row: Option<(String, Value)> = sqlx::query_as(
        "select name, form_data from objects \
         where id = $1 and type = 'workflow-definition' and kind = 'form'",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let (name, draft) =
        row.ok_or_else(|| AppError::BadRequest("that object is not a workflow".into()))?;
    Ok((name, draft, rights))
}

async fn report(
    db: &PgPool,
    who: &Actor,
    d: &Definition,
    versions: &[Published],
) -> AppResult<Report> {
    let f = check(d, &known(db, who, d).await?);
    let (suggested, missing) = suggest(versions, d);
    Ok(Report {
        errors: f.errors,
        warnings: f.warnings,
        suggested: suggested.to_string(),
        missing_states: missing,
    })
}

pub async fn overview(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Overview> {
    let (name, draft, rights) = load(db, who, id).await?;
    let rows = published(db, id).await?;
    let infos = rows
        .iter()
        .map(|((v, def), at, by)| VersionInfo {
            version: v.to_string(),
            published_at: *at,
            published_by: by.clone(),
            states: state_keys(def),
        })
        .collect();
    let versions: Vec<Published> = rows.into_iter().map(|r| r.0).collect();
    let report = report(db, who, &parse(&draft)?, &versions).await?;
    Ok(Overview {
        name,
        rights,
        draft,
        versions: infos,
        report,
    })
}

/// Checks a draft that need not be saved yet.
pub async fn check_draft(db: &PgPool, who: &Actor, id: Uuid, draft: &Value) -> AppResult<Report> {
    load(db, who, id).await?;
    let versions: Vec<Published> = published(db, id).await?.into_iter().map(|r| r.0).collect();
    report(db, who, &parse(draft)?, &versions).await
}

/// The definition of one published version.
pub async fn version(db: &PgPool, who: &Actor, id: Uuid, v: &str) -> AppResult<Value> {
    load(db, who, id).await?;
    let v: Version = v.parse()?;
    sqlx::query_scalar(
        "select definition from workflow_versions \
         where workflow_id = $1 and major = $2 and minor = $3 and patch = $4",
    )
    .bind(id)
    .bind(v.major)
    .bind(v.minor)
    .bind(v.patch)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("there is no version {v}")))
}

/// What freezing adds to a definition.
const COPIES: [&str; 2] = ["scripts", "forms"];

/// A published definition as the draft has it, without the copies of the
/// scripts and forms: who sees a run need not be allowed to read those.
pub fn without_copies(mut v: Value) -> Value {
    if let Some(o) = v.as_object_mut() {
        COPIES.iter().for_each(|k| {
            o.remove(*k);
        });
    }
    v
}

/// The definition to publish: the draft with copies of the scripts and the
/// action forms that were checked. Copies a draft claims to have are dropped.
fn freeze(draft: &Value, d: &Definition, k: &Known) -> Value {
    let mut frozen = without_copies(draft.clone());
    let scripts: serde_json::Map<String, Value> = d
        .actions
        .iter()
        .filter_map(|a| a.script)
        .filter_map(|id| k.scripts.get(&id).map(|s| (id, s)))
        .map(|(id, s)| {
            let copy = serde_json::json!({ "name": s.name, "source": s.source });
            (id.to_string(), copy)
        })
        .collect();
    let forms: serde_json::Map<String, Value> = d
        .actions
        .iter()
        .filter_map(|a| a.form)
        .filter_map(|id| k.asks.get(&id).map(|f| (id.to_string(), f.clone())))
        .collect();
    if let Some(o) = frozen.as_object_mut() {
        o.remove("based_on");
        o.insert("scripts".into(), scripts.into());
        o.insert("forms".into(), forms.into());
    }
    frozen
}

/// Freezes the stored draft as version `v`, with its scripts and action
/// forms. Needs the right to publish on the workflow and read on those.
/// The tests of its scripts run first, as the setting
/// `scripts.tests_before_publish` says; what it returns are the tests that
/// did not pass, when it only warns.
pub async fn publish(db: &PgPool, who: &Actor, id: Uuid, v: &str) -> AppResult<Vec<String>> {
    let v: Version = v.parse()?;
    let (_, draft, rights) = load(db, who, id).await?;
    need(&rights, PUBLISH, "publish this workflow")?;
    let d = parse(&draft)?;
    let k = known(db, who, &d).await?;
    let found = check(&d, &k);
    if !found.errors.is_empty() {
        let all: Vec<_> = found.errors.into_iter().map(|p| p.message).collect();
        return Err(AppError::BadRequest(format!(
            "this workflow cannot be published yet. {}",
            all.join(" ")
        )));
    }
    let warnings = run_tests(db, who, &d).await?;
    let frozen = freeze(&draft, &d, &k);
    let by = who.signature(db).await?;

    let mut tx = db.begin().await?;
    // One publisher at a time, and only of the draft checked above.
    let now: Option<Value> =
        sqlx::query_scalar("select form_data from objects where id = $1 for update")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    if now.as_ref() != Some(&draft) {
        return Err(AppError::Conflict(
            "someone changed the workflow just now; look at it and publish again".into(),
        ));
    }
    let versions: Vec<Published> = published(&mut *tx, id)
        .await?
        .into_iter()
        .map(|r| r.0)
        .collect();
    check_version(&versions, &d, v, &frozen)?;
    sqlx::query(
        "insert into workflow_versions \
         (workflow_id, major, minor, patch, definition, published_by, published_by_name) \
         values ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(v.major)
    .bind(v.minor)
    .bind(v.patch)
    .bind(&frozen)
    .bind(who.user_id)
    .bind(by)
    .execute(&mut *tx)
    .await?;
    // Further edits of the draft follow this version.
    sqlx::query(
        "update objects set form_data = jsonb_set(form_data, '{based_on}', to_jsonb($2::text)), \
         updated_at = now() where id = $1",
    )
    .bind(id)
    .bind(v.to_string())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(warnings)
}

/// Runs the tests of the scripts a workflow calls, as the setting says:
/// refuses when they must pass and do not, or names those that do not.
async fn run_tests(db: &PgPool, who: &Actor, d: &Definition) -> AppResult<Vec<String>> {
    use crate::settings::TESTS_BEFORE_PUBLISH;
    let how = crate::settings::system(db, &[TESTS_BEFORE_PUBLISH]).await?;
    let how = how[0].as_str().unwrap_or("warn");
    if how == "off" {
        return Ok(Vec::new());
    }
    let scripts: HashSet<Uuid> = d.actions.iter().filter_map(|a| a.script).collect();
    let tests = crate::script_test::tests_of(db, who, &scripts).await?;
    let bad = crate::script_test::run_tests(db, who, &tests)
        .await?
        .not_green();
    if how == "require" && !bad.is_empty() {
        return Err(AppError::BadRequest(format!(
            "this workflow cannot be published while its tests do not pass. {}",
            bad.join(" ")
        )));
    }
    Ok(bad)
}

/// Whether the object has published versions; it must stay a workflow then.
pub async fn is_published(db: &PgPool, id: Uuid) -> AppResult<bool> {
    Ok(
        sqlx::query_scalar(
            "select exists (select 1 from workflow_versions where workflow_id = $1)",
        )
        .bind(id)
        .fetch_one(db)
        .await?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const FORM: Uuid = Uuid::from_u128(0xf1);
    const ASK: Uuid = Uuid::from_u128(0xf2);
    const GROUP: Uuid = Uuid::from_u128(0xf3);
    const SCRIPT: Uuid = Uuid::from_u128(0xf4);
    const REQUESTS: Uuid = Uuid::from_u128(0xf5);
    const PAYROLL: Uuid = Uuid::from_u128(0xf6);
    const ANN: Uuid = Uuid::from_u128(0xa1);
    const BOB: Uuid = Uuid::from_u128(0xa2);
    const NOBODY: Uuid = Uuid::from_u128(0xf7);

    fn entry(principal: Uuid, rights: &[&str], targets: Option<&[Uuid]>) -> KnownEntry {
        KnownEntry {
            principal,
            role: principal == access::OWNER_ROLE,
            name: if principal == access::OWNER_ROLE {
                "Owner"
            } else {
                "a group"
            }
            .into(),
            rights: rights.iter().map(|r| r.to_string()).collect(),
            targets: targets.map(<[Uuid]>::to_vec),
        }
    }

    fn policy(name: &str, entries: Vec<KnownEntry>, readers: &[Uuid]) -> KnownPolicy {
        KnownPolicy {
            name: name.into(),
            entries,
            readers: readers.to_vec(),
        }
    }

    fn all_known() -> Known {
        Known {
            forms: [
                (FORM, "form-definition".to_string()),
                (ASK, "workflow-action-form".to_string()),
            ]
            .into(),
            principals: [(GROUP, "group".to_string())].into(),
            rights: [("write".to_string(), true), ("approve".to_string(), true)].into(),
            scripts: [(SCRIPT, script_with(&[]))].into(),
            // Everyone writes a request, GROUP (Bob) approves it.
            policies: [(
                REQUESTS,
                policy(
                    "Requests",
                    vec![
                        entry(EVERYONE, &["read", "write"], None),
                        entry(GROUP, &["approve"], None),
                    ],
                    &[EVERYONE],
                ),
            )]
            .into(),
            users: [
                (EVERYONE, [ANN, BOB].into()),
                (GROUP, [BOB].into()),
                (NOBODY, HashSet::new()),
            ]
            .into(),
            ..Default::default()
        }
    }

    fn script_with(problems: &[&str]) -> KnownScript {
        let problem = |m: &&str| script::Problem {
            line: Some(3),
            column: None,
            message: m.to_string(),
        };
        KnownScript {
            name: "Limit".into(),
            source: String::new(),
            checked: script::Checked {
                problems: problems.iter().map(problem).collect(),
                offered: false,
                result: true,
            },
        }
    }

    /// draft -submit-> waiting -approve-> approved | waiting
    fn sample() -> Value {
        json!({
            "title": "Purchase", "form": FORM, "start": "draft",
            "states": [
                {"key": "draft", "title": "Draft", "policy": REQUESTS},
                {"key": "waiting", "title": "Waiting", "handover": GROUP},
                {"key": "approved", "title": "Approved"}
            ],
            "actions": [
                {"key": "submit", "title": "Submit", "right": "write", "states": ["draft"],
                 "results": [{"key": "ok", "title": "OK"}]},
                {"key": "approve", "title": "Approve", "right": "approve", "form": ASK,
                 "script": SCRIPT, "states": ["waiting"],
                 "results": [{"key": "ok", "title": "OK"}, {"key": "more", "title": "Needs more"}]}
            ],
            "transitions": [
                {"state": "draft", "action": "submit", "result": "ok", "to": "waiting"},
                {"state": "waiting", "action": "approve", "result": "ok", "to": "approved"},
                {"state": "waiting", "action": "approve", "result": "more", "to": "waiting"}
            ]
        })
    }

    fn found(v: &Value) -> (Vec<String>, Vec<String>) {
        found_with(v, &all_known())
    }

    fn found_with(v: &Value, k: &Known) -> (Vec<String>, Vec<String>) {
        let f = check(&parse(v).unwrap(), k);
        let text = |p: Vec<Problem>| -> Vec<String> {
            let all = p.into_iter().map(|p| p.message);
            all.collect()
        };
        (text(f.errors), text(f.warnings))
    }

    /// Adds `old`, retired by an automatic action leading to `to`.
    fn retire(v: &mut Value, old: &str, to: &str) {
        let push = |v: &mut Value, k: &str, x: Value| v[k].as_array_mut().unwrap().push(x);
        let key = format!("retire_{old}");
        push(v, "states", json!({"key": old, "title": old}));
        push(
            v,
            "actions",
            json!({"key": key, "title": key, "epsilon": true, "states": [old],
                   "results": [{"key": "ok", "title": "OK"}]}),
        );
        push(
            v,
            "transitions",
            json!({"state": old, "action": key, "result": "ok", "to": to}),
        );
    }

    #[test]
    fn a_complete_workflow_has_no_problems() {
        assert_eq!(found(&sample()), (vec![], vec![]));
    }

    #[test]
    fn scripts_are_checked_with_the_workflow() {
        let mut k = all_known();
        k.scripts.insert(SCRIPT, script_with(&["bad"]));
        let (errors, _) = found_with(&sample(), &k);
        assert_eq!(errors, ["“Approve”, script “Limit” line 3: bad."]);
        k.scripts.clear();
        assert!(found_with(&sample(), &k).0[0].contains("does not exist"));

        let mut v = sample();
        v["actions"][1]["script"] = Value::Null;
        assert!(found(&v).1[0].contains("no script to choose one"));

        let mut v = sample();
        retire(&mut v, "old", "draft");
        v["actions"][2]["script"] = json!(SCRIPT);
        assert!(found(&v).0[0].contains("cannot have a script"));
    }

    #[test]
    fn an_empty_draft_says_what_is_missing() {
        let (errors, _) = found(&json!({}));
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(parse(&json!({"states": "many"})).is_err());
    }

    #[test]
    fn broken_workflows_are_refused() {
        type Break = fn(&mut Value);
        let cases: [(&str, Break); 11] = [
            ("has no next state for the result “Needs more”", |v| {
                v["transitions"].as_array_mut().unwrap().pop();
            }),
            ("which does not exist", |v| {
                v["transitions"][0]["to"] = json!("nowhere");
            }),
            ("No state offers “Submit”", |v| {
                v["actions"][0]["states"] = json!([]);
            }),
            ("does not say which right", |v| {
                v["actions"][0]["right"] = json!(null);
            }),
            ("not an action of the access policies", |v| {
                v["actions"][0]["right"] = json!("sing");
            }),
            ("start state “gone” does not exist", |v| {
                v["start"] = json!("gone");
            }),
            ("not a workflow action form", |v| {
                v["actions"][1]["form"] = json!(FORM);
            }),
            ("not a form definition", |v| v["form"] = json!(ASK)),
            ("a group that does not exist", |v| {
                v["states"][0]["handover"] = json!(FORM);
            }),
            ("Two states have the key", |v| {
                v["states"][2]["key"] = json!("draft");
            }),
            ("that is not there", |v| {
                v["actions"][0]["results"][0]["key"] = json!("ok");
                let t =
                    json!({"state": "approved", "action": "submit", "result": "ok", "to": "draft"});
                v["transitions"].as_array_mut().unwrap().push(t);
            }),
        ];
        for (want, break_it) in cases {
            let mut v = sample();
            break_it(&mut v);
            let (errors, _) = found(&v);
            assert!(
                errors.iter().any(|e| e.contains(want)),
                "{want}: {errors:?}"
            );
        }
    }

    #[test]
    fn automatic_actions_retire_a_state_but_never_chain() {
        let mut v = sample();
        retire(&mut v, "old", "draft");
        // Nothing leads to the retired state, and that is fine.
        assert_eq!(found(&v), (vec![], vec![]));

        retire(&mut v, "older", "old");
        let (errors, _) = found(&v);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("has an automatic action itself"));

        let mut v = sample();
        retire(&mut v, "old", "old");
        assert_eq!(found(&v).0.len(), 1);
    }

    #[test]
    fn unreachable_states_and_endless_runs_are_warned_about() {
        let mut v = sample();
        v["states"]
            .as_array_mut()
            .unwrap()
            .push(json!({"key": "island", "title": "Island"}));
        let (errors, warnings) = found(&v);
        assert!(errors.is_empty());
        assert!(warnings[0].contains("cannot be reached"), "{warnings:?}");

        let mut v = sample();
        v["actions"][0]["states"] = json!(["draft", "approved"]);
        v["transitions"]
            .as_array_mut()
            .unwrap()
            .push(json!({"state": "approved", "action": "submit", "result": "ok", "to": "draft"}));
        assert!(found(&v).1[0].contains("never finishes"));
    }

    #[test]
    fn state_policies_are_checked() {
        let mut v = sample();
        // Waiting puts the run under Payroll.
        v["states"][1]["policy"] = json!(PAYROLL);
        let (errors, _) = found(&v);
        assert_eq!(
            errors,
            ["“Waiting” names an access policy that does not exist, or that you may not read."]
        );

        // Payroll lets nobody approve, and Requests lets nobody switch to it.
        let mut k = all_known();
        k.policies.insert(
            PAYROLL,
            policy(
                "Payroll",
                vec![entry(EVERYONE, &["read"], None)],
                &[EVERYONE],
            ),
        );
        let (errors, _) = found_with(&v, &k);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("gives nobody the right its actions need (“approve”)"));
        assert!(errors[1].contains("“Requests” lets nobody put it under “Payroll”"));

        // Bob approves under Payroll; under Requests only Bob may switch to
        // it, but Ann submits: nobody may do both.
        k.policies.insert(
            PAYROLL,
            policy(
                "Payroll",
                vec![entry(GROUP, &["read", "approve"], None)],
                &[EVERYONE],
            ),
        );
        let requests = k.policies.get_mut(&REQUESTS).unwrap();
        requests
            .entries
            .push(entry(GROUP, &["change-policy"], Some(&[PAYROLL])));
        requests.entries[0].rights = vec!["read".into()];
        requests.entries.push(entry(ANN, &["write"], None));
        k.users.insert(ANN, [ANN].into());
        let (errors, _) = found_with(&v, &k);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("nobody who may do “Submit” may also put it under “Payroll”"));

        // Everyone may switch, but only towards another policy.
        let requests = k.policies.get_mut(&REQUESTS).unwrap();
        requests
            .entries
            .push(entry(EVERYONE, &["change-policy"], Some(&[FORM])));
        assert_eq!(found_with(&v, &k).0.len(), 1);
        // Towards Payroll: fine, as long as they may read it.
        let requests = k.policies.get_mut(&REQUESTS).unwrap();
        requests.entries.last_mut().unwrap().targets = Some(vec![PAYROLL]);
        assert_eq!(found_with(&v, &k), (vec![], vec![]));
        k.policies.get_mut(&PAYROLL).unwrap().readers = vec![NOBODY];
        let (errors, _) = found_with(&v, &k);
        assert!(errors[0].contains("may read that policy"), "{errors:?}");
        k.policies.get_mut(&PAYROLL).unwrap().readers = vec![EVERYONE];

        // Only the owner approves: a warning, a hand-over must see to it.
        k.policies.get_mut(&PAYROLL).unwrap().entries =
            vec![entry(access::OWNER_ROLE, &["read", "approve"], None)];
        let (errors, warnings) = found_with(&v, &k);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            warnings,
            [
                "In “Waiting”, under “Payroll”, only Owner may do its actions: a hand-over must bring the run to the right person."
            ]
        );

        // Without a policy on the start state, the folder decides at first.
        let mut v = sample();
        v["states"][0]["policy"] = Value::Null;
        v["states"][1]["policy"] = json!(REQUESTS);
        let (_, warnings) = found(&v);
        assert_eq!(
            warnings,
            [
                "Until a state names an access policy, who may act depends on the folder a run is started in: “Draft”."
            ]
        );
        v["states"][1]["policy"] = Value::Null;
        let (_, warnings) = found(&v);
        assert_eq!(
            warnings,
            [
                "No state names an access policy, so who may act depends on the folder each run is started in."
            ]
        );

        // Whoever starts a run should see it.
        let mut k = all_known();
        k.policies.get_mut(&REQUESTS).unwrap().entries[0] = entry(EVERYONE, &["write"], None);
        let (_, warnings) = found_with(&sample(), &k);
        assert_eq!(
            warnings,
            [
                "“Requests” gives neither Owner nor Everyone “read”: whoever starts a run may not see it."
            ]
        );
    }

    #[test]
    fn versions_are_suggested_and_checked() {
        let ver = |s: &str| s.parse::<Version>().unwrap();
        for bad in ["1.0", "1.0.0.0", "1.x.0", "+1.0.0", "", "1.0.99999999999"] {
            assert!(bad.parse::<Version>().is_err(), "{bad}");
        }
        let v1 = sample();
        let d = parse(&v1).unwrap();
        assert_eq!(suggest(&[], &d).0, ver("1.0.0"));

        let mut versions = vec![(ver("1.0.0"), v1.clone()), (ver("1.2.0"), v1.clone())];
        assert_eq!(suggest(&versions, &d).0, ver("1.2.1"));

        // Without the state "approved" it is a new major version.
        let mut v2 = v1.clone();
        v2["states"].as_array_mut().unwrap().pop();
        let d2 = parse(&v2).unwrap();
        assert_eq!(
            suggest(&versions, &d2),
            (ver("2.0.0"), vec!["approved".to_string()])
        );
        assert!(check_version(&versions, &d2, ver("1.3.0"), &v2).is_err());
        assert!(check_version(&versions, &d2, ver("2.0.0"), &v2).is_ok());

        // Not newer, or not changed.
        let mut fixed = v1.clone();
        fixed["title"] = json!("Purchases");
        assert!(check_version(&versions, &d, ver("1.1.0"), &fixed).is_err());
        assert!(check_version(&versions, &d, ver("1.2.0"), &fixed).is_err());
        assert!(check_version(&versions, &d, ver("1.2.1"), &v1).is_err());
        assert!(check_version(&versions, &d, ver("1.2.1"), &fixed).is_ok());

        // An old major version can still be fixed after a newer one is out.
        versions.push((ver("2.0.0"), v2));
        fixed["based_on"] = json!("1.2.0");
        let d = parse(&fixed).unwrap();
        assert_eq!(suggest(&versions, &d).0, ver("1.2.1"));
        assert!(check_version(&versions, &d, ver("1.2.1"), &fixed).is_ok());
    }
}
