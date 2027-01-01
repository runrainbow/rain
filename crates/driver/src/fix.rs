//! `rain fix` (SPEC §16): applies every fix a diagnostic marks as
//! automatic (`(rain fix applies this)`) in the drop and its `test/`
//! files, checks again, and repeats while
//! there are more (a fix can make the next error visible), up to ten
//! rounds. Fixes that need a decision are left alone, except that
//! `--copies` takes the `.clone` of E0305 and E0306. Edits that overlap an
//! earlier one in the same round wait for the next round. Only files of
//! the drop being fixed are edited: not the standard library, other drops
//! (path or git dependencies) or files a symlink leads out to. A `.rn`
//! file inside a drop is checked as part of its drop, and only that
//! file is edited.

use crate::drop;
use rain_diagnostics::{Applicability, Diagnostic, Severity, SourceMap, render};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// A fix that was applied: where, and what it did.
pub struct Applied {
    pub code: &'static str,
    pub message: String,
    pub file: String,
    pub line: u32,
}

/// Checks the project at `path` (with its `test/` folder when `tests`) and
/// returns it with its diagnostics.
pub fn check(path: &Path, tests: bool) -> drop::Project {
    let mut project = if tests {
        drop::load_tests(path)
    } else {
        drop::load(path)
    };
    crate::analyze(&mut project);
    crate::mark_root_causes(&mut project.diagnostics);
    project
}

/// Which fixes a loop applies.
#[derive(Clone, Copy, PartialEq)]
pub enum Accept {
    /// Only automatic ones (`rain fix`).
    Auto,
    /// Automatic ones and the `.clone` fixes of E0305 and E0306 (`rain fix
    /// --copies`).
    Copies,
}

/// Applies fixes and checks again, up to `max` rounds, writing files: the
/// project as last checked and what was applied.
pub fn fix_loop(
    path: &Path,
    tests: bool,
    accept: Accept,
    max: usize,
) -> Result<(drop::Project, Vec<Applied>), String> {
    let mut all = Vec::new();
    let root = editable_root(path);
    let mut project = check(path, tests);
    for _ in 0..max {
        let (files, applied) = round(&project, accept, &root, None);
        if applied.is_empty() {
            break;
        }
        for (p, text) in &files {
            crate::write_source(p, text)
                .map_err(|e| format!("can't write {}: {e}", crate::display(p)))?;
        }
        all.extend(applied);
        project = check(path, tests);
    }
    Ok((project, all))
}

