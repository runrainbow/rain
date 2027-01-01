//! `rain audit`: for the drop and each
//! of its dependencies, the capabilities its `rain.yml` lists and grants,
//! where its code uses each one, and every `unsafe` block and C import: the
//! places a reviewer has to look at, since the compiler's guarantees stop
//! there. It also lists every contract clause (SPEC §3, "Contracts") as
//! proved, or checked while running.

use crate::caps;
use crate::drop::Project;
use rain_diagnostics::{SourceMap, Span};
use rain_mir::{Statement, lower, proven};
use rain_syntax::ast::{Clause, Expr, ExprKind};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// A location as `file:line:col`, and its parts.
fn loc(map: &SourceMap, span: Span) -> (String, u32, u32) {
    let f = map.file(span.file);
    let lc = f.line_col(span.start);
    (f.name.clone(), lc.line, lc.col)
}

/// `unsafe` blocks and `lib` blocks in a drop's files, in source order.
/// A `lib` block: where, its name, its C functions, its annotations, and
/// the functions marked `@[NoOutside]`.
type LibUse = (Span, String, Vec<String>, Vec<Span>, Vec<String>);

fn walk(e: &Expr, unsafes: &mut Vec<Span>, libs: &mut Vec<LibUse>) {
    match &e.kind {
        ExprKind::Unsafe(_) => unsafes.push(e.span),
        ExprKind::Lib {
            name,
            funs,
            annotations,
            ..
        } => libs.push((
            e.span,
            name.text.clone(),
            funs.iter()
                .map(|f| f.c_name.as_ref().unwrap_or(&f.name).text.clone())
                .collect(),
            annotations.iter().map(|a| a.span).collect(),
            funs.iter()
                .filter(|f| f.annotations.iter().any(|a| a.path.text() == "NoOutside"))
                .map(|f| f.c_name.as_ref().unwrap_or(&f.name).text.clone())
                .collect(),
        )),
        _ => {}
    }
    for c in e.children() {
        walk(c, unsafes, libs);
    }
}

/// The contract clauses under `e`, in source order.
fn clauses<'a>(e: &'a Expr, out: &mut Vec<(Span, &'a Clause)>) {
    if let ExprKind::Contract(c) = &e.kind {
        out.push((e.span, c));
    }
    for c in e.children() {
        clauses(c, out);
    }
}

/// The clauses (file, offset) whose check is left out everywhere the
/// program checks them, by the analysis the backend leaves checks out with
/// ([`proven::find`]). One clause can be checked in several places: at each
/// return, in each copy of generic code and in each method that inherits
/// it. A proof in one of them says nothing about the others, so it counts
/// only when all have one. A clause the program never compiles (in generic
/// code nothing uses) isn't proved.
fn proved(mir: &rain_mir::Program) -> BTreeSet<(u32, u32)> {
    let (mut proved, mut checked) = (BTreeSet::new(), BTreeSet::new());
    // An override only tests its parent's `expects`, and goes on to its
    // own when they don't hold: a branch, not a check that could go.
    let tested = Statement::Hold(vec![lower::contract_mark()]);
    for f in &mir.funcs {
        let clause = |s: &Statement| matches!(s, Statement::Contract(..)) || *s == tested;
        if f.check_only
            || f.skipped
            || !f
                .blocks
                .iter()
                .any(|b| b.stmts.iter().any(|x| clause(&x.0)))
        {
            continue;
        }
        let proof = proven::find(mir, f);
        for (b, block) in f.blocks.iter().enumerate() {
            for (i, (s, span)) in block.stmts.iter().enumerate() {
                if clause(s) {
                    let holds = proof.as_ref().is_some_and(|p| p[b][i] & proven::HOLDS != 0);
                    let to = if holds { &mut proved } else { &mut checked };
                    to.insert((span.file.0, span.start));
                }
            }
        }
    }
    proved.difference(&checked).copied().collect()
}

