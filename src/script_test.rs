//! Tests of workflow scripts: Starlark code that calls scripts with made-up
//! runs and checks what they do. Nothing in a test touches the database: the
//! scripts it names are found before it runs, and the runs, users and steps
//! it gives them are fakes. See `docs/script-tests.md`.
//!
//! A test object holds functions named `test_…`; each is one case, and its
//! docstring says in a sentence what it shows. The names a test can use come
//! from [`PRELUDE`] and the built-ins of [`test_globals`].

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use starlark::{
    codemap::FileSpan,
    environment::{FrozenModule, Globals, GlobalsBuilder, Module},
    eval::Evaluator,
    starlark_module,
    syntax::{
        AstModule,
        ast::{AstLiteral, AstStmt, ExprP, StmtP},
    },
    values::{OwnedFrozenValue, Value as Sv, none::NoneType, structs::AllocStruct},
};
use uuid::Uuid;

use crate::{
    access::{Actor, READ, has},
    error::{AppError, AppResult},
    script::{self, Checked, Ctx, Function, Limits},
    tree,
};

/// The object type of a test.
pub const TYPE: &str = "workflow-test";

/// The names a test has besides Starlark's own: `script`, `fake`, `expect`
/// and the rest, written in Starlark on top of the built-ins below.
const PRELUDE: &str = include_str!("script_test_prelude.star");

/// What the prelude gives a test, for checking that names exist.
const OFFERED_NAMES: [&str; 6] = ["script", "fake", "expect", "skip", "todo", "explained"];

/// The scripts a test can call, by the path it names them with, and what
/// the last call said.
pub struct Tests {
    scripts: HashMap<String, Result<Loaded, String>>,
    last: RefCell<Vec<String>>,
    config: Value,
}

/// A script, set up and ready to be called.
struct Loaded {
    name: String,
    offered: Option<OwnedFrozenValue>,
    result: Option<OwnedFrozenValue>,
}

/// How a case ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Green: everything it expected happened.
    Passed,
    /// Red: an expectation was not met, or a script refused or failed
    /// where the test did not expect it.
    Failed,
    /// Yellow: `skip("…")`.
    Skipped,
    /// Yellow: `todo("…")`, behaviour described but not built yet.
    Todo,
    /// Yellow: the test itself is wrong, so it tells nothing.
    Broken,
}

/// One `test_…` function and how it ended.
#[derive(Debug, Serialize)]
pub struct Case {
    pub name: String,
    /// Its docstring: what it shows, in a sentence.
    pub doc: String,
    pub status: Status,
    pub message: Option<String>,
    /// The line of the test where it went wrong.
    pub line: Option<usize>,
}

/// What running one test object gave.
#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    /// The test's own docstring: what it is about.
    pub doc: String,
    pub cases: Vec<Case>,
    /// Why no case could run: the code does not compile, a script it names
    /// cannot be found, or its top level fails. It counts as broken.
    pub problem: Option<String>,
    pub line: Option<usize>,
}

impl Outcome {
    fn broken(message: String, line: Option<usize>) -> Self {
        Outcome {
            problem: Some(message),
            line,
            ..Outcome::default()
        }
    }

    /// Green: it ran, and no case failed or broke. Skipped ones and those
    /// to do do not count against it.
    pub fn green(&self) -> bool {
        self.problem.is_none()
            && self
                .cases
                .iter()
                .all(|c| !matches!(c.status, Status::Failed | Status::Broken))
    }
}

// ---------- telling how something ended ----------

/// Marks an error with what it means for the test; the mark survives the
/// calls it passes through.
const MARK: char = '\u{1}';

fn marked(kind: &str, message: impl std::fmt::Display) -> starlark::Error {
    starlark::Error::new_other(anyhow::anyhow!("{MARK}{kind}{MARK}{message}"))
}

/// The mark of an error and its message, when it has one.
fn mark_of(e: &starlark::Error) -> Option<(String, String)> {
    let m = e.without_diagnostic().to_string();
    let (_, rest) = m.split_once(MARK)?;
    let (kind, message) = rest.split_once(MARK)?;
    Some((kind.to_string(), message.trim().to_string()))
}

/// The line in the test where an error happened.
fn line_in_test(e: &starlark::Error) -> Option<usize> {
    let here = |s: &FileSpan| (s.filename() == "test").then(|| s.resolve_span().begin.line + 1);
    e.span().and_then(here).or_else(|| {
        e.call_stack()
            .frames
            .iter()
            .rev()
            .find_map(|f| f.location.as_ref().and_then(here))
    })
}