/// The folder `rain fix` may edit files in: the drop's (the one holding the
/// `rain.yml` the path belongs to), or a single file's own folder, with
/// symlinks resolved.
fn editable_root(path: &Path) -> PathBuf {
    let base = drop::project_root(path);
    let dir = if base.is_dir() {
        drop::find_manifest(&base)
            .and_then(|m| m.parent().map(Path::to_path_buf))
            .unwrap_or(base)
    } else {
        base.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    };
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

/// What `rain fix PATH` checks, and the one file it may edit when PATH is a
/// `.rn` file inside a drop (with symlinks resolved): the drop's folder
/// and that file. A file outside any drop is checked on its own.
fn target(path: &Path) -> (PathBuf, Option<PathBuf>) {
    let base = drop::project_root(path);
    if base.as_path() == path {
        return (base, None);
    }
    let only = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    (base, Some(only))
}

/// Whether the source map's file `name` is `only` (when there is one).
fn is_only(name: &str, only: Option<&Path>) -> bool {
    only.is_none_or(|o| std::fs::canonicalize(name).is_ok_and(|real| real == o))
}

/// The edits of one round: for each file on disk, its new text, and the
/// fixes they come from. Overlapping edits are dropped (for a later round).
/// With `only`, edits of other files are left out.
fn round(
    project: &drop::Project,
    accept: Accept,
    root: &Path,
    only: Option<&Path>,
) -> (BTreeMap<PathBuf, String>, Vec<Applied>) {
    let map: &SourceMap = &project.map;
    // Files a fix may edit: the project's own sources and manifests, by
    // their name in the source map.
    let mut edits: BTreeMap<rain_diagnostics::FileId, Vec<(u32, u32, String)>> = BTreeMap::new();
    let mut applied = Vec::new();
    for d in &project.diagnostics {
        let Some(fix) = &d.fix else { continue };
        let ok = match fix.applicability {
            Applicability::Auto => true,
            Applicability::Suggestion => match accept {
                Accept::Auto => false,
                Accept::Copies => d.copies_fix(),
            },
        };
        if !ok || fix.edits.is_empty() {
            continue;
        }
        // All of a fix's edits, or none.
        let clash = fix.edits.iter().any(|e| {
            edits.get(&e.span.file).is_some_and(|es| {
                es.iter().any(|(a, b, _)| {
                    e.span.start < *b.max(&(*a + 1)) && *a < e.span.end.max(e.span.start + 1)
                })
            })
        });
        // Only files of the project being fixed, after symlinks: not a
        // path dependency (another project), a git checkout in the cache,
        // or a file a symlink leads out to (security review 2026-10-30).
        let editable = fix.edits.iter().all(|e| {
            let name = &map.file(e.span.file).name;
            !name.starts_with("std/")
                && std::fs::canonicalize(name).is_ok_and(|real| real.starts_with(root))
                && is_only(name, only)
        });
        if clash || !editable {
            continue;
        }
        for e in &fix.edits {
            edits.entry(e.span.file).or_default().push((
                e.span.start,
                e.span.end,
                e.replacement.clone(),
            ));
        }
        let span = d.span.unwrap_or(fix.edits[0].span);
        let f = map.file(span.file);
        applied.push(Applied {
            code: d.code.id,
            message: fix.message.clone(),
            file: f.name.clone(),
            line: f.line_col(span.start).line,
        });
    }
    let mut out = BTreeMap::new();
    for (file, mut es) in edits {
        let src = map.file(file);
        let mut text = src.text.clone();
        // From the end, so earlier offsets stay right.
        es.sort_by_key(|(a, b, _)| std::cmp::Reverse((*a, *b)));
        for (a, b, r) in es {
            text.replace_range(a as usize..b as usize, &r);
        }
        out.insert(PathBuf::from(&src.name), text);
    }
    (out, applied)
}

/// A line-by-line comparison of two texts: changed lines with `-` and `+`.
fn diff(name: &str, old: &str, new: &str) -> String {
    let (a, b): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    // Common prefix and suffix; the middle is what changed.
    let pre = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..]
        .iter()
        .rev()
        .zip(b[pre..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let mut out = format!("--- {name}\n+++ {name}\n@@ line {} @@\n", pre + 1);
    for l in &a[pre..a.len() - suf] {
        out.push_str(&format!("-{l}\n"));
    }
    for l in &b[pre..b.len() - suf] {
        out.push_str(&format!("+{l}\n"));
    }
    out
}

/// `rain fix [PATH] [--dry-run] [--copies]`. A PATH that's a `.rn` file
/// inside a drop checks the drop and fixes that file only.
pub fn fix(path: &Path, dry_run: bool, json_out: bool, copies: bool) -> ExitCode {
    let accept = if copies { Accept::Copies } else { Accept::Auto };
    let mut all: Vec<Applied> = Vec::new();
    let (path, only) = target(path);
    let (path, only) = (path.as_path(), only.as_deref());
    let root = editable_root(path);
    // With the drop's `test/` files, as `rain test` loads them.
    let mut project = check(path, true);
    let mut rounds = 0;
    let mut diffs = String::new();
    loop {
        let (files, applied) = round(&project, accept, &root, only);
        if applied.is_empty() {
            break;
        }
        rounds += 1;
        if dry_run {
            for (p, text) in &files {
                let old = std::fs::read_to_string(p).unwrap_or_default();
                diffs.push_str(&diff(&crate::display(p), &old, text));
            }
            all.extend(applied);
            break;
        }
        for (p, text) in &files {
            if let Err(e) = crate::write_source(p, text) {
                eprintln!("error: can't write {}: {e}", crate::display(p));
                return ExitCode::from(1);
            }
        }
        all.extend(applied);
        if rounds == 10 {
            break;
        }
        project = check(path, true);
    }
    // For one file of a drop, what's left in that file, and errors
    // anywhere (the drop doesn't build with them).
    if only.is_some() {
        let map = &project.map;
        project.diagnostics.retain(|d| {
            d.severity() == Severity::Error
                || d.span.is_none_or(|s| is_only(&map.file(s.file).name, only))
        });
    }
    let left: Vec<&Diagnostic> = project.diagnostics.iter().collect();
    let errors = render::count(&project.diagnostics, Severity::Error);
    if json_out {
        let fixed: Vec<serde_json::Value> = all
            .iter()
            .map(|a| json!({"code": a.code, "fix": a.message, "file": a.file, "line": a.line}))
            .collect();
        let remaining: serde_json::Value = if dry_run {
            serde_json::Value::Null
        } else {
            serde_json::from_str::<serde_json::Value>(&render::json(
                &project.map,
                &project.diagnostics,
            ))
            .map(|v| v["diagnostics"].clone())
            .unwrap_or_default()
        };
        println!(
            "{}",
            json!({"version": 1, "dry_run": dry_run, "fixed": fixed, "diff": if dry_run { json!(diffs) } else { json!(null) }, "remaining": remaining})
        );
    } else {
        if dry_run {
            print!("{diffs}");
        }
        for a in &all {
            eprintln!("{}:{}: {} ({})", a.file, a.line, a.message, a.code);
        }
        let verb = if dry_run { "would fix" } else { "fixed" };
        let n = all.len();
        eprintln!("{verb} {n} problem{}", if n == 1 { "" } else { "s" });
        if !dry_run && !left.is_empty() {
            eprint!("{}", render::human(&project.map, &project.diagnostics));
            if errors > 0 {
                eprintln!(
                    "error: {errors} error{} left; rain fix applies only unambiguous fixes",
                    if errors == 1 { "" } else { "s" }
                );
                let copies = left.iter().filter(|d| d.copies_fix()).count();
                if accept == Accept::Auto && copies > 0 {
                    eprintln!(
                        "{copies} of them {} a copy (`.clone`): `rain fix --copies` adds {}",
                        if copies == 1 { "is" } else { "are" },
                        if copies == 1 { "it" } else { "them" }
                    );
                }
            }
        }
    }
    if !dry_run && errors > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}