/// The audit as JSON (`--format=json`; version 1).
pub fn json(project: &Project, hir: &rain_hir::Program, mir: &rain_mir::Program) -> Value {
    let used = caps::infer(project, mir);
    let proved = proved(mir);
    let map = &project.map;
    // Tests that ask for the real clock, random source or environment
    // instead of the test's own:
    // what they reach, as the test cache works it out.
    // A `test/` folder's tests count as its drop's, and a doc example at
    // the declaration it's on (named `doc: NAME (FILE:LINE)`).
    let test_drop = project
        .drops
        .first()
        .map(|d| crate::drop::test_drop_name(&d.name));
    let mut inputs = crate::test_cache::Inputs::new(hir, project, "audit");
    let mut real_tests: Vec<(String, Value)> = Vec::new();
    for t in &hir.tests {
        let real = inputs.of(t.func).real;
        if real.is_empty() {
            continue;
        }
        let (mut file, mut line, mut col) = loc(map, t.span);
        if file == "(doc tests)"
            && let Some((f, l)) = t
                .name
                .rsplit_once(" (")
                .and_then(|(_, at)| at.strip_suffix(')')?.rsplit_once(':'))
        {
            file = f.to_string();
            line = l.parse().unwrap_or(0);
            col = 1;
        }
        let mut drop = hir.drops[t.drop].clone();
        if Some(&drop) == test_drop.as_ref() {
            drop = project.drops[0].name.clone();
        }
        real_tests.push((
            drop,
            json!({"test": t.name, "file": file, "line": line, "col": col, "real": real.iter().collect::<Vec<_>>()}),
        ));
    }
    let mut drops = Vec::new();
    for (i, d) in project.drops.iter().enumerate() {
        if d.std || Some(&d.name) == test_drop.as_ref() {
            continue;
        }
        let listed = d.manifest.as_ref().map(|m| {
            m.capabilities
                .iter()
                .map(|c| c.name().to_string())
                .collect::<Vec<_>>()
        });
        let uses: Vec<Value> = used[i]
            .iter()
            .map(|(c, u)| {
                let (file, line, col) = loc(map, u.span);
                let granted = d
                    .manifest
                    .as_ref()
                    .is_none_or(|m| m.capabilities.contains(c));
                json!({
                    "capability": c.name(),
                    "file": file,
                    "line": line,
                    "col": col,
                    "through": u.callee,
                    "listed": granted,
                })
            })
            .collect();
        let grants: Vec<Value> = d
            .manifest
            .as_ref()
            .map(|m| {
                m.dependencies
                    .iter()
                    .map(|dep| {
                        json!({
                            "drop": dep.name,
                            "capabilities": dep.capabilities.iter().map(|c| c.name()).collect::<Vec<_>>(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let (mut unsafes, mut libs) = (Vec::new(), Vec::new());
        for f in d
            .files
            .iter()
            .filter(|f| f.path != std::path::Path::new("(doc tests)"))
        {
            for item in &f.ast.items {
                walk(item, &mut unsafes, &mut libs);
            }
        }
        let unsafes: Vec<Value> = unsafes
            .iter()
            .map(|s| {
                let (file, line, col) = loc(map, *s);
                json!({"file": file, "line": line, "col": col})
            })
            .collect();
        let libs: Vec<Value> = libs
            .iter()
            .map(|(s, name, funs, anns, no_outside)| {
                let (file, line, col) = loc(map, *s);
                // The `@[Link]` annotations as written: what's linked and
                // with which flags.
                let links: Vec<&str> = anns
                    .iter()
                    .map(|a| {
                        let text = &map.file(a.file).text;
                        text.get(a.start as usize..a.end as usize).unwrap_or("")
                    })
                    .collect();
                json!({"lib": name, "file": file, "line": line, "col": col, "functions": funs, "links": links, "no_outside": no_outside})
            })
            .collect();
        let std_drops: Vec<&str> = project
            .drops
            .iter()
            .filter(|x| x.std && d.files.iter().any(|f| f.drop_requires.contains(&x.name)))
            .map(|x| x.name.as_str())
            .collect();
        // Contract clauses (SPEC §3, "Contracts"): each one, whether it's
        // proved, and whether release builds have it.
        let mut found = Vec::new();
        for item in d.files.iter().flat_map(|f| &f.ast.items) {
            clauses(item, &mut found);
        }
        let dev_only = d.manifest.as_ref().is_some_and(|m| m.contracts_dev_only);
        let real: Vec<&Value> = real_tests
            .iter()
            .filter(|(n, _)| *n == d.name)
            .map(|(_, v)| v)
            .collect();
        let list: Vec<Value> = found
            .iter()
            .map(|(s, c)| {
                let (file, line, col) = loc(map, *s);
                let status = if proved.contains(&(s.file.0, s.start)) {
                    "proved"
                } else {
                    "checked"
                };
                json!({
                    "kind": c.kind.text(),
                    "clause": c.text.split_whitespace().collect::<Vec<_>>().join(" "),
                    "file": file,
                    "line": line,
                    "col": col,
                    "dev": c.dev || dev_only,
                    "status": status,
                })
            })
            .collect();
        let n_proved = list.iter().filter(|c| c["status"] == "proved").count();
        drops.push(json!({
            "name": d.name,
            "tests_using_the_real_world": real,
            "capabilities": listed,
            "uses": uses,
            "grants": grants,
            "standard_drops": std_drops,
            "unsafe": unsafes,
            "c_imports": libs,
            "contracts": {
                "clauses": list.len(),
                "release": if dev_only { "dev-only" } else { "checked" },
                "proved": n_proved,
                "checked": list.len() - n_proved,
                "list": list,
            },
        }));
    }
    json!({"version": 1, "drops": drops})
}

/// The audit as text.
pub fn text(project: &Project, hir: &rain_hir::Program, mir: &rain_mir::Program) -> String {
    let v = json(project, hir, mir);
    let mut out = String::new();
    let list = |a: &Value| -> String {
        let names: Vec<&str> = a
            .as_array()
            .map(|x| x.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if names.is_empty() {
            "none".into()
        } else {
            names.join(", ")
        }
    };
    for d in v["drops"].as_array().into_iter().flatten() {
        out.push_str(&format!("{}\n", d["name"].as_str().unwrap_or("?")));
        if d["capabilities"].is_null() {
            out.push_str("  capabilities: all (a file run on its own, without rain.yml)\n");
        } else {
            out.push_str(&format!("  capabilities: {}\n", list(&d["capabilities"])));
        }
        for u in d["uses"].as_array().into_iter().flatten() {
            let missing = if u["listed"] == Value::Bool(false) {
                " (not listed: E0901)"
            } else {
                ""
            };
            let through = u["through"].as_str().unwrap_or("?");
            let through = match through.strip_prefix("C function ") {
                Some(name) => format!("the C function `{name}`"),
                None => format!("`{through}`"),
            };
            out.push_str(&format!(
                "  uses {} at {}:{}:{}, through {through}{missing}\n",
                u["capability"].as_str().unwrap_or("?"),
                u["file"].as_str().unwrap_or("?"),
                u["line"],
                u["col"],
            ));
        }
        for g in d["grants"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  grants {}: {}\n",
                g["drop"].as_str().unwrap_or("?"),
                list(&g["capabilities"])
            ));
        }
        let k = &d["contracts"];
        let n = k["clauses"].as_u64().unwrap_or(0);
        if n > 0 || k["release"] == "dev-only" {
            let release = if k["release"] == "dev-only" {
                ", left out of release builds (`contracts: release: dev-only`)"
            } else {
                ""
            };
            out.push_str(&format!(
                "  contracts: {n} clause{}{release}: {} proved, {} checked while running\n",
                if n == 1 { "" } else { "s" },
                k["proved"],
                k["checked"],
            ));
        }
        for c in k["list"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "    {}: {}{} {} at {}:{}:{}\n",
                c["status"].as_str().unwrap_or("?"),
                if c["dev"] == true { "dev " } else { "" },
                c["kind"].as_str().unwrap_or("?"),
                c["clause"].as_str().unwrap_or("?"),
                c["file"].as_str().unwrap_or("?"),
                c["line"],
                c["col"],
            ));
        }
        for s in d["standard_drops"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  requires standard drop {}\n",
                s.as_str().unwrap_or("?")
            ));
        }
        for u in d["unsafe"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  unsafe block at {}:{}:{}\n",
                u["file"].as_str().unwrap_or("?"),
                u["line"],
                u["col"]
            ));
        }
        for l in d["c_imports"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  C functions from lib {} at {}:{}:{}: {}\n",
                l["lib"].as_str().unwrap_or("?"),
                l["file"].as_str().unwrap_or("?"),
                l["line"],
                l["col"],
                list(&l["functions"])
            ));
            for a in l["links"].as_array().into_iter().flatten() {
                out.push_str(&format!("    linked by {}\n", a.as_str().unwrap_or("?")));
            }
            if l["no_outside"].as_array().is_some_and(|a| !a.is_empty()) {
                out.push_str(&format!(
                    "    said to reach nothing outside the program (@[NoOutside]; cached tests may use them): {}\n",
                    list(&l["no_outside"])
                ));
            }
        }
        for t in d["tests_using_the_real_world"]
            .as_array()
            .into_iter()
            .flatten()
        {
            out.push_str(&format!(
                "  test {:?} at {}:{}:{} uses the real {} instead of the test's own (it always runs)\n",
                t["test"].as_str().unwrap_or("?"),
                t["file"].as_str().unwrap_or("?"),
                t["line"],
                t["col"],
                list(&t["real"])
            ));
        }
    }
    out
}