/// How a case ended, from what its function returned.
fn ending(
    r: Result<(), starlark::Error>,
    words: &dyn Fn(starlark::Error) -> String,
) -> (Status, Option<String>, Option<usize>) {
    let e = match r {
        Ok(()) => return (Status::Passed, None, None),
        Err(e) => e,
    };
    let line = line_in_test(&e);
    let Some((kind, message)) = mark_of(&e) else {
        return (Status::Broken, Some(words(e)), line);
    };
    let status = match kind.as_str() {
        "expect" => Status::Failed,
        "says" => {
            return (
                Status::Failed,
                Some(format!("The script refused: {message}")),
                line,
            );
        }
        "script" => Status::Failed,
        "skip" => Status::Skipped,
        "todo" => Status::Todo,
        _ => Status::Broken,
    };
    (status, Some(message), line)
}

// ---------- the built-ins of a test ----------

fn tests(c: Option<&Ctx>) -> starlark::Result<&Tests> {
    c.and_then(|c| c.tests.as_ref())
        .ok_or_else(|| marked("broken", "this works in tests only"))
}

#[starlark_module]
fn test_globals(builder: &mut GlobalsBuilder) {
    /// The name of a script the test may call, see `script` in the prelude.
    fn _script(
        #[starlark(require = pos)] path: &str,
        eval: &mut Evaluator,
    ) -> starlark::Result<String> {
        let extra = eval.extra;
        let t = tests(extra.and_then(|e| e.downcast_ref::<Ctx>()))?;
        match t.scripts.get(path) {
            Some(Ok(s)) => Ok(s.name.clone()),
            Some(Err(e)) => Err(marked(
                if e.starts_with("the script") {
                    "script"
                } else {
                    "broken"
                },
                e,
            )),
            None => Err(marked(
                "broken",
                format!(
                    "script(\"{path}\"): write the path as plain text, so it can be found before the test runs"
                ),
            )),
        }
    }

    /// Calls `offered` or `result` of a script with a copy of `run`, as a
    /// workflow step would.
    fn _call<'v>(
        #[starlark(require = pos)] path: &str,
        #[starlark(require = pos)] kind: &str,
        #[starlark(require = pos)] run: Sv<'v>,
        #[starlark(require = pos)] input: Sv<'v>,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> starlark::Result<Sv<'v>> {
        let extra = eval.extra;
        let c = extra
            .and_then(|e| e.downcast_ref::<Ctx>())
            .ok_or_else(|| marked("broken", "this works in tests only"))?;
        let t = tests(Some(c))?;
        let s = match t.scripts.get(path) {
            Some(Ok(s)) => s,
            Some(Err(e)) => return Err(marked("script", e)),
            None => return Err(marked("broken", format!("no script “{path}”"))),
        };
        let function = if kind == "offered" {
            Function::Offered
        } else {
            Function::Result
        };
        let run = run.to_json_value().map_err(|e| {
            marked(
                "broken",
                format!("this run cannot be given to a script: {e}"),
            )
        })?;
        let input = if input.is_none() {
            Value::Null
        } else {
            input.to_json_value().map_err(|e| {
                marked(
                    "broken",
                    format!("this input cannot be given to a script: {e}"),
                )
            })?
        };
        let run = fake_relations(c, run);
        let heap = eval.heap();
        let (run_v, form) = script::run_value(heap, &run);
        let f = match (function, &s.offered, &s.result) {
            (Function::Offered, Some(f), _) | (Function::Result, _, Some(f)) => f,
            (Function::Offered, None, _) => {
                *t.last.borrow_mut() = Vec::new();
                return Ok(heap.alloc(true));
            }
            (Function::Result, _, None) => {
                return Err(marked(
                    "script",
                    format!("“{}” has no function result", s.name),
                ));
            }
        };
        // SAFETY: the module's frozen heap now keeps the script's alive, and
        // the module outlives every value of its evaluation.
        let f = unsafe { f.owned_frozen_value(eval.frozen_heap()) }.to_value();
        let mut args = vec![run_v];
        if function == Function::Result {
            args.push(heap.alloc(input));
        }
        c.take();
        c.take_changes();
        c.lookups.set(0);
        let out = match eval.eval_function(f, &args, &[]) {
            Ok(out) => out,
            Err(e) => {
                // A limit of the test stops the test, whoever ran into it.
                if mark_of(&e).is_some() {
                    return Err(e);
                }
                let m = script::describe_within(e, &Limits::default());
                return Err(match m.strip_prefix(script::SAYS) {
                    Some(said) => marked("says", said),
                    None => marked("script", format!("“{}” failed, {m}", s.name)),
                });
            }
        };
        let said = c.take();
        let changes = c.take_changes();
        let got = script::returned(function, out)
            .map_err(|e| marked("script", format!("“{}”: {e}", s.name)))?;
        let why = said.join(" ");
        *t.last.borrow_mut() = said;
        Ok(match function {
            Function::Offered => heap.alloc(got.as_bool().unwrap_or(true)),
            Function::Result => {
                let form = script::form_json(form).map_err(|e| marked("script", e))?;
                let (mut related, mut unrelated) = (Vec::new(), Vec::new());
                for ch in changes {
                    match ch {
                        script::Change::Relate { kind, from, to } => {
                            related.push(serde_json::json!({"kind": kind, "from": from, "to": to}))
                        }
                        script::Change::Unrelate { relation } => {
                            unrelated.push(Value::String(relation.to_string()));
                        }
                    }
                }
                heap.alloc(AllocStruct([
                    ("key", heap.alloc(got)),
                    ("form", heap.alloc(form)),
                    ("why", heap.alloc(why)),
                    ("related", heap.alloc(Value::Array(related))),
                    ("unrelated", heap.alloc(Value::Array(unrelated))),
                ]))
            }
        })
    }

    /// Ends the case: `expect`, `skip` or `todo`.
    fn _stop(
        #[starlark(require = pos)] kind: &str,
        #[starlark(require = pos)] message: &str,
    ) -> starlark::Result<NoneType> {
        Err(marked(kind, message))
    }

    /// An id made from a label: the same every time, nobody's real one.
    fn _fake_id(#[starlark(require = pos)] label: &str) -> anyhow::Result<String> {
        const FAKES: Uuid = Uuid::from_u128(0x0ff1_c1a7_e574_4000_8000_0000_0000_0000);
        Ok(Uuid::new_v5(&FAKES, label.as_bytes()).to_string())
    }

    /// `run.config` as a new installation has it.
    fn _config<'v>(eval: &mut Evaluator<'v, '_, '_>) -> starlark::Result<Sv<'v>> {
        let extra = eval.extra;
        let t = tests(extra.and_then(|e| e.downcast_ref::<Ctx>()))?;
        Ok(eval.heap().alloc(t.config.clone()))
    }

    /// What the script said with `explain` in the last call of the test,
    /// as one text.
    fn explained(eval: &mut Evaluator) -> starlark::Result<String> {
        let extra = eval.extra;
        let t = tests(extra.and_then(|e| e.downcast_ref::<Ctx>()))?;
        Ok(t.last.borrow().join(" "))
    }

    /// Calls `f` and expects a script to refuse with `fail`, with a message
    /// that contains `contains`.
    fn expect_fail<'v>(
        #[starlark(require = pos)] f: Sv<'v>,
        #[starlark(default = "")] contains: &str,
        eval: &mut Evaluator<'v, '_, '_>,
    ) -> starlark::Result<NoneType> {
        match eval.eval_function(f, &[], &[]) {
            Ok(_) => Err(marked(
                "expect",
                "expected the script to refuse, but it did not",
            )),
            Err(e) => match mark_of(&e) {
                Some((k, said)) if k == "says" => {
                    if said.contains(contains) {
                        Ok(NoneType)
                    } else {
                        Err(marked(
                            "expect",
                            format!(
                                "expected a refusal that says “{contains}”, but it said “{said}”"
                            ),
                        ))
                    }
                }
                _ => Err(e),
            },
        }
    }
}

