//! Workflow scripts: checking them, and running them.
//!
//! A script is Starlark code with one or both of the functions `offered(run)`
//! and `result(run, input)`. Checking parses it and looks for names that do
//! not exist, without running any of it. Running calls one of the functions
//! with limits on time, steps and memory. See `docs/workflow.md`.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
};

use serde::Serialize;
use starlark::{
    analysis::AstModuleLint,
    any::ProvidesStaticType,
    codemap::{CodeMap, FileSpan, Span},
    environment::{Globals, GlobalsBuilder, LibraryExtension, Module},
    eval::Evaluator,
    starlark_module,
    syntax::{
        AstModule, Dialect,
        ast::{ParameterP, StmtP},
    },
    values::{
        Heap, Value as Sv,
        none::{NoneOr, NoneType},
        structs::AllocStruct,
    },
};
use uuid::Uuid;

use crate::error::{AppError, AppResult};

/// Bytes a script may have. It also bounds how deep its code can nest, see
/// [`STACK`].
pub const MAX_SIZE: usize = 64 * 1024;

/// The parser recurses into nested code. A stack this big holds the deepest
/// nesting that fits into [`MAX_SIZE`]; memory is used only as it is touched.
pub const STACK: usize = 1024 * 1024 * 1024;

/// Limits of one call: loop rounds and function calls, the Starlark heap,
/// time, and how deep calls nest. The settings `scripts.max_*` set them.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub ticks: u64,
    pub heap: usize,
    pub time: std::time::Duration,
    pub depth: usize,
    /// How often one call may look up relations with `related`.
    pub lookups: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            ticks: 1_000_000,
            heap: 64 * 1024 * 1024,
            time: std::time::Duration::from_secs(3),
            depth: 200,
            lookups: 50,
        }
    }
}

/// The limits of a call, as the settings say.
pub async fn limits(db: &sqlx::PgPool) -> AppResult<Limits> {
    use crate::settings::{SCRIPT_DEPTH, SCRIPT_LOOKUPS, SCRIPT_MIB, SCRIPT_SECONDS, SCRIPT_STEPS};
    let v = crate::settings::system(
        db,
        &[
            SCRIPT_STEPS,
            SCRIPT_MIB,
            SCRIPT_SECONDS,
            SCRIPT_DEPTH,
            SCRIPT_LOOKUPS,
        ],
    )
    .await?;
    let n = |i: usize| v[i].as_u64().unwrap_or(1).max(1);
    Ok(Limits {
        ticks: n(0),
        heap: n(1) as usize * 1024 * 1024,
        time: std::time::Duration::from_secs(n(2)),
        depth: n(3) as usize,
        lookups: n(4),
    })
}

/// The language: standard Starlark with f-strings, without `load`.
pub fn dialect() -> Dialect {
    Dialect {
        enable_load: false,
        enable_f_strings: true,
        ..Dialect::Standard
    }
}

/// How many explanations one call keeps, and how long each may be.
const MAX_SAID: usize = 20;
const MAX_SAID_CHARS: usize = 1000;

/// How many relations one step's script may make or remove.
const MAX_CHANGES: usize = 100;

/// At most this many relations come back from one `related` call.
pub const MAX_RELATED: i64 = 500;

/// Looks up the relations of an object for `related(object, kind)`, with the
/// rights of the user the script runs for: the same items as `run.related`.
/// `Err` is a failure of the lookup, for the script's error.
pub type Lookup = Box<dyn Fn(Uuid, Option<&str>) -> Result<Vec<serde_json::Value>, String> + Send>;

/// A relation a script makes or removes with `relate` or `unrelate`. They
/// happen when the step is taken, in its transaction; see
/// `crate::runs::step`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub enum Change {
    Relate { kind: String, from: Uuid, to: Uuid },
    Unrelate { relation: Uuid },
}

/// What a call gathers besides its value: the explanations the script gave
/// with `explain`, the relations it makes or removes, and, when tests run,
/// what they need. See [`crate::script_test`].
#[derive(ProvidesStaticType, Default)]
pub struct Ctx {
    pub said: RefCell<Vec<String>>,
    pub tests: Option<crate::script_test::Tests>,
    /// How `related` finds relations; none in tests, which have
    /// [`Ctx::fake_related`] instead.
    pub lookup: Option<Lookup>,
    /// In tests: the relations of the made-up objects, by id.
    pub fake_related: RefCell<HashMap<String, Vec<serde_json::Value>>>,
    /// How often `related` was called, and how often it may be.
    pub lookups: Cell<u64>,
    pub max_lookups: u64,
    pub changes: RefCell<Vec<Change>>,
}

