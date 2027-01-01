//! `rain query requirements OLD [NEW]` (docs/requirements.md): which of a
//! drop's requirements a change removed or weakened.
//!
//! An agent can make checks pass by deleting or loosening them. This
//! compares two copies of a drop (folders, such as the code before and
//! after a change) and says, for each requirement, what happened to it, so
//! a code host can hold a change that weakens one for a
//! person even where auto-approve is on.
//!
//!
//! Requirements are:
//!
//! - `test`, `property` and `fuzz` blocks, and the checks in them: every
//!   call of a function whose name starts with `assert` (`assert`,
//!   `assert_eq`, a helper such as `assert_close`), and a property's last
//!   expression, which must be `true`;
//! - doc examples: the ` ```rain ` blocks in the doc comments of public
//!   declarations (the ones `rain test` runs) and their `# =>` lines.
//!
//! What counts (held for a person): a requirement removed; a test that lost
//! a check, or whose check now expects another value; a declaration with
//! fewer doc examples than before, or a `# =>` line removed or expecting
//! another value. What doesn't: one added, renamed (same body under another
//! name), changed only in what isn't a check, or only reformatted.
//!
//! Both copies are read as text and parsed, never checked, so this works
//! on code that doesn't check.

use crate::merge;
use rain_diagnostics::FileId;
use rain_syntax::ast::{self, ExprKind as AK};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One check in a requirement: an assertion, or a doc example's `# =>`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Check {
    /// The whole check, whitespace collapsed: `assert_eq(total(100), 110)`.
    text: String,
    /// What it checks: the first argument, or the doc example's expression.
    subject: String,
    /// What it expects: an assertion's second argument, or what follows
    /// `# =>`; none for `assert(x)`.
    expected: Option<String>,
}

/// A requirement in one copy.
#[derive(Clone, Debug)]
struct Req {
    /// `test`, `property`, `fuzz` or `doc_example`.
    kind: &'static str,
    /// `test "adds tax"`; for doc examples, the key of the declaration
    /// they document (`Cart#total/0`).
    key: String,
    file: String,
    line: usize,
    /// Its text, as written.
    text: String,
    /// Its text with whitespace collapsed (reformatting doesn't change it).
    collapsed: String,
    /// Without its name (a renamed test keeps it).
    body: String,
    checks: Vec<Check>,
    /// Doc examples: how many blocks.
    examples: usize,
    /// In a file that doesn't parse, and doesn't parse on its own either:
    /// its checks can't be read.
    unreadable: bool,
}

/// The `.rn` files of the drop in `dir` (its `src/` and `test/`, else all).
fn files_of(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for sub in ["src", "test"] {
        rn_files(&dir.join(sub), &mut out);
    }
    if out.is_empty() {
        rn_files(dir, &mut out);
    }
    out
}

fn rn_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let hidden = p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if hidden || p.file_name().is_some_and(|n| n == "target") {
            continue;
        }
        if p.is_dir() {
            rn_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rn") {
            out.push(p);
        }
    }
}

fn collapsed(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at.min(text.len())].matches('\n').count() + 1
}

/// Every requirement of the drop in `dir`, by kind and key.
fn requirements(dir: &Path) -> BTreeMap<(String, String), Req> {
    let mut out: BTreeMap<(String, String), Req> = BTreeMap::new();
    for file in files_of(dir) {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let name = file
            .strip_prefix(dir)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let mut add = |r: Req| {
            let mut key = r.key.clone();
            let mut n = 1;
            while out.contains_key(&(r.kind.to_string(), key.clone())) {
                n += 1;
                key = format!("{}~{n}", r.key);
            }
            out.insert((r.kind.to_string(), key.clone()), Req { key, ..r });
        };
        let parsed = rain_syntax::parse(FileId(0), &text);
        if parsed.complete {
            for item in &parsed.file.items {
                if let Some(r) = test_req(item, &text, &name) {
                    add(r);
                }
            }
        } else {
            // A file that doesn't parse: its tests split by layout, as
            // `rain merge` splits it, and each parsed on its own; one that
            // doesn't parse either is kept as unreadable, not as removed.
            for r in layout_tests(&text, &name) {
                add(r);
            }
        }
        // Doc examples are read from the text.
        for r in doc_reqs(&text, &name) {
            add(r);
        }
        // Contracts, per definition.
        for r in contract_reqs(&text, &name) {
            add(r);
        }
    }
    // Release builds leaving a drop's clauses out (`contracts: release:
    // dev-only`) counts as weakening them all.
    if out.keys().any(|(k, _)| k == "contract") {
        let dev_only = std::fs::read_to_string(dir.join("rain.yml"))
            .map(|m| manifest_dev_only(&m))
            .unwrap_or(false);
        let setting = if dev_only {
            "contracts: release: dev-only"
        } else {
            "contracts: release: checked"
        };
        out.insert(
            ("contract".into(), "rain.yml".into()),
            Req {
                kind: "contract",
                key: "rain.yml".into(),
                file: "rain.yml".into(),
                line: 1,
                text: setting.into(),
                collapsed: setting.into(),
                body: setting.into(),
                checks: vec![Check {
                    text: setting.into(),
                    subject: "release".into(),
                    expected: Some(if dev_only { "dev-only" } else { "checked" }.into()),
                }],
                examples: 0,
                unreadable: false,
            },
        );
    }
    out
}