fn globals() -> Globals {
    script::globals_with(test_globals)
}

/// Takes what `related(…)` finds out of a made-up run: an item of
/// `run.related` may list the made-up object's own relations as `related`,
/// and so on down. The run and its form have `run.related`. The script sees
/// the run without them, as a real run is.
fn fake_relations(c: &Ctx, mut run: Value) -> Value {
    fn walk(items: &mut Value, into: &mut HashMap<String, Vec<Value>>) -> Vec<Value> {
        let mut out = Vec::new();
        for item in items.as_array_mut().into_iter().flatten() {
            if let Some(o) = item.as_object_mut()
                && let Some(mut more) = o.remove("related")
            {
                let theirs = walk(&mut more, into);
                if let Some(id) = o.get("id").and_then(Value::as_str) {
                    into.entry(id.to_string()).or_default().extend(theirs);
                }
            }
            out.push(item.clone());
        }
        out
    }
    let mut world = HashMap::new();
    let mine = walk(&mut run["related"], &mut world);
    for key in ["id", "form_id"] {
        if let Some(id) = run[key].as_str() {
            world
                .entry(id.to_string())
                .or_default()
                .extend(mine.clone());
        }
    }
    *c.fake_related.borrow_mut() = world;
    run
}

// ---------- checking ----------

/// A test as checked: what is wrong, and its cases.
#[derive(Debug, Default, Serialize)]
pub struct TestChecked {
    pub problems: Vec<script::Problem>,
    pub tests: Vec<String>,
    /// The scripts it names, by path.
    pub scripts: Vec<String>,
}