impl Ctx {
    /// The explanations so far, taken away.
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.said.borrow_mut())
    }

    /// The relations to make or remove so far, taken away.
    pub fn take_changes(&self) -> Vec<Change> {
        std::mem::take(&mut *self.changes.borrow_mut())
    }

    fn change(&self, c: Change) -> anyhow::Result<NoneType> {
        let mut all = self.changes.borrow_mut();
        if all.len() >= MAX_CHANGES {
            anyhow::bail!("a step makes or removes at most {MAX_CHANGES} relations");
        }
        all.push(c);
        Ok(NoneType)
    }
}

/// The context of a call, from inside a built-in function.
pub fn ctx<'a>(eval: &'a Evaluator) -> Option<&'a Ctx> {
    eval.extra.and_then(|e| e.downcast_ref::<Ctx>())
}

/// The id a value stands for: an id as text, or anything with a field (or
/// a key) `field`, such as an item of `run.related` or `run` itself.
fn id_of<'v>(v: Sv<'v>, field: &str, heap: Heap<'v>, what: &str) -> anyhow::Result<Uuid> {
    let text = match v.unpack_str() {
        Some(s) => Some(s.to_string()),
        None => match v.get_attr(field, heap) {
            Ok(Some(x)) => x.unpack_str().map(str::to_string),
            _ => v
                .at(heap.alloc(field), heap)
                .ok()
                .and_then(|x| x.unpack_str().map(str::to_string)),
        },
    };
    let Some(text) = text else {
        anyhow::bail!(
            "{what}: give an id, or something with a field `{field}`, not {}",
            v.get_type()
        );
    };
    Uuid::parse_str(text.trim())
        .map_err(|_| anyhow::anyhow!("{what}: “{text}” is not the id of an object"))
}

#[starlark_module]
fn officia_globals(builder: &mut GlobalsBuilder) {
    /// Says why: the people using the workflow see it next to the action or
    /// the step.
    fn explain(
        #[starlark(require = pos)] why: Sv,
        eval: &mut Evaluator,
    ) -> anyhow::Result<NoneType> {
        let text = why
            .unpack_str()
            .map_or_else(|| why.to_str(), str::to_string);
        let text = text.trim();
        if let Some(c) = ctx(eval)
            && !text.is_empty()
        {
            let mut said = c.said.borrow_mut();
            if said.len() < MAX_SAID {
                said.push(text.chars().take(MAX_SAID_CHARS).collect());
            }
        }
        Ok(NoneType)
    }

    /// The relations of an object, as `run.related` has them for the run:
    /// each to an object the user may read, with its data. `kind` keeps
    /// those of one kind. None when the user may not read the object.
    fn related<'v>(
        #[starlark(require = pos)] object: Sv<'v>,
        #[starlark(default = NoneOr::None)] kind: NoneOr<&str>,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<Sv<'v>> {
        let heap = eval.heap();
        let id = id_of(object, "id", heap, "related")?;
        let kind = kind.into_option();
        let c = ctx(eval).ok_or_else(|| anyhow::anyhow!("related: not here"))?;
        let n = c.lookups.get() + 1;
        if n > c.max_lookups {
            anyhow::bail!(
                "related was called more than {} times; ask an administrator to raise \
                 “Relation lookups of a script” if this is needed",
                c.max_lookups
            );
        }
        c.lookups.set(n);
        let items = match &c.lookup {
            Some(look) => look(id, kind).map_err(|e| anyhow::anyhow!("related: {e}"))?,
            None => c
                .fake_related
                .borrow()
                .get(&id.to_string())
                .into_iter()
                .flatten()
                .filter(|r| kind.is_none_or(|k| r["kind"] == k))
                .cloned()
                .collect(),
        };
        let items: Vec<Sv<'v>> = items
            .iter()
            .map(|x| match x {
                serde_json::Value::Object(o) => to_struct(heap, o),
                x => heap.alloc(x),
            })
            .collect();
        Ok(heap.alloc(items))
    }

    /// Relates two objects by a kind, by its name, when the step is taken:
    /// `from` is to `to` what the kind's title says. Each may be an id or
    /// anything with an `id`. In `offered` it does nothing.
    fn relate<'v>(
        #[starlark(require = pos)] kind: &str,
        #[starlark(require = pos)] from: Sv<'v>,
        #[starlark(require = pos)] to: Sv<'v>,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<NoneType> {
        let heap = eval.heap();
        let from = id_of(from, "id", heap, "relate")?;
        let to = id_of(to, "id", heap, "relate")?;
        if from == to {
            anyhow::bail!("relate: an object is not related to itself");
        }
        let c = ctx(eval).ok_or_else(|| anyhow::anyhow!("relate: not here"))?;
        c.change(Change::Relate {
            kind: kind.trim().to_string(),
            from,
            to,
        })
    }

    /// Removes a relation when the step is taken: an item of `run.related`
    /// or of `related(…)`, or its `relation_id`. In `offered` it does
    /// nothing.
    fn unrelate<'v>(
        #[starlark(require = pos)] relation: Sv<'v>,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> anyhow::Result<NoneType> {
        let heap = eval.heap();
        let relation = id_of(relation, "relation_id", heap, "unrelate")?;
        let c = ctx(eval).ok_or_else(|| anyhow::anyhow!("unrelate: not here"))?;
        c.change(Change::Unrelate { relation })
    }
}