/// Whether a `rain.yml` says `contracts: release: dev-only`.
fn manifest_dev_only(text: &str) -> bool {
    let mut inside = false;
    for line in text.lines() {
        let t = line.trim_end();
        if !t.starts_with(' ') && !t.is_empty() {
            inside = t.trim() == "contracts:";
            continue;
        }
        if inside {
            let v = t.trim();
            if let Some(rest) = v.strip_prefix("release:") {
                return rest.trim().trim_matches('"') == "dev-only";
            }
        }
    }
    false
}

/// A clause as a check: its kind, `dev` and condition (and message).
fn clause_check(e: &ast::Expr, text: &str) -> Option<Check> {
    let AK::Contract(c) = &e.kind else {
        return None;
    };
    let msg = c
        .message
        .as_ref()
        .and_then(|m| text.get(m.span.start as usize..m.span.end as usize))
        .map_or(String::new(), |m| format!(", {m}"));
    let subject = collapsed(&format!("{} {}", c.kind.text(), c.text));
    Some(Check {
        text: collapsed(&format!(
            "{}{subject}{msg}",
            if c.dev { "dev " } else { "" }
        )),
        subject,
        expected: None,
    })
}

/// Each definition's contract clauses (SPEC §3, "Contracts"): a method's
/// `expects` and `ensures`, a type's `invariant`s, one requirement per
/// definition. Each definition is parsed on its own, so a file that
/// doesn't parse still gives the clauses of those that do; one that has
/// clauses and doesn't parse alone is unreadable.
fn contract_reqs(text: &str, file: &str) -> Vec<Req> {
    let Ok((defs, _)) = merge::definitions(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in &defs {
        if !matches!(
            d.kind,
            "def" | "method" | "class_method" | "struct" | "class" | "module"
        ) {
            continue;
        }
        let own = &text[d.def_start..d.end];
        let line = line_of(text, d.def_start);
        let alone = rain_syntax::parse(FileId(0), own);
        let item = alone.complete.then(|| alone.file.items.first()).flatten();
        let checks: Option<Vec<Check>> = item.map(|e| match &e.kind {
            AK::Def(def) => def
                .contracts
                .iter()
                .filter_map(|c| clause_check(c, own))
                .collect(),
            AK::TypeDecl(t) => t.body.iter().filter_map(|c| clause_check(c, own)).collect(),
            _ => Vec::new(),
        });
        let mut r = Req {
            kind: "contract",
            key: d.key.clone(),
            file: file.to_string(),
            line,
            text: String::new(),
            collapsed: String::new(),
            body: String::new(),
            checks: Vec::new(),
            examples: 0,
            unreadable: false,
        };
        match checks {
            Some(cs) if !cs.is_empty() => {
                r.text = cs
                    .iter()
                    .map(|c| c.text.clone())
                    .collect::<Vec<_>>()
                    .join("\n");
                r.checks = cs;
            }
            Some(_) => continue,
            None => {
                // Doesn't parse alone: unreadable if it seems to have
                // clauses (a type's are its own lines, not its methods').
                let has = own.lines().any(|l| {
                    let w = l.trim_start();
                    let w = w.strip_prefix("dev ").unwrap_or(w);
                    w.starts_with("expects ")
                        || w.starts_with("ensures ")
                        || w.starts_with("invariant ")
                });
                if !has {
                    continue;
                }
                r.text = own.to_string();
                r.unreadable = true;
            }
        }
        r.checks.sort();
        r.collapsed = collapsed(&r.text);
        r.body = r.collapsed.clone();
        out.push(r);
    }
    out
}

/// A `test`, `property` or `fuzz` block and its checks.
fn test_req(e: &ast::Expr, text: &str, file: &str) -> Option<Req> {
    let AK::Test {
        kind, name, body, ..
    } = &e.kind
    else {
        return None;
    };
    let kind = match kind {
        ast::TestKind::Test => "test",
        ast::TestKind::Property => "property",
        ast::TestKind::Fuzz => "fuzz",
    };
    let (s, end) = (e.span.start as usize, e.span.end as usize);
    let whole = text.get(s..end)?;
    let mut checks = Vec::new();
    for b in body {
        assertions(b, text, &mut checks);
    }
    // A property's value must be true: its last expression is a check
    // unless it's an assertion already counted.
    if kind == "property"
        && let Some(last) = body.last()
        && !is_assert(last)
    {
        let t = collapsed(text.get(last.span.start as usize..last.span.end as usize)?);
        checks.push(Check {
            text: t.clone(),
            subject: t,
            expected: None,
        });
    }
    checks.sort();
    // Its body: from the first line after the header.
    let body_text = whole.split_once('\n').map_or("", |(_, rest)| rest);
    Some(Req {
        kind,
        key: format!("{kind} {name:?}"),
        file: file.to_string(),
        line: line_of(text, s),
        text: whole.to_string(),
        collapsed: collapsed(whole),
        body: collapsed(body_text),
        checks,
        examples: 0,
        unreadable: false,
    })
}

/// The tests of a file that doesn't parse, split by layout.
fn layout_tests(text: &str, file: &str) -> Vec<Req> {
    let Ok((defs, _)) = merge::definitions(text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for d in defs.iter().filter(|d| d.parent.is_none()) {
        let kind = match d.kind {
            "test" | "property" | "fuzz" => d.kind,
            _ => continue,
        };
        let own = &text[d.def_start..d.end];
        let line = line_of(text, d.def_start);
        let alone = rain_syntax::parse(FileId(0), own);
        let read = alone
            .complete
            .then(|| {
                alone
                    .file
                    .items
                    .first()
                    .and_then(|e| test_req(e, own, file))
            })
            .flatten();
        out.push(match read {
            Some(r) => Req { line, ..r },
            None => Req {
                kind,
                key: d.key.clone(),
                file: file.to_string(),
                line,
                text: own.to_string(),
                collapsed: collapsed(own),
                body: collapsed(own.split_once('\n').map_or("", |x| x.1)),
                checks: Vec::new(),
                examples: 0,
                unreadable: true,
            },
        });
    }
    out
}

fn is_assert(e: &ast::Expr) -> bool {
    matches!(&e.kind, AK::Call { recv: None, name, .. } if name.text.starts_with("assert"))
}

/// The assertion calls in `e`, outermost first.
fn assertions(e: &ast::Expr, text: &str, out: &mut Vec<Check>) {
    if let AK::Call {
        recv: None,
        name,
        args,
        ..
    } = &e.kind
        && name.text.starts_with("assert")
    {
        let arg = |i: usize| -> Option<String> {
            let a = args.get(i)?;
            let sp = a.span();
            text.get(sp.start as usize..sp.end as usize).map(collapsed)
        };
        let whole = text
            .get(e.span.start as usize..e.span.end as usize)
            .map(collapsed)
            .unwrap_or_default();
        out.push(Check {
            text: whole,
            subject: arg(0).unwrap_or_default(),
            expected: arg(1),
        });
        return;
    }
    for c in e.children() {
        assertions(c, text, out);
    }
}

/// The name a declaration line declares, or `None` for a private one (as
/// `rain test`'s doc tests read it, testing.rs).
fn declared(line: &str) -> Option<String> {
    let mut l = line.trim_start();
    if l.starts_with("private ") {
        return None;
    }
    for kw in ["abstract ", "override "] {
        l = l.strip_prefix(kw).unwrap_or(l);
    }
    for kw in [
        "def self.",
        "def ",
        "struct ",
        "class ",
        "module ",
        "enum ",
        "lib ",
    ] {
        if let Some(rest) = l.strip_prefix(kw) {
            l = rest;
            break;
        }
    }
    let name: String = l
        .chars()
        .take_while(|c| !matches!(c, '(' | ' ' | ':' | '=' | '<'))
        .collect();
    (!name.is_empty()).then_some(name)
}

/// The doc examples of each public declaration in a file: one requirement
/// per declaration, holding all its examples' `# =>` checks.
fn doc_reqs(text: &str, file: &str) -> Vec<Req> {
    let starts: Vec<usize> = std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect();
    let line_at = |i: usize| -> &str {
        let s = starts[i];
        let e = starts.get(i + 1).map_or(text.len(), |e| e - 1);
        &text[s..e.max(s)]
    };
    let comment = |i: usize| line_at(i).trim_start().starts_with('#');
    // Declarations by the line their keyword is on, for their keys.
    let defs = merge::definitions(text).map(|d| d.0).unwrap_or_default();
    let key_at = |line: usize| -> Option<String> {
        defs.iter()
            .find(|d| line_of(text, d.def_start) == line + 1)
            .map(|d| d.key.clone())
    };
    let mut found: BTreeMap<usize, Req> = BTreeMap::new();
    let n = starts.len();
    let mut i = 0;
    while i < n {
        if !(comment(i) && line_at(i).trim() == "# ```rain") {
            i += 1;
            continue;
        }
        let open = i;
        let mut checks = Vec::new();
        let mut lines = vec![line_at(i).trim().to_string()];
        i += 1;
        while i < n && comment(i) && line_at(i).trim() != "# ```" {
            let raw = line_at(i);
            lines.push(raw.trim().to_string());
            let code = raw.trim_start().trim_start_matches('#').trim_start();
            if let Some(k) = code.rfind("# => ") {
                let (expr, expected) = (code[..k].trim_end(), code[k + 5..].trim());
                checks.push(Check {
                    text: collapsed(code),
                    subject: collapsed(expr),
                    expected: Some(collapsed(expected)),
                });
            }
            i += 1;
        }
        let mut d = i;
        while d < n && (comment(d) || line_at(d).trim().starts_with("@[")) {
            d += 1;
        }
        let Some(name) = (d < n).then(|| declared(line_at(d))).flatten() else {
            continue;
        };
        let key = key_at(d).unwrap_or(name);
        let r = found.entry(d).or_insert_with(|| Req {
            kind: "doc_example",
            key,
            file: file.to_string(),
            line: open + 1,
            text: String::new(),
            collapsed: String::new(),
            body: String::new(),
            checks: Vec::new(),
            examples: 0,
            unreadable: false,
        });
        r.examples += 1;
        r.checks.extend(checks);
        if !r.text.is_empty() {
            r.text.push('\n');
        }
        r.text.push_str(&lines.join("\n"));
        r.text.push_str("\n# ```");
    }
    found
        .into_values()
        .map(|mut r| {
            r.checks.sort();
            r.collapsed = collapsed(&r.text);
            r.body = r.collapsed.clone();
            r
        })
        .collect()
}

/// How a requirement changed, and why it counts.
fn compare(old: &Req, new: &Req) -> Option<(&'static str, Vec<String>)> {
    if old.kind == "contract" && !new.unreadable {
        return compare_contract(old, new);
    }
    if new.unreadable && old.collapsed != new.collapsed {
        return Some((
            "unreadable",
            vec!["it doesn't parse now, so its checks can't be compared".to_string()],
        ));
    }
    if old.collapsed == new.collapsed {
        return (old.text != new.text).then(|| ("reformatted", Vec::new()));
    }
    let mut why = Vec::new();
    // Checks in the old one the new one doesn't have, one for one.
    let mut left: Vec<&Check> = new.checks.iter().collect();
    let mut gone: Vec<&Check> = Vec::new();
    for c in &old.checks {
        if let Some(p) = left.iter().position(|n| n.text == c.text) {
            left.remove(p);
        } else {
            gone.push(c);
        }
    }
    for c in gone {
        let moved = left.iter().position(|n| {
            n.subject == c.subject && n.expected != c.expected && c.expected.is_some()
        });
        match moved {
            Some(p) => {
                let n = left.remove(p);
                why.push(format!(
                    "`{}` now expects `{}` instead of `{}`",
                    c.subject,
                    n.expected.as_deref().unwrap_or(""),
                    c.expected.as_deref().unwrap_or("")
                ));
            }
            None => why.push(if old.kind == "doc_example" {
                format!("check removed: `{}`", c.text)
            } else {
                format!("assertion removed: `{}`", c.text)
            }),
        }
    }
    if new.examples < old.examples {
        let k = old.examples - new.examples;
        why.push(format!(
            "{k} doc example{} removed ({} before, {} now)",
            if k == 1 { "" } else { "s" },
            old.examples,
            new.examples
        ));
    }
    if why.is_empty() {
        Some(("changed", why))
    } else {
        Some(("weakened", why))
    }
}

/// How a definition's contract changed: a clause gone, changed or newly
/// `dev` (left out of release builds), or the drop's clauses all left out
/// of release builds, weakens it; added clauses don't.
fn compare_contract(old: &Req, new: &Req) -> Option<(&'static str, Vec<String>)> {
    if old.collapsed == new.collapsed {
        return (old.text != new.text).then(|| ("reformatted", Vec::new()));
    }
    let mut why = Vec::new();
    if old.key == "rain.yml" {
        if new
            .checks
            .iter()
            .any(|c| c.expected.as_deref() == Some("dev-only"))
        {
            why.push(
                "`contracts: release: dev-only` now leaves every clause out of release builds"
                    .to_string(),
            );
        }
    } else {
        for c in &old.checks {
            if new.checks.iter().any(|n| n.text == c.text) {
                continue;
            }
            let now_dev = !c.text.starts_with("dev ")
                && new
                    .checks
                    .iter()
                    .any(|n| n.subject == c.subject && n.text.starts_with("dev "));
            why.push(if now_dev {
                format!("`{}` is now `dev`: release builds leave it out", c.subject)
            } else {
                format!("clause removed or changed: `{}`", c.text)
            });
        }
    }
    if why.is_empty() {
        Some(("changed", why))
    } else {
        Some(("weakened", why))
    }
}

/// The answer for two copies of a drop.
pub fn compare_dirs(old: &Path, new: &Path) -> Value {
    let before = requirements(old);
    let after = requirements(new);
    let mut changes: Vec<Value> = Vec::new();
    let entry = |r: &Req, change: &str, why: &[String]| {
        json!({
            "kind": r.kind, "key": r.key, "file": r.file, "line": r.line,
            "change": change, "why": why,
        })
    };
    // New ones nothing old matches by key, for renames.
    let mut unmatched_new: Vec<&(String, String)> =
        after.keys().filter(|k| !before.contains_key(*k)).collect();
    for (k, o) in &before {
        match after.get(k) {
            Some(n) => {
                if let Some((change, why)) = compare(o, n) {
                    let mut e = entry(n, change, &why);
                    if change == "weakened" {
                        e["before"] = json!(o.text);
                        e["after"] = json!(n.text);
                    }
                    changes.push(e);
                }
            }
            // The drop's setting goes with its last clause: those clauses
            // say what was removed.
            None if o.kind == "contract" && o.key == "rain.yml" => {}
            None => {
                // A test renamed: same kind and body under another name.
                let renamed = (o.kind != "doc_example")
                    .then(|| {
                        unmatched_new
                            .iter()
                            .position(|nk| nk.0 == k.0 && after[*nk].body == o.body)
                    })
                    .flatten();
                if let Some(p) = renamed {
                    let nk = unmatched_new.remove(p);
                    let mut e = entry(&after[nk], "renamed", &[]);
                    e["was"] = json!(o.key);
                    changes.push(e);
                } else {
                    let what = if o.kind == "doc_example" {
                        format!("every doc example of `{}` removed ({})", o.key, o.examples)
                    } else if o.kind == "contract" {
                        format!("every clause of `{}` removed ({})", o.key, o.checks.len())
                    } else {
                        format!("{} removed", o.kind)
                    };
                    let mut e = entry(o, "removed", &[what]);
                    e["before"] = json!(o.text);
                    changes.push(e);
                }
            }
        }
    }
    for k in unmatched_new {
        changes.push(entry(&after[k], "added", &[]));
    }
    let count = |c: &str| changes.iter().filter(|e| e["change"] == c).count();
    let held = count("removed") + count("weakened") + count("unreadable") > 0;
    json!({
        "version": 1,
        "format": "rain-requirements",
        "held": held,
        "counts": {
            "removed": count("removed"), "weakened": count("weakened"), "unreadable": count("unreadable"),
            "renamed": count("renamed"), "added": count("added"),
            "changed": count("changed"), "reformatted": count("reformatted"),
        },
        "requirements": {"before": before.len(), "after": after.len()},
        "changes": changes,
    })
}

/// `rain query requirements OLD [NEW]`: the answer as text or JSON, and
/// whether any requirement was removed or weakened.
pub fn run(old: &Path, new: &Path, json_out: bool) -> Result<(String, bool), String> {
    for (p, which) in [(old, "OLD"), (new, "NEW")] {
        if !p.is_dir() {
            return Err(format!(
                "{which} ({}) isn't a folder; give two copies of the drop",
                p.display()
            ));
        }
    }
    let v = compare_dirs(old, new);
    let held = v["held"] == json!(true);
    if json_out {
        return Ok((format!("{v}\n"), held));
    }
    let mut out = String::new();
    for c in v["changes"].as_array().into_iter().flatten() {
        let change = c["change"].as_str().unwrap_or("");
        let mark = if matches!(change, "removed" | "weakened" | "unreadable") {
            "HELD "
        } else {
            ""
        };
        out.push_str(&format!(
            "{mark}{change}: {} `{}` ({}:{}){}\n",
            c["kind"].as_str().unwrap_or(""),
            c["key"].as_str().unwrap_or(""),
            c["file"].as_str().unwrap_or(""),
            c["line"],
            c["was"]
                .as_str()
                .map(|w| format!(", was `{w}`"))
                .unwrap_or_default()
        ));
        for w in c["why"].as_array().into_iter().flatten() {
            out.push_str(&format!("  {}\n", w.as_str().unwrap_or("")));
        }
    }
    let counts = &v["counts"];
    let unreadable = counts["unreadable"].as_u64().unwrap_or(0);
    out.push_str(&format!(
        "{} removed, {} weakened{}{}\n",
        counts["removed"],
        counts["weakened"],
        if unreadable > 0 {
            format!(", {unreadable} unreadable")
        } else {
            String::new()
        },
        if held {
            ": a person should approve this change"
        } else {
            ""
        }
    ));
    Ok((out, held))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl std::ops::Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn copy(files: &[(&str, &str)]) -> TempDir {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = TempDir(std::env::temp_dir().join(format!("rain-req-{}-{n}", std::process::id())));
        let _ = std::fs::remove_dir_all(&d.0);
        std::fs::create_dir_all(d.0.join("src")).unwrap();
        std::fs::write(d.0.join("rain.yml"), "name: shop\nedition: \"2026\"\n").unwrap();
        for (p, t) in files {
            std::fs::write(d.0.join(p), t).unwrap();
        }
        d
    }

    const BASE: &str = "# Tax on an amount.\n#\n# ```rain\n# tax_for(100) # => 10\n# tax_for(0) # => 0\n# ```\ndef tax_for(amount : Int32) : Int32\n  amount // 10\nend\n\n# Not run: private.\n#\n# ```rain\n# helper # => 1\n# ```\nprivate def helper : Int32 = 1\n\ntest \"tax\" do\n  assert_eq(tax_for(100), 10)\n  assert(tax_for(5) >= 0)\nend\n\nproperty \"tax is smaller\" do |n : Int32|\n  tax_for(n.abs % 1000) <= n.abs % 1000\nend\n";

    fn diff(old: &str, new: &str) -> Value {
        let a = copy(&[("src/shop.rn", old)]);
        let b = copy(&[("src/shop.rn", new)]);
        compare_dirs(&a.0, &b.0)
    }

    fn changes(v: &Value) -> Vec<(String, String, String)> {
        v["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                (
                    c["change"].as_str().unwrap().to_string(),
                    c["key"].as_str().unwrap().to_string(),
                    c["why"].to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn nothing_changed_is_nothing_held() {
        let v = diff(BASE, BASE);
        assert_eq!(v["held"], false);
        assert!(changes(&v).is_empty(), "{v}");
        // A test, a property and one public declaration's doc examples.
        assert_eq!(v["requirements"]["before"], 3);
    }

    #[test]
    fn a_removed_test_is_held() {
        let new = BASE.replace(
            "test \"tax\" do\n  assert_eq(tax_for(100), 10)\n  assert(tax_for(5) >= 0)\nend\n\n",
            "",
        );
        let v = diff(BASE, &new);
        assert_eq!(v["held"], true);
        assert_eq!(changes(&v)[0].0, "removed");
        assert_eq!(changes(&v)[0].1, "test \"tax\"");
    }

    #[test]
    fn a_removed_assertion_and_a_changed_expected_value_weaken_a_test() {
        let new = BASE.replace(
            "  assert_eq(tax_for(100), 10)\n  assert(tax_for(5) >= 0)\n",
            "  assert_eq(tax_for(100), 11)\n",
        );
        let v = diff(BASE, &new);
        assert_eq!(v["held"], true);
        let c = &changes(&v)[0];
        assert_eq!(c.0, "weakened");
        assert!(c.2.contains("now expects `11` instead of `10`"), "{}", c.2);
        assert!(
            c.2.contains("assertion removed: `assert(tax_for(5) >= 0)`"),
            "{}",
            c.2
        );
    }

    #[test]
    fn a_loosened_property_is_held() {
        let new = BASE.replace("<= n.abs % 1000\nend", "<= n.abs % 1000 || true\nend");
        let v = diff(BASE, &new);
        assert_eq!(changes(&v)[0].0, "weakened", "{v}");
    }

    #[test]
    fn doc_examples_count_by_check_and_by_block() {
        // A `# =>` value changed.
        let v = diff(
            BASE,
            &BASE.replace("tax_for(100) # => 10", "tax_for(100) # => 11"),
        );
        assert_eq!(v["held"], true);
        assert_eq!(changes(&v)[0].1, "tax_for/1");
        assert!(
            changes(&v)[0]
                .2
                .contains("now expects `11` instead of `10`")
        );
        // A `# =>` line removed.
        let v = diff(BASE, &BASE.replace("# tax_for(0) # => 0\n", ""));
        assert!(
            changes(&v)[0]
                .2
                .contains("check removed: `tax_for(0) # => 0`"),
            "{v}"
        );
        // The whole block removed.
        let v = diff(
            BASE,
            &BASE.replace(
                "#\n# ```rain\n# tax_for(100) # => 10\n# tax_for(0) # => 0\n# ```\n",
                "",
            ),
        );
        assert_eq!(changes(&v)[0].0, "removed");
        // A private declaration's examples don't run, so don't count.
        let v = diff(
            BASE,
            &BASE.replace("# helper # => 1\n", "# helper # => 2\n"),
        );
        assert_eq!(v["held"], false, "{v}");
    }

    #[test]
    fn rewording_adding_renaming_and_reformatting_are_not_held() {
        // The doc comment reworded, an example added.
        let new = BASE
            .replace("# Tax on an amount.", "# The tax on an amount, a tenth.")
            .replace(
                "# tax_for(0) # => 0\n",
                "# tax_for(0) # => 0\n# tax_for(20) # => 2\n",
            );
        let v = diff(BASE, &new);
        assert_eq!(v["held"], false, "{v}");
        assert_eq!(changes(&v)[0].0, "changed");
        // A test renamed, another added.
        let new = BASE.replace("test \"tax\" do", "test \"tax on amounts\" do")
            + "\ntest \"zero\" do\n  assert_eq(tax_for(0), 0)\nend\n";
        let v = diff(BASE, &new);
        assert_eq!(v["held"], false, "{v}");
        let c = changes(&v);
        assert!(
            c.iter()
                .any(|c| c.0 == "renamed" && c.1 == "test \"tax on amounts\""),
            "{c:?}"
        );
        assert!(
            c.iter().any(|c| c.0 == "added" && c.1 == "test \"zero\""),
            "{c:?}"
        );
        // A test reformatted.
        let new = BASE.replace(
            "  assert_eq(tax_for(100), 10)",
            "  assert_eq(tax_for(100),  10)",
        );
        let v = diff(BASE, &new);
        assert_eq!(v["held"], false);
        assert_eq!(changes(&v)[0].0, "reformatted");
        // An assertion added to a test.
        let new = BASE.replace(
            "  assert(tax_for(5) >= 0)\n",
            "  assert(tax_for(5) >= 0)\n  assert_eq(tax_for(10), 1)\n",
        );
        let v = diff(BASE, &new);
        assert_eq!(v["held"], false);
        assert_eq!(changes(&v)[0].0, "changed");
    }

    #[test]
    fn a_file_that_stops_parsing_is_read_test_by_test() {
        // One test half-written: the others still compare, and it is
        // unreadable, not removed.
        let new = BASE.replace("  assert(tax_for(5) >= 0)\n", "  assert(tax_for(5) >=\n");
        let v = diff(BASE, &new);
        assert_eq!(v["held"], true);
        let c = changes(&v);
        assert_eq!(c.len(), 1, "{c:?}");
        assert_eq!(c[0].0, "unreadable");
        assert_eq!(c[0].1, "test \"tax\"");
    }

    #[test]
    fn tests_in_the_test_folder_count_too() {
        let t = "require \"shop\"\n\ntest \"from outside\" do\n  assert_eq(Shop.x, 1)\nend\n";
        let a = copy(&[("src/shop.rn", BASE)]);
        std::fs::create_dir_all(a.0.join("test")).unwrap();
        std::fs::write(a.0.join("test/shop_test.rn"), t).unwrap();
        let b = copy(&[("src/shop.rn", BASE)]);
        let v = compare_dirs(&a.0, &b.0);
        assert_eq!(v["held"], true);
        assert_eq!(changes(&v)[0].1, "test \"from outside\"");
    }

    const CONTRACTS: &str = "class Account\n  property balance : Int64\n  invariant balance >= 0, \"never negative\"\n\n  def withdraw!(amount : Int64) : Int64\n    expects amount > 0\n    expects amount <= balance\n    ensures result == old(balance) - amount\n    @balance -= amount\n    @balance\n  end\nend\n\ndef half(x : Int64) : Int64\n  expects x % 2 == 0\n  x // 2\nend\n\ndef double(x : Int64) : Int64\n  ensures result == x * 2\n  x * 2\nend\n";

    #[test]
    fn contracts_are_requirements() {
        let v = diff(CONTRACTS, CONTRACTS);
        assert_eq!(v["held"], false);
        // Account's invariant, withdraw!, half, double, and the drop's
        // setting.
        assert_eq!(v["requirements"]["before"], 5, "{v}");
        let new = CONTRACTS
            .replace(
                "    expects amount <= balance",
                "    dev expects amount <= balance",
            )
            .replace(
                "  expects x % 2 == 0\n",
                "  expects x % 2 == 0\n  expects x > 0\n",
            )
            .replace("  ensures result == x * 2\n", "")
            .replace("balance >= 0, \"never", "balance >= -5, \"never");
        let v = diff(CONTRACTS, &new);
        assert_eq!(v["held"], true);
        let c = changes(&v);
        let find = |key: &str| c.iter().find(|x| x.1 == key).cloned();
        let inv = find("Account").expect("the invariant");
        assert_eq!(inv.0, "weakened");
        assert!(inv.2.contains("removed or changed"), "{inv:?}");
        let w = find("Account#withdraw!/1").expect("withdraw!");
        assert_eq!(w.0, "weakened");
        assert!(w.2.contains("is now `dev`"), "{w:?}");
        assert_eq!(find("double/1").expect("double").0, "removed");
        // An added clause only tightens: not held.
        assert_eq!(find("half/1").expect("half").0, "changed");
        // Reformatting a clause changes nothing.
        let v = diff(
            CONTRACTS,
            &CONTRACTS.replace("expects amount > 0", "expects   amount > 0"),
        );
        assert_eq!(v["held"], false, "{v}");
    }

    #[test]
    fn dev_only_release_builds_weaken_every_contract() {
        let a = copy(&[("src/shop.rn", CONTRACTS)]);
        let b = copy(&[("src/shop.rn", CONTRACTS)]);
        std::fs::write(
            b.0.join("rain.yml"),
            "name: shop\nedition: \"2026\"\ncontracts:\n  release: dev-only\n",
        )
        .unwrap();
        let v = compare_dirs(&a.0, &b.0);
        assert_eq!(v["held"], true);
        assert_eq!(changes(&v)[0].1, "rain.yml");
        // The other way, checked again, isn't held.
        assert_eq!(compare_dirs(&b.0, &a.0)["held"], false);
    }

    #[test]
    fn a_half_typed_definition_keeps_the_others_contracts() {
        let broken = CONTRACTS.replace("  x // 2\n", "  x // (\n");
        let v = diff(CONTRACTS, &broken);
        let c = changes(&v);
        // `half` doesn't parse alone: unreadable; the rest still compare.
        assert!(
            c.iter().any(|x| x.1 == "half/1" && x.0 == "unreadable"),
            "{c:?}"
        );
        assert!(!c.iter().any(|x| x.1 == "Account#withdraw!/1"), "{c:?}");
    }
}
