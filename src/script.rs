//! Workflow scripts: what is checked before they run.
//!
//! A script is Starlark code with one or both of the functions `offered(run)`
//! and `result(run, input)`. Checking parses it and looks for names that do
//! not exist. It never runs any of it. See `docs/workflow.md`.

use std::collections::HashSet;

use serde::Serialize;
use starlark::{
    analysis::AstModuleLint,
    codemap::{CodeMap, FileSpan, Span},
    environment::Globals,
    syntax::{
        AstModule, Dialect,
        ast::{ParameterP, StmtP},
    },
};

use crate::error::{AppError, AppResult};

/// Bytes a script may have. It also bounds how deep its code can nest, see
/// [`STACK`].
pub const MAX_SIZE: usize = 64 * 1024;

/// The parser recurses into nested code. A stack this big holds the deepest
/// nesting that fits into [`MAX_SIZE`]; memory is used only as it is touched.
const STACK: usize = 1024 * 1024 * 1024;

/// The language: standard Starlark with f-strings, without `load`.
fn dialect() -> Dialect {
    Dialect {
        enable_load: false,
        enable_f_strings: true,
        ..Dialect::Standard
    }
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
    fn problem(&mut self, at: Option<&FileSpan>, message: impl Into<String>) {
        let at = at.map(|s| s.resolve_span().begin);
        self.problems.push(Problem {
            line: at.map(|p| p.line + 1),
            column: at.map(|p| p.column + 1),
            message: message.into(),
        });
    }
}

/// Checks a script. An error is a failure of the check, not of the script.
pub async fn check(source: String) -> AppResult<Checked> {
    if source.len() > MAX_SIZE {
        let mut c = Checked::default();
        c.problem(
            None,
            format!("a script can be at most {} KiB", MAX_SIZE / 1024),
        );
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

    let names: HashSet<String> = Globals::standard()
        .names()
        .map(|n| n.as_str().to_string())
        .collect();
    for l in ast.lint(Some(&names)) {
        // The other findings are about style.
        if matches!(
            l.short_name.as_str(),
            "using-undefined" | "using-unassigned"
        ) {
            c.problem(Some(&l.location), l.problem);
        }
    }
    c.problems.sort_by_key(|p| (p.line, p.column));
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn messages(s: &str) -> Vec<String> {
        let c = check(s.into()).await.unwrap();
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
        let c = check("def offered(run, extra = 1):\n    return True\n".into())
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
            assert!(!check(s).await.unwrap().problems.is_empty());
        }
        let s = format!("x = y{}", ".a".repeat(n / 2));
        assert!(!check(s).await.unwrap().problems.is_empty());
        assert_eq!(messages(&"#".repeat(MAX_SIZE + 1)).await.len(), 1);
    }
}