/// What scripts can use: standard Starlark and `explain`.
pub fn globals() -> Globals {
    globals_with(|_| {})
}

/// [`globals`] with more, for tests.
pub fn globals_with(more: impl FnOnce(&mut GlobalsBuilder)) -> Globals {
    let mut b = GlobalsBuilder::extended_by(&[LibraryExtension::StructType]);
    officia_globals(&mut b);
    more(&mut b);
    b.build()
}

/// The names [`globals`] has, for checking that a name exists.
pub fn global_names(g: &Globals) -> HashSet<String> {
    g.names().map(|n| n.as_str().to_string()).collect()
}

/// Something wrong in a script. Lines and columns count from 1.
#[derive(Clone, Debug, Serialize)]
pub struct Problem {
    pub line: Option<usize>,
    pub column: Option<usize>,
    pub message: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Checked {
    pub problems: Vec<Problem>,
    /// Which of the two functions it has.
    pub offered: bool,
    pub result: bool,
}

impl Checked {
    pub fn problem(&mut self, at: Option<&FileSpan>, message: impl Into<String>) {
        let at = at.map(|s| s.resolve_span().begin);
        self.problems.push(Problem {
            line: at.map(|p| p.line + 1),
            column: at.map(|p| p.column + 1),
            message: message.into(),
        });
    }
}

/// The size a script may have: the setting `scripts.max_kib`, never more
/// than [`MAX_SIZE`].
pub async fn max_size(db: &sqlx::PgPool) -> AppResult<usize> {
    let kib = crate::settings::int(db, crate::settings::SCRIPT_KIB).await?;
    Ok((kib.max(1) as usize * 1024).min(MAX_SIZE))
}

/// Checks a script that may have at most `max` bytes. An error is a failure
/// of the check, not of the script.
pub async fn check(source: String, max: usize) -> AppResult<Checked> {
    let max = max.min(MAX_SIZE);
    if source.len() > max {
        let mut c = Checked::default();
        c.problem(None, format!("a script can be at most {} KiB", max / 1024));
        return Ok(c);
    }
    let failed = |e: String| AppError::Internal(anyhow::anyhow!("cannot check a script: {e}"));
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("script-check".into())
        .stack_size(STACK)
        .spawn(move || tx.send(check_now(source)))
        .map_err(|e| failed(e.to_string()))?;
    rx.await.map_err(|e| failed(e.to_string()))
}

fn check_now(source: String) -> Checked {
    let mut c = Checked::default();
    let map = CodeMap::new("script".into(), source.clone());
    let ast = match AstModule::parse("script", source, &dialect()) {
        Ok(ast) => ast,
        Err(e) => {
            c.problem(e.span(), e.without_diagnostic().to_string());
            return c;
        }
    };
    let span = |s: Span| map.file_span(s);

    let one = [ast.statement().clone()];
    let top = match &ast.statement().node {
        StmtP::Statements(all) => all.as_slice(),
        _ => &one,
    };
    for s in top {
        let StmtP::Def(def) = &s.node else { continue };
        let name = def.name.node.ident.as_str();
        let (wanted, has) = match name {
            "offered" => ("offered(run)", &mut c.offered),
            "result" => ("result(run, input)", &mut c.result),
            _ => continue,
        };
        let twice = std::mem::replace(has, true);
        let at = span(def.name.span);
        if twice {
            c.problem(Some(&at), format!("there are two functions `{name}`"));
        }
        // Called with one or two values by position; more may have defaults.
        let count = if name == "offered" { 1 } else { 2 };
        let required = def
            .params
            .iter()
            .filter(|p| matches!(p.node, ParameterP::Normal(_, _, None)))
            .count();
        let plain = def
            .params
            .iter()
            .take(count)
            .all(|p| matches!(p.node, ParameterP::Normal(_, _, None)));
        if required != count || !plain {
            c.problem(Some(&at), format!("write this function as `{wanted}`"));
        }
    }
    if !c.offered && !c.result {
        c.problem(
            None,
            "it needs a function `offered(run)` or `result(run, input)`",
        );
    }

    lint(&ast, &global_names(&globals()), &mut c);
    c.problems.sort_by_key(|p| (p.line, p.column));
    c
}

/// Names that do not exist, and names used before they have a value.
pub fn lint(ast: &AstModule, names: &HashSet<String>, c: &mut Checked) {
    for l in ast.lint(Some(names)) {
        // The other findings are about style.
        if matches!(
            l.short_name.as_str(),
            "using-undefined" | "using-unassigned"
        ) {
            c.problem(Some(&l.location), l.problem);
        }
    }
}

/// The two functions a script may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Function {
    Offered,
    Result,
}