/// A `script("…")` in a test: the path, and the line.
fn named(source: &str) -> Vec<(Option<String>, usize)> {
    let mut out = Vec::new();
    let b = source.as_bytes();
    let mut i = 0;
    while let Some(k) = source[i..].find("script(") {
        let at = i + k;
        i = at + "script(".len();
        if at > 0 && (b[at - 1].is_ascii_alphanumeric() || b[at - 1] == b'_' || b[at - 1] == b'.') {
            continue;
        }
        let line = source[..at].matches('\n').count() + 1;
        // A definition of its own, `def script(`, is not a call.
        if source[..at].trim_end().ends_with("def") {
            continue;
        }
        let rest = source[i..].trim_start();
        let q = rest.chars().next();
        let path = match q {
            Some(q @ ('"' | '\'')) => rest[1..].find(q).and_then(|e| {
                let p = &rest[1..1 + e];
                rest[1 + e + 1..]
                    .trim_start()
                    .starts_with(')')
                    .then(|| p.to_string())
            }),
            _ => None,
        };
        out.push((path, line));
    }
    out
}

/// The paths of the scripts a test names, once each.
pub fn paths(source: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    named(source)
        .into_iter()
        .filter_map(|(p, _)| p)
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

fn docstring(body: &AstStmt) -> String {
    let first = match &body.node {
        StmtP::Statements(all) => all.first(),
        _ => Some(body),
    };
    match first.map(|s| &s.node) {
        Some(StmtP::Expression(e)) => match &e.node {
            ExprP::Literal(AstLiteral::String(s)) => clean_doc(&s.node),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// A docstring as one paragraph.
fn clean_doc(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The test's docstring and its `test_…` functions with theirs, in order.
fn cases(ast: &AstModule) -> (String, Vec<(String, String)>) {
    let one = [ast.statement().clone()];
    let top = match &ast.statement().node {
        StmtP::Statements(all) => all.as_slice(),
        _ => &one,
    };
    let doc = top.first().map(docstring).unwrap_or_default();
    let cases = top
        .iter()
        .filter_map(|s| match &s.node {
            StmtP::Def(d) if d.name.node.ident.starts_with("test_") => {
                Some((d.name.node.ident.clone(), docstring(&d.body)))
            }
            _ => None,
        })
        .collect();
    (doc, cases)
}

/// Checks a test without running it.
pub async fn check(source: String, max: usize) -> AppResult<TestChecked> {
    let failed = |e: String| AppError::Internal(anyhow::anyhow!("cannot check a test: {e}"));
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("test-check".into())
        .stack_size(script::STACK)
        .spawn(move || tx.send(check_now(source, max)))
        .map_err(|e| failed(e.to_string()))?;
    rx.await.map_err(|e| failed(e.to_string()))
}

fn check_now(source: String, max: usize) -> TestChecked {
    let mut c = Checked::default();
    let mut out = TestChecked::default();
    if source.len() > max.min(script::MAX_SIZE) {
        c.problem(None, format!("a test can be at most {} KiB", max / 1024));
        out.problems = c.problems;
        return out;
    }
    for (path, line) in named(&source) {
        match path {
            Some(p) => out.scripts.push(p),
            None => c.problems.push(script::Problem {
                line: Some(line),
                column: None,
                message: "write the path of the script as plain text, such as script(\"Company/Workflows/Leave/Approve\")".into(),
            }),
        }
    }
    let ast = match AstModule::parse("test", source, &script::dialect()) {
        Ok(ast) => ast,
        Err(e) => {
            c.problem(e.span(), e.without_diagnostic().to_string());
            out.problems = c.problems;
            return out;
        }
    };
    let mut names = script::global_names(&globals());
    names.extend(OFFERED_NAMES.iter().map(|n| n.to_string()));
    script::lint(&ast, &names, &mut c);
    let (_, found) = cases(&ast);
    if found.is_empty() {
        c.problem(
            None,
            "it has no tests yet: write functions whose names start with test_",
        );
    }
    out.tests = found.into_iter().map(|(n, _)| n).collect();
    c.problems.sort_by_key(|p| (p.line, p.column));
    out.problems = c.problems;
    out
}

// ---------- running ----------

/// A script a test names, as found in the database: its id, name and code,
/// or why it was not found.
pub type Found = Result<(Uuid, String, String), String>;

/// Runs a test with the scripts it names, found already. With `only`, just
/// that case.
async fn run(
    source: String,
    found: Vec<(String, Found)>,
    only: Option<String>,
    config: Value,
    l: Limits,
) -> AppResult<Outcome> {
    let failed = |e: String| AppError::Internal(anyhow::anyhow!("cannot run a test: {e}"));
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("test-run".into())
        .stack_size(script::STACK)
        .spawn(move || tx.send(run_now(source, found, only, config, l)))
        .map_err(|e| failed(e.to_string()))?;
    rx.await.map_err(|e| failed(e.to_string()))
}

/// Sets a script up, as a workflow step would: its top level runs once.
fn load(name: &str, source: String, l: Limits) -> Result<Loaded, String> {
    let ast = AstModule::parse("script", source, &script::dialect()).map_err(|e| {
        format!(
            "the script “{name}” does not compile: {}",
            e.without_diagnostic()
        )
    })?;
    let g = script::globals();
    let frozen: Result<FrozenModule, String> = Module::with_temp_heap(|module| {
        let ctx = Ctx::default();
        let mut eval = Evaluator::new(&module);
        eval.extra = Some(&ctx);
        let words = script::limit(&mut eval, l)?;
        eval.eval_module(ast, &g).map_err(&words)?;
        drop(eval);
        module.freeze().map_err(|e| format!("{e:?}"))
    });
    let frozen = frozen.map_err(|e| format!("the script “{name}” does not work: {e}"))?;
    Ok(Loaded {
        name: name.to_string(),
        offered: frozen.get(Function::Offered.name()).ok(),
        result: frozen.get(Function::Result.name()).ok(),
    })
}

fn run_now(
    source: String,
    found: Vec<(String, Found)>,
    only: Option<String>,
    config: Value,
    l: Limits,
) -> Outcome {
    let ast = match AstModule::parse("test", source, &script::dialect()) {
        Ok(ast) => ast,
        Err(e) => {
            let line = e.span().map(|s| s.resolve_span().begin.line + 1);
            return Outcome::broken(e.without_diagnostic().to_string(), line);
        }
    };
    let (doc, all) = cases(&ast);
    let scripts = found
        .into_iter()
        .map(|(path, f)| (path, f.and_then(|(_, name, src)| load(&name, src, l))))
        .collect();
    let ctx = Ctx {
        tests: Some(Tests {
            scripts,
            last: RefCell::new(Vec::new()),
            config,
        }),
        max_lookups: l.lookups,
        ..Ctx::default()
    };
    let g = globals();
    let prelude = AstModule::parse("prelude", PRELUDE.to_string(), &script::dialect())
        .expect("the prelude of tests compiles");
    Module::with_temp_heap(|module| {
        let mut out = Outcome {
            doc,
            ..Outcome::default()
        };
        let mut eval = Evaluator::new(&module);
        eval.extra = Some(&ctx);
        let words = match script::limit(&mut eval, l) {
            Ok(w) => w,
            Err(e) => return Outcome::broken(e, None),
        };
        if let Err(e) = eval.eval_module(prelude, &g) {
            return Outcome::broken(format!("the prelude of tests: {}", words(e)), None);
        }
        if let Err(e) = eval.eval_module(ast, &g) {
            let line = line_in_test(&e);
            let (status, message, _) = ending(Err(e), &words);
            let message = message.unwrap_or_default();
            return Outcome::broken(
                if status == Status::Failed {
                    format!("before the tests: {message}")
                } else {
                    message
                },
                line,
            );
        }
        drop(eval);
        for (name, doc) in all {
            if only.as_ref().is_some_and(|o| o != &name) {
                continue;
            }
            let Some(f) = module.get(&name) else { continue };
            let mut eval = Evaluator::new(&module);
            eval.extra = Some(&ctx);
            let (status, message, line) = match script::limit(&mut eval, l) {
                Ok(words) => {
                    let r = eval.eval_function(f, &[], &[]).map(|_| ());
                    ending(r, &words)
                }
                Err(e) => (Status::Broken, Some(e), None),
            };
            out.cases.push(Case {
                name,
                doc,
                status,
                message,
                line,
            });
        }
        out
    })
}

// ---------- finding tests and scripts ----------

/// Finds a script by its id, which stays when the script is moved, renamed,
/// exported and imported; or by its path: `Tree/Folder/Name` from the top,
/// or relative to the folder `base` of the test: `Name`, `./Name`,
/// `../Other/Name`.
pub async fn resolve(db: &PgPool, who: &Actor, base: Option<Uuid>, path: &str) -> AppResult<Found> {
    if let Ok(id) = Uuid::parse_str(path.trim()) {
        let rights = match tree::object_rights(db, who, id).await {
            Err(AppError::NotFound(_)) => {
                return Ok(Err(format!(
                    "there is no script with the id {id}, or you may not read it"
                )));
            }
            r => r?,
        };
        if !has(&rights, READ) {
            return Ok(Err(format!("you may not read the script {id}")));
        }
        let (ty, name, source): (String, String, Option<String>) =
            sqlx::query_as("select type, name, text_content from objects where id = $1")
                .bind(id)
                .fetch_one(db)
                .await?;
        if ty != "workflow-script" {
            return Ok(Err(format!("{id} is “{name}”, not a workflow script")));
        }
        let name = tree::placements(db, who, id)
            .await?
            .into_iter()
            .next()
            .map_or(name, |p| p.leaf_name);
        return Ok(Ok((id, name, source.unwrap_or_default())));
    }
    let parts: Vec<&str> = path
        .split('/')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let Some((last, folders)) = parts.split_last() else {
        return Ok(Err("script(\"\") names no script".into()));
    };
    let relative = path.trim_start().starts_with('.') || parts.len() == 1;
    let (mut node, rest) = if relative {
        let Some(b) = base else {
            return Ok(Err(format!(
                "“{path}” is relative to the test's folder, and this test has none yet; write the whole path, such as \"Company/Workflows/{last}\""
            )));
        };
        (b, folders)
    } else {
        let trees = tree::list_trees(db, who).await?;
        let Some(t) = trees.iter().find(|t| t.name == folders[0]) else {
            return Ok(Err(format!(
                "there is no tree “{}” for “{path}”",
                folders[0]
            )));
        };
        (t.root_id, &folders[1..])
    };
    for part in rest {
        match *part {
            "." => {}
            ".." => match tree::node(db, who, node).await?.parent_id {
                Some(p) => node = p,
                None => return Ok(Err(format!("“{path}” goes above the top of the tree"))),
            },
            _ => {
                let sub = tree::children(db, who, node).await?;
                match sub.iter().find(|n| n.name == *part) {
                    Some(n) => node = n.id,
                    None => {
                        return Ok(Err(format!(
                            "there is no folder “{part}” on the way to “{path}”"
                        )));
                    }
                }
            }
        }
    }
    let leaves = tree::leaves(db, who, node, false).await?;
    let Some(l) = leaves.iter().find(|l| l.name == *last) else {
        return Ok(Err(format!("there is no script “{last}” at “{path}”")));
    };
    if l.object_type.as_deref() != Some("workflow-script") {
        return Ok(Err(format!("“{path}” is not a workflow script")));
    }
    if !l.object_readable {
        return Ok(Err(format!("you may not read the script “{path}”")));
    }
    let source: Option<String> =
        sqlx::query_scalar("select text_content from objects where id = $1")
            .bind(l.object_id)
            .fetch_one(db)
            .await?;
    Ok(Ok((
        l.object_id,
        l.name.clone(),
        source.unwrap_or_default(),
    )))
}

/// A test object as stored: its name, code and the folder it is in.
struct Stored {
    name: String,
    path: String,
    source: String,
    base: Option<Uuid>,
}

async fn stored(db: &PgPool, who: &Actor, id: Uuid) -> AppResult<Stored> {
    let rights = tree::object_rights(db, who, id).await?;
    if !has(&rights, READ) {
        return Err(AppError::NotFound("no such test".into()));
    }
    let (ty, name, source): (String, String, Option<String>) =
        sqlx::query_as("select type, name, text_content from objects where id = $1")
            .bind(id)
            .fetch_one(db)
            .await?;
    if ty != TYPE {
        return Err(AppError::BadRequest("this is not a workflow test".into()));
    }
    let at = tree::placements(db, who, id).await?;
    let first = at.first();
    Ok(Stored {
        name: first.map_or(name, |p| p.leaf_name.clone()),
        path: first.map(|p| p.path.clone()).unwrap_or_default(),
        source: source.unwrap_or_default(),
        base: first.map(|p| p.node_id),
    })
}

/// The scripts a test names, found.
async fn found_for(
    db: &PgPool,
    who: &Actor,
    source: &str,
    base: Option<Uuid>,
) -> AppResult<Vec<(String, Found)>> {
    let mut out = Vec::new();
    for p in paths(source) {
        let f = resolve(db, who, base, &p).await?;
        out.push((p, f));
    }
    Ok(out)
}

/// One test object, run.
#[derive(Debug, Serialize)]
pub struct TestReport {
    pub id: Uuid,
    pub name: String,
    /// The folder it is in.
    pub path: String,
    /// The scripts it calls.
    pub scripts: Vec<Uuid>,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// Several tests, run.
#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub tests: Vec<TestReport>,
}

impl Report {
    /// Names the tests that are not green, with why.
    pub fn not_green(&self) -> Vec<String> {
        self.tests
            .iter()
            .filter(|t| !t.outcome.green())
            .map(|t| {
                let why = t.outcome.problem.clone().unwrap_or_else(|| {
                    let bad: Vec<&str> = t
                        .outcome
                        .cases
                        .iter()
                        .filter(|c| matches!(c.status, Status::Failed | Status::Broken))
                        .map(|c| {
                            if c.doc.is_empty() {
                                c.name.as_str()
                            } else {
                                c.doc.as_str()
                            }
                        })
                        .collect();
                    bad.join("; ")
                });
                format!("“{}”: {why}", t.name)
            })
            .collect()
    }
}

/// Runs the source of a test, saved or not; `test` is the saved test it
/// belongs to, whose folder relative paths start from.
pub async fn run_source(
    db: &PgPool,
    who: &Actor,
    source: String,
    test: Option<Uuid>,
    only: Option<String>,
) -> AppResult<Outcome> {
    let base = match test {
        Some(id) => stored(db, who, id).await?.base,
        None => None,
    };
    let found = found_for(db, who, &source, base).await?;
    let l = script::limits(db).await?;
    run(source, found, only, crate::settings::script_defaults(), l).await
}

async fn run_one(db: &PgPool, who: &Actor, id: Uuid, l: Limits) -> AppResult<TestReport> {
    let s = stored(db, who, id).await?;
    let found = found_for(db, who, &s.source, s.base).await?;
    let scripts = found
        .iter()
        .filter_map(|(_, f)| f.as_ref().ok().map(|(id, _, _)| *id))
        .collect();
    let outcome = run(s.source, found, None, crate::settings::script_defaults(), l).await?;
    Ok(TestReport {
        id,
        name: s.name,
        path: s.path,
        scripts,
        outcome,
    })
}

/// Runs tests, sorted by folder and name.
pub async fn run_tests(db: &PgPool, who: &Actor, ids: &[Uuid]) -> AppResult<Report> {
    let l = script::limits(db).await?;
    let mut tests = Vec::new();
    for id in ids {
        tests.push(run_one(db, who, *id, l).await?);
    }
    tests.sort_by(|a, b| (&a.path, &a.name).cmp(&(&b.path, &b.name)));
    Ok(Report { tests })
}

/// The tests the user may read that call any of `scripts`.
pub async fn tests_of(db: &PgPool, who: &Actor, scripts: &HashSet<Uuid>) -> AppResult<Vec<Uuid>> {
    let mut out = Vec::new();
    if scripts.is_empty() {
        return Ok(out);
    }
    for t in tree::objects_of_type(db, who, TYPE).await? {
        let s = stored(db, who, t.id).await?;
        for p in paths(&s.source) {
            if let Ok((id, _, _)) = resolve(db, who, s.base, &p).await?
                && scripts.contains(&id)
            {
                out.push(t.id);
                break;
            }
        }
    }
    Ok(out)
}

/// The scripts the draft of a workflow calls.
async fn scripts_of_workflow(db: &PgPool, id: Uuid) -> AppResult<HashSet<Uuid>> {
    let draft: Option<Value> = sqlx::query_scalar("select form_data from objects where id = $1")
        .bind(id)
        .fetch_one(db)
        .await?;
    Ok(draft
        .as_ref()
        .and_then(|d| d["actions"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|a| a["script"].as_str()?.parse().ok())
        .collect())
}

/// What to run tests of.
#[derive(Debug, Deserialize)]
pub struct Target {
    /// A test, a script, a workflow or a folder.
    pub target: Uuid,
}

/// The tests that belong to something: a test itself; the tests that call
/// a script, or any script of a workflow; every test in a folder and below.
pub async fn tests_for(db: &PgPool, who: &Actor, target: Uuid) -> AppResult<Vec<Uuid>> {
    if tree::node(db, who, target).await.is_ok() {
        let mut seen = HashSet::new();
        return Ok(tree::leaves(db, who, target, true)
            .await?
            .into_iter()
            .filter(|l| l.object_readable && l.object_type.as_deref() == Some(TYPE))
            .map(|l| l.object_id)
            .filter(|id| seen.insert(*id))
            .collect());
    }
    tree::object_rights(db, who, target).await?;
    let ty: String = sqlx::query_scalar("select type from objects where id = $1")
        .bind(target)
        .fetch_one(db)
        .await?;
    match ty.as_str() {
        TYPE => Ok(vec![target]),
        "workflow-script" => tests_of(db, who, &HashSet::from([target])).await,
        "workflow-definition" => tests_of(db, who, &scripts_of_workflow(db, target).await?).await,
        _ => Err(AppError::BadRequest(
            "tests belong to tests, workflow scripts, workflows and folders".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APPROVE: &str = r#"
LIMIT = 1000

def offered(run):
    if run.form.get("employee") == run.user.id:
        explain("Nobody approves their own request.")
        return False
    return "Managers" in run.user.groups

def result(run, input):
    if run.form.get("days", 0) > 20:
        fail("Over 20 days needs the director.")
    run.form["approved_by"] = run.user.name
    explain("Approved by a manager.")
    return "approved"
"#;

    async fn outcome(test: &str) -> Outcome {
        let found = vec![(
            "Company/Leave/Approve".to_string(),
            Ok((Uuid::nil(), "Approve".to_string(), APPROVE.to_string())),
        )];
        run(
            test.into(),
            found,
            None,
            serde_json::json!({"calendar.week_start": "monday"}),
            Limits::default(),
        )
        .await
        .unwrap()
    }

    fn statuses(o: &Outcome) -> Vec<(String, Status, Option<String>)> {
        o.cases
            .iter()
            .map(|c| (c.name.clone(), c.status, c.message.clone()))
            .collect()
    }

    #[tokio::test]
    async fn scripts_see_related_objects() {
        const WITHIN: &str = r#"
def offered(run):
    contracts = [r for r in run.related if r.relation == "belongs to"]
    if not contracts:
        explain("It belongs to no contract.")
        return False
    return run.form["amount"] <= contracts[0].data["limit"]
"#;
        let found = vec![(
            "Within".to_string(),
            Ok((Uuid::nil(), "Within".to_string(), WITHIN.to_string())),
        )];
        let o = run(
            r#""""Within the contract."""
s = script("Within")
c = fake.related("belongs to", name = "Contract 7", data = {"limit": 1000})

def test_within():
    """Within the contract's limit."""
    expect(s.offered(fake.run(form = {"amount": 900}, related = [c]))).to_be_true()
    expect(s.offered(fake.run(form = {"amount": 1100}, related = [c]))).to_be_false()

def test_no_contract():
    """Without a contract."""
    other = fake.related("has", outgoing = False)
    expect(s.offered(fake.run(form = {"amount": 1}, related = [other]))).to_be_false()
    expect(explained()).to_contain("no contract")
    expect(other["kind"]).to_be("has")
"#
            .into(),
            found,
            None,
            serde_json::json!({}),
            Limits::default(),
        )
        .await
        .unwrap();
        assert!(
            o.cases.iter().all(|c| c.status == Status::Passed),
            "{:?}",
            statuses(&o)
        );
    }

    #[tokio::test]
    async fn tests_call_scripts_with_fakes() {
        let o = outcome(
            r#""""Leave approval."""
approve = script("Company/Leave/Approve")
mia = fake.user("mia", groups = ["Managers"])
peter = fake.user("peter")

def test_manager_approves():
    """A manager approves."""
    run = fake.run(state = "manager", form = {"days": 5, "employee": peter.id}, user = mia,
                   history = [fake.step(by = peter, action = "submit")])
    expect(approve.offered(run)).to_be(True)
    out = approve.result(run)
    expect(out.key).to_be("approved")
    expect(out.form["approved_by"]).to_be("mia")
    expect(out.why).to_contain("manager")
    expect(run.form).not_to_contain("approved_by")

def test_not_own():
    """Not their own."""
    run = fake.run(form = {"employee": mia.id}, user = mia)
    expect(approve.offered(run)).to_be_false()
    expect(explained()).to_contain("own request")

def test_too_long():
    run = fake.run(form = {"days": 30}, user = mia)
    expect_fail(lambda: approve.result(run), contains = "director")

def test_wrong():
    """This one fails."""
    run = fake.run(form = {}, user = peter)
    expect(approve.offered(run)).to_be(True)

def test_refused():
    approve.result(fake.run(form = {"days": 30}, user = mia))

def test_later():
    todo("payroll")

def test_broken():
    return {}["nothing"]

def test_ids_are_stable():
    expect(fake.user("mia").id).to_be(mia.id)
    expect(fake.user("x").id).not_to_be(mia.id)
"#,
        )
        .await;
        assert_eq!(o.problem, None);
        assert_eq!(o.doc, "Leave approval.");
        let s = statuses(&o);
        let st: Vec<_> = s.iter().map(|(n, s, _)| (n.as_str(), *s)).collect();
        assert_eq!(
            st,
            [
                ("test_manager_approves", Status::Passed),
                ("test_not_own", Status::Passed),
                ("test_too_long", Status::Passed),
                ("test_wrong", Status::Failed),
                ("test_refused", Status::Failed),
                ("test_later", Status::Todo),
                ("test_broken", Status::Broken),
                ("test_ids_are_stable", Status::Passed),
            ],
            "{s:?}"
        );
        assert_eq!(o.cases[0].doc, "A manager approves.");
        assert_eq!(s[3].2.as_deref(), Some("expected True, got False"));
        assert!(o.cases[3].line.is_some());
        assert!(s[4].2.as_deref().unwrap().contains("director"), "{s:?}");
    }

    #[tokio::test]
    async fn a_missing_script_breaks_the_test() {
        let o = outcome("x = script(\"Nope/Nothing\")\ndef test_a():\n    pass\n").await;
        assert!(o.problem.unwrap().contains("plain text"));
        let o = outcome("def test_a(:\n").await;
        assert!(o.problem.is_some());
    }

    #[tokio::test]
    async fn checking_tests() {
        let c = check(
            "s = script(\"A/B\")\nt = script(name)\ndef test_x():\n    expect(1).to_be(1)\n".into(),
            script::MAX_SIZE,
        )
        .await
        .unwrap();
        assert_eq!(c.tests, ["test_x"]);
        assert_eq!(c.scripts, ["A/B"]);
        assert_eq!(c.problems.len(), 2, "{:?}", c.problems);
        let c = check("x = 1\n".into(), script::MAX_SIZE).await.unwrap();
        assert!(c.problems[0].message.contains("no tests"));
    }
}