impl Function {
    pub fn name(self) -> &'static str {
        match self {
            Function::Offered => "offered",
            Function::Result => "result",
        }
    }
}

/// What a call left behind.
#[derive(Debug)]
pub struct Called {
    /// What the function returned; `None` when the script does not have it.
    pub returned: Option<serde_json::Value>,
    /// `run.form` after the call, as the function may have changed it.
    pub form: serde_json::Value,
    /// What the script said with `explain`, in order.
    pub explained: Vec<String>,
    /// The relations `result` makes or removes; none for `offered`.
    pub changes: Vec<Change>,
}

/// Calls a function of a script. `run` is a JSON object: its members are
/// attributes of `run`, and the members `history`, `attachments`, `related` and `user`
/// are made attributes too, one level deep; everything else, the forms
/// above all, are dictionaries. `input` is given to `result` only.
/// `lookup` answers `related(…)`; without it the script finds nothing. An
/// `Err` is the script's failure, said for the people using the workflow.
pub async fn call(
    source: String,
    function: Function,
    run: serde_json::Value,
    input: Option<serde_json::Value>,
    l: Limits,
    lookup: Option<Lookup>,
) -> AppResult<Result<Called, String>> {
    let failed = |e: String| AppError::Internal(anyhow::anyhow!("cannot run a script: {e}"));
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("script-run".into())
        .stack_size(STACK)
        .spawn(move || tx.send(call_now(source, function, run, input, l, lookup)))
        .map_err(|e| failed(e.to_string()))?;
    rx.await.map_err(|e| failed(e.to_string()))
}

/// What an error starts with when the script called `fail` itself: the rest
/// is its message, for the user as it is.
pub const SAYS: &str = "says: ";

/// Where in the script an error happened, and what it is.
fn describe(e: starlark::Error) -> String {
    describe_within(e, &Limits::default())
}

/// [`describe`], naming the limits a call ran into.
pub fn describe_within(e: starlark::Error, l: &Limits) -> String {
    let at = e.span().cloned().or_else(|| {
        let frames = &e.call_stack().frames;
        frames.iter().rev().find_map(|f| f.location.clone())
    });
    let what = e.without_diagnostic().to_string();
    let what = what.trim().trim_end_matches('.');
    if what.contains("ticks has been exceeded") {
        return format!(
            "it ran too long: more than {} loop rounds and calls",
            l.ticks
        );
    }
    if what.contains("Heap memory limit") {
        return format!("it used more than {} MiB of memory", l.heap / 1024 / 1024);
    }
    // `fail("…")`: the script refuses on purpose, and says why.
    if let Some(said) = what.strip_prefix("fail: ") {
        return format!("{SAYS}{said}");
    }
    match at {
        Some(at) => format!("line {}: {what}", at.resolve_span().begin.line + 1),
        None => what.to_string(),
    }
}

/// A JSON object as a struct, its members by name.
fn to_struct<'v>(heap: Heap<'v>, o: &serde_json::Map<String, serde_json::Value>) -> Sv<'v> {
    let fields: Vec<(&str, Sv<'v>)> = o.iter().map(|(k, v)| (k.as_str(), heap.alloc(v))).collect();
    heap.alloc(AllocStruct(fields))
}

/// `run` as the script sees it, see [`call`].
pub fn run_value<'v>(heap: Heap<'v>, run: &serde_json::Value) -> (Sv<'v>, Option<Sv<'v>>) {
    use serde_json::Value;
    let empty = serde_json::Map::new();
    let o = run.as_object().unwrap_or(&empty);
    let mut form = None;
    let fields: Vec<(&str, Sv<'v>)> = o
        .iter()
        .map(|(k, v)| {
            let sv = match (k.as_str(), v) {
                ("history" | "attachments" | "related", Value::Array(all)) => {
                    let items: Vec<Sv<'v>> = all
                        .iter()
                        .map(|x| match x {
                            Value::Object(x) => to_struct(heap, x),
                            x => heap.alloc(x),
                        })
                        .collect();
                    heap.alloc(items)
                }
                ("user", Value::Object(u)) => to_struct(heap, u),
                ("form", v) => {
                    let f = heap.alloc(v);
                    form = Some(f);
                    f
                }
                (_, v) => heap.alloc(v),
            };
            (k.as_str(), sv)
        })
        .collect();
    (heap.alloc(AllocStruct(fields)), form)
}

/// Sets the limits of a call on an evaluator; the clock starts now.
/// Returns what turns an error into words, naming the clock when it ran out.
pub fn limit(
    eval: &mut Evaluator,
    l: Limits,
) -> Result<impl Fn(starlark::Error) -> String + use<>, String> {
    let started = std::time::Instant::now();
    let err = |e: anyhow::Error| e.to_string();
    eval.set_max_tick_count(l.ticks).map_err(err)?;
    eval.set_max_heap_size(l.heap).map_err(err)?;
    eval.set_max_callstack_size(l.depth).map_err(err)?;
    let max_time = l.time;
    eval.set_check_cancelled(Box::new(move || started.elapsed() > max_time));
    Ok(move |e: starlark::Error| {
        let m = describe_within(e, &l);
        if started.elapsed() <= l.time {
            return m;
        }
        let at = m.split_once(": ").map_or("", |(at, _)| at);
        let why = format!("it ran for more than {} seconds", l.time.as_secs());
        if at.starts_with("line ") {
            format!("{at}: {why}")
        } else {
            why
        }
    })
}

/// What a function returned, as the workflow takes it.
pub fn returned(function: Function, out: Sv) -> Result<serde_json::Value, String> {
    match function {
        Function::Offered => out
            .unpack_bool()
            .map(serde_json::Value::Bool)
            .ok_or_else(|| format!("offered returned {}, not True or False", out.get_type())),
        Function::Result => out
            .unpack_str()
            .map(|s| serde_json::Value::String(s.into()))
            .ok_or_else(|| {
                format!(
                    "result returned {}, not the key of a result",
                    out.get_type()
                )
            }),
    }
}

/// `run.form` as JSON again, after a call.
pub fn form_json(f: Option<Sv>) -> Result<serde_json::Value, String> {
    f.map_or(Ok(serde_json::Value::Null), |f| {
        f.to_json_value()
            .map_err(|e| format!("run.form cannot be stored any more: {e}"))
    })
}

fn call_now(
    source: String,
    function: Function,
    run: serde_json::Value,
    input: Option<serde_json::Value>,
    l: Limits,
    lookup: Option<Lookup>,
) -> Result<Called, String> {
    let ast = AstModule::parse("script", source, &dialect()).map_err(describe)?;
    let globals = globals();
    let ctx = Ctx {
        lookup,
        max_lookups: l.lookups,
        ..Ctx::default()
    };
    Module::with_temp_heap(|module| {
        let mut eval = Evaluator::new(&module);
        eval.extra = Some(&ctx);
        let words = limit(&mut eval, l)?;
        eval.eval_module(ast, &globals).map_err(&words)?;
        // What the script said or did while it was set up does not count.
        ctx.take();
        ctx.take_changes();
        let heap = module.heap();
        let (run_v, form) = run_value(heap, &run);
        let Some(f) = module.get(function.name()) else {
            return Ok(Called {
                returned: None,
                form: form_json(form)?,
                explained: Vec::new(),
                changes: Vec::new(),
            });
        };
        let mut args = vec![run_v];
        if function == Function::Result {
            args.push(heap.alloc(input.unwrap_or(serde_json::Value::Null)));
        }
        let out = eval.eval_function(f, &args, &[]).map_err(&words)?;
        let changes = ctx.take_changes();
        Ok(Called {
            returned: Some(returned(function, out)?),
            form: form_json(form)?,
            explained: ctx.take(),
            changes: if function == Function::Result {
                changes
            } else {
                Vec::new()
            },
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn run(s: &str, f: Function, input: serde_json::Value) -> Result<Called, String> {
        let r = json!({"state": "waiting", "step": 2, "form": {"amount": 1500},
            "history": [{"action": "submit", "by": "sally"}], "user": {"name": "smaug", "groups": ["Managers"]}});
        call(s.into(), f, r, Some(input), Limits::default(), None)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn scripts_see_the_run_and_change_its_form() {
        let s = "def offered(run):\n    return run.user.name == 'smaug' and run.history[0].by == 'sally'\n\n\
                 def result(run, input):\n    run.form['note'] = 'checked'\n    \
                 return 'big' if run.form['amount'] > input['limit'] else 'ok'\n";
        let o = run(s, Function::Offered, json!(null)).await.unwrap();
        assert_eq!(o.returned, Some(json!(true)));
        let r = run(s, Function::Result, json!({"limit": 1000}))
            .await
            .unwrap();
        assert_eq!(r.returned, Some(json!("big")));
        assert_eq!(r.form, json!({"amount": 1500, "note": "checked"}));
        let r = run(
            "def result(run, i):\n    return 'x'",
            Function::Offered,
            json!(null),
        );
        assert!(r.await.unwrap().returned.is_none());
    }

    #[tokio::test]
    async fn scripts_look_up_and_change_relations() {
        let s = "def offered(run):\n    relate('x', run.id, related(run.id)[0])\n    return True\n\n\
                 def result(run, input):\n    for r in related(run.id, kind = 'a'):\n        \
                 unrelate(r)\n        relate('b', r, run.id)\n    return 'ok'\n";
        let run_id = Uuid::from_u128(1);
        let other = Uuid::from_u128(2);
        let rel = Uuid::from_u128(3);
        let lookup = move || -> Lookup {
            Box::new(move |id, kind| {
                assert_eq!(id, run_id);
                Ok(vec![
                    json!({"relation_id": rel, "kind": kind.unwrap_or("a"), "id": other}),
                ])
            })
        };
        let r = json!({"id": run_id});
        let call_it = |f, l| call(s.into(), f, r.clone(), None, Limits::default(), Some(l));
        // Offered relates nothing.
        let o = call_it(Function::Offered, lookup()).await.unwrap().unwrap();
        assert!(o.changes.is_empty());
        let c = call_it(Function::Result, lookup()).await.unwrap().unwrap();
        assert_eq!(
            c.changes,
            [
                Change::Unrelate { relation: rel },
                Change::Relate {
                    kind: "b".into(),
                    from: other,
                    to: run_id
                }
            ]
        );
        // Too many lookups, and ids that are none.
        for (s, want) in [
            (
                "def offered(run):\n    for i in range(9):\n        related(run.id)\n    return True",
                "more than 5 times",
            ),
            (
                "def offered(run):\n    related('nope')\n    return True",
                "not the id",
            ),
            (
                "def offered(run):\n    relate('a', run.id, run)\n    return True",
                "itself",
            ),
            (
                "def offered(run):\n    unrelate(run)\n    return True",
                "relation_id",
            ),
        ] {
            let l = Limits {
                lookups: 5,
                ..Limits::default()
            };
            let e = call(
                s.into(),
                Function::Offered,
                r.clone(),
                None,
                l,
                Some(lookup()),
            )
            .await
            .unwrap()
            .unwrap_err();
            assert!(e.contains(want), "{s}: {e}");
        }
    }

    #[tokio::test]
    async fn failures_say_where() {
        for (s, want) in [
            ("def offered(run):\n    return 1", "offered returned int"),
            (
                "def offered(run):\n    x = run.form['nope']\n    return True",
                "line 2: ",
            ),
            ("def offered(run):\n    return 1 // 0", "line 2: "),
            (
                "def offered(run):\n    for i in range(100000000):\n        pass\n    return True",
                "it ran too long",
            ),
            (
                "def f(n):\n    return f(n + 1)\ndef offered(run):\n    return f(0)",
                "line 2",
            ),
            (
                "def offered(run):\n    x = []\n    for i in range(9999999):\n        x.append([i, i, i, i])\n    return True",
                "it used more",
            ),
        ] {
            let e = run(s, Function::Offered, json!(null)).await.unwrap_err();
            assert!(e.starts_with(want), "{s:?}: {e}");
        }
    }

    async fn messages(s: &str) -> Vec<String> {
        let c = check(s.into(), MAX_SIZE).await.unwrap();
        c.problems
            .into_iter()
            .map(|p| format!("{}: {}", p.line.unwrap_or(0), p.message))
            .collect()
    }

    #[tokio::test]
    async fn good_scripts() {
        let s = "LIMIT = 1000\n\ndef _big(run):\n    return run.form[\"amount\"] > LIMIT\n\n\
                 def offered(run):\n    return not _big(run)\n\n\
                 def result(run, input):\n    text = f\"{LIMIT}\"\n    return \"ok\"\n";
        assert_eq!(messages(s).await, [""; 0]);
        let c = check(
            "def offered(run, extra = 1):\n    return True\n".into(),
            MAX_SIZE,
        )
        .await
        .unwrap();
        assert!(c.problems.is_empty() && c.offered && !c.result);
    }

    #[tokio::test]
    async fn bad_scripts() {
        for (s, want) in [
            ("", "0: it needs a function"),
            ("x = 1", "0: it needs a function"),
            ("def offered(run):\nreturn 1", "2: "),
            (
                "def offered():\n    return 1",
                "1: write this function as `offered(run)`",
            ),
            (
                "def result(run):\n    return 1",
                "1: write this function as `result(run, input)`",
            ),
            ("def offered(*run):\n    return 1", "1: write this"),
            ("def offered(run):\n    return rum", "2: "),
            ("load(\"x\", \"y\")\ndef offered(run):\n    return y", "1: "),
            (
                "def offered(r):\n    return 1\ndef offered(r):\n    return 2",
                "3: there are two",
            ),
            ("for x in range(9): pass", "1: "),
        ] {
            let m = messages(s).await;
            assert!(
                m.first().is_some_and(|m| m.starts_with(want)),
                "{s:?}: {m:?}"
            );
        }
    }

    #[tokio::test]
    async fn hostile_scripts_do_not_break_the_server() {
        let n = MAX_SIZE - 100;
        for (open, close) in [
            ("(", ")"),
            ("[", "]"),
            ("not ", ""),
            ("-", ""),
            ("1+", ""),
            ("x(", ")"),
            ("1 if 1 else ", ""),
            ("lambda: ", ""),
            ("{1:", "}"),
        ] {
            let k = n / (open.len() + close.len());
            let s = format!("x = {}1{}", open.repeat(k), close.repeat(k));
            assert!(!check(s, MAX_SIZE).await.unwrap().problems.is_empty());
        }
        let s = format!("x = y{}", ".a".repeat(n / 2));
        assert!(!check(s, MAX_SIZE).await.unwrap().problems.is_empty());
        assert_eq!(messages(&"#".repeat(MAX_SIZE + 1)).await.len(), 1);
    }

    /// The script editor's completions name only built-ins that exist.
    #[test]
    fn the_editor_knows_the_built_ins() {
        let api: serde_json::Value =
            serde_json::from_str(include_str!("../web/common/script-api.json")).unwrap();
        let have = global_names(&globals());
        let missing: Vec<&String> = api["builtins"]
            .as_object()
            .unwrap()
            .keys()
            .filter(|k| !["True", "False", "None"].contains(&k.as_str()) && !have.contains(*k))
            .collect();
        assert!(
            missing.is_empty(),
            "not in Starlark: {missing:?}; it has {have:?}"
        );
    }
}
