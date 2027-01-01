//! `rain query show` and `rain edit` (docs/edit.md): guarded edits by
//! definition, for agents.
//!
//! An agent that edits by replacing exact text fails when the text changed
//! since it read it, or when it recalls it slightly wrong; then it reads
//! the file again and retries. Here it edits one definition by its key
//! (`Cart#total/0`, as `rain query definitions` keys them), and only if the
//! definition is still the one it read: `show` gives its text and a hash,
//! and `edit --expect HASH` refuses when the hash no longer matches,
//! answering with the current text and hash so the agent can retry at once.
//!
//! Definitions are found with `rain merge`'s splitter (merge.rs): by syntax
//! when the file parses, else by layout, so a half-typed file elsewhere
//! doesn't stop an edit. The hash covers what an edit replaces: the
//! definition's text from its doc comment to its `end`, so a doc comment
//! changed since it was read isn't lost either.
//!
//! A batch of edits is one transaction: every hash is checked, every new
//! text parsed and every file spliced in memory before anything is
//! written; one stale hash or one syntax error writes nothing. Files are
//! locked (one lock file each, in the drop's `.rain/locks/`) from the first
//! read to the last write, so two agents in one folder don't interleave.
//! After writing, the drop is checked as `rain check` checks it (with its
//! cache, so only what changed is checked again).

use crate::merge::{self, Found};
use crate::{drop, index_query, refactor};
use rain_diagnostics::{FileId, Severity, render};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Component, Path, PathBuf};

/// The hash `show` gives and `edit --expect` compares: 20 hex characters of
/// the SHA-256 of the definition's text from its doc comment to its `end`.
pub fn edit_hash(text: &str) -> String {
    let d = Sha256::digest(text.as_bytes());
    d.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// Finding definitions.

/// The folder a path's drop is in, and the files to look in: the one `.rn`
/// file given, the drop's `src/` and `test/` files, or, in a folder without
/// a `src/` (each of Rain's own `std/NAME`, with its code beside `test/`),
/// every file in it.
fn scope(path: &Path) -> (PathBuf, Vec<PathBuf>) {
    let root = drop::project_root(path);
    if path.extension().is_some_and(|e| e == "rn") {
        // A file on its own: the folder it's in.
        let root = if root == path {
            match path.parent() {
                Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
                _ => PathBuf::from("."),
            }
        } else {
            root
        };
        return (root, vec![path.to_path_buf()]);
    }
    let mut files = Vec::new();
    rn_files(&root.join("src"), &mut files);
    if files.is_empty() {
        rn_files(&root, &mut files);
    } else {
        rn_files(&root.join("test"), &mut files);
    }
    (root, files)
}

/// What to check (and look references up in) for a path in the drop folder
/// `root`: the drop, or a `.rn` file that isn't one of a drop's as a
/// program of its own, as `rain check FILE` does. An error says why there's
/// nothing to check: a folder without a `rain.yml` isn't a program, and
/// Rain's own `std/` files only mean something inside a built `rain`.
fn checkable(path: &Path, root: &Path) -> Result<PathBuf, String> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let in_std = abs.ancestors().any(|a| {
        a.file_name().is_some_and(|n| n == "std")
            && a.parent()
                .is_some_and(|p| p.join("crates/driver/src/core.rs").is_file())
    });
    if in_std {
        return Err(
            "Rain's own std files are checked as part of a `rain` built with them: `cargo build`, then run that `rain`'s tests"
                .into(),
        );
    }
    let has_manifest = root.join("rain.yml").is_file();
    if path.extension().is_some_and(|e| e == "rn") {
        let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let of_drop = has_manifest
            && ["src", "test"]
                .iter()
                .any(|d| abs.starts_with(real_root.join(d)));
        return Ok(if of_drop {
            root.to_path_buf()
        } else {
            path.to_path_buf()
        });
    }
    if has_manifest {
        return Ok(root.to_path_buf());
    }
    Err("this folder has no rain.yml, so there's no program to check: check one of its files with `--path FILE.rn`, or a program that uses them".into())
}

/// `.rn` files under `dir`, sorted, leaving out hidden folders (`.git`,
/// `.rain`) and build output.
fn rn_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|n| n.to_string_lossy().to_string());
        if name
            .as_deref()
            .is_some_and(|n| n.starts_with('.') || n == "target" || n == "bin")
        {
            continue;
        }
        if p.is_dir() {
            rn_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rn") {
            out.push(p);
        }
    }
}

/// A key without its drop: `shop|Cart#total/0` is `Cart#total/0`.
pub(crate) fn local_key(key: &str) -> &str {
    match key.split_once('|') {
        Some((d, rest))
            if !d.is_empty()
                && d.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') =>
        {
            rest
        }
        _ => key,
    }
}

/// Whether a definition answers to `key`: its key exactly; the index's
/// `test "x"` for a property or fuzz block named x too; or a function's
/// key without its arity (`Cart#total` for `Cart#total/0`), which
/// [`find`] accepts only when one definition answers.
fn answers(f: &Found, key: &str, loose: bool) -> bool {
    if f.key == key {
        return true;
    }
    if let Some(name) = key.strip_prefix("test ")
        && matches!(f.kind, "property" | "fuzz")
        && f.key == format!("{} {name}", f.kind)
    {
        return true;
    }
    loose
        && !key.contains('/')
        && f.key
            .strip_prefix(key)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// One file as read: its text and its definitions.
struct Read {
    file: PathBuf,
    text: String,
    defs: Vec<Found>,
    by_layout: bool,
}

fn read_file(file: &Path) -> Result<Read, String> {
    let text =
        std::fs::read_to_string(file).map_err(|e| format!("can't read {}: {e}", file.display()))?;
    let (defs, by_layout) =
        merge::definitions(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(Read {
        file: file.to_path_buf(),
        text,
        defs,
        by_layout,
    })
}

/// Where `key` is among `files`: (file index, definition index). An error
/// says it's missing or which definitions it could be.
fn find(reads: &[Read], key: &str, root: &Path) -> Result<(usize, usize), String> {
    let key = local_key(key);
    for loose in [false, true] {
        let hits: Vec<(usize, usize)> = reads
            .iter()
            .enumerate()
            .flat_map(|(fi, r)| {
                r.defs
                    .iter()
                    .enumerate()
                    .filter(move |(_, f)| answers(f, key, loose))
                    .map(move |(di, _)| (fi, di))
            })
            .collect();
        match hits.len() {
            0 => continue,
            1 => return Ok(hits[0]),
            _ => {
                let list: Vec<String> = hits
                    .iter()
                    .map(|&(fi, di)| {
                        let r = &reads[fi];
                        let f = &r.defs[di];
                        format!(
                            "`{}` at {}:{}",
                            f.key,
                            rel(&r.file, root),
                            line_of(&r.text, f.start)
                        )
                    })
                    .collect();
                return Err(format!(
                    "`{key}` could be {}; give the full key, or the file with --path",
                    list.join(", ")
                ));
            }
        }
    }
    let near = close_keys(reads, key);
    Err(format!(
        "no definition `{key}` in {}{}",
        if reads.len() == 1 {
            rel(&reads[0].file, root)
        } else {
            format!("the {} files here", reads.len())
        },
        if near.is_empty() {
            String::new()
        } else {
            let list: Vec<String> = near.iter().map(|k| format!("`{k}`")).collect();
            format!("; did you mean {}?", list.join(", "))
        }
    ))
}

/// [`find`] for a rename: a type declared in several places (reopened) is
/// one type, so any of its declarations will do; the one whose hash is
/// `expect`, else the first.
fn find_renamed(
    reads: &[Read],
    key: &str,
    expect: Option<&str>,
    root: &Path,
) -> Result<(usize, usize), String> {
    let local = local_key(key);
    let parts: Vec<(usize, usize)> = reads
        .iter()
        .enumerate()
        .flat_map(|(fi, r)| {
            r.defs
                .iter()
                .enumerate()
                .filter(|(_, f)| f.key == local && matches!(f.kind, "struct" | "class" | "module"))
                .map(move |(di, _)| (fi, di))
        })
        .collect();
    let as_expected = parts.iter().copied().find(|&(fi, di)| {
        let (r, f) = (&reads[fi], &reads[fi].defs[di]);
        expect == Some(edit_hash(&r.text[f.start..f.end]).as_str())
    });
    match as_expected.or(parts.first().copied()) {
        Some(at) => Ok(at),
        None => find(reads, key, root),
    }
}

/// The definition an edit's key names.
fn find_for(reads: &[Read], op: &Op, root: &Path) -> Result<(usize, usize), String> {
    let key = op.key().unwrap_or_default();
    match op {
        Op::Rename { expect, .. } => find_renamed(reads, key, Some(expect), root),
        _ => find(reads, key, root),
    }
}

/// `rain rename OLD NEW` as an edit: `old` is a key as `show` takes it, and
/// its hash is the definition's as it is now (one command, so nothing was
/// read before that could be stale). `new` may be written like the key
/// (`Geo::Dot` for `Geo::Point`, `Cart#sum` for `Cart#total`).
pub fn rename_op(path: &Path, old: &str, new: &str) -> Result<Op, String> {
    let (root, files) = scope(path);
    let reads: Vec<Read> = files.iter().filter_map(|f| read_file(f).ok()).collect();
    if reads.is_empty() {
        return Err(format!("there are no .rn files at {}", path.display()));
    }
    let (fi, di) = find_renamed(&reads, old, None, &root).map_err(|e| {
        // A member of an enum isn't a definition of its own.
        let of_enum = local_key(old).rsplit_once("::").is_some_and(|(ty, _)| {
            reads
                .iter()
                .flat_map(|r| &r.defs)
                .any(|d| d.key == ty && d.kind == "enum")
        });
        if of_enum {
            format!("{e} (an enum's members can't be renamed yet, only the enum)")
        } else {
            e
        }
    })?;
    let f = &reads[fi].defs[di];
    let (head, arity) = match f.key.rfind('/') {
        Some(i) if is_function(f.kind) => f.key.split_at(i),
        _ => (f.key.as_str(), ""),
    };
    let to = local_key(new);
    let to = to.strip_suffix(arity).unwrap_or(to);
    let to = head
        .strip_suffix(f.name.as_str())
        .filter(|before| !before.is_empty())
        .and_then(|before| to.strip_prefix(before))
        .unwrap_or(to);
    if to.contains("::") || to.contains(['#', '.', '/']) {
        return Err(format!(
            "`{new}` isn't a new name for `{}`: a rename changes only the last name (`rain rename {} {}`); to move it, see `rain edit`'s move",
            f.key,
            old,
            to.rsplit(['#', '.', ':']).next().unwrap_or("NAME")
        ));
    }
    Ok(Op::Rename {
        key: f.key.clone(),
        expect: edit_hash(&reads[fi].text[f.start..f.end]),
        to: to.to_string(),
    })
}

/// The name a key ends in: `total` for `Cart#total/0`, `Point` for
/// `Geo::Point`.
fn bare_name(key: &str) -> &str {
    // An operator's name may hold a `/` (`Vec#//1`), so only an arity goes.
    let key = match key.rsplit_once('/') {
        Some((k, n)) if !k.is_empty() && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
            k
        }
        _ => key,
    };
    let cut = key.rfind(['#', '.', ':']).map_or(0, |i| i + 1);
    if cut == key.len() { key } else { &key[cut..] }
}

/// Up to five keys an unknown one may have meant: the definitions with
/// that very name (in another type, with a module in front, `.` for `#`),
/// the ones whose types look most like the given one first; else the ones
/// whose name is a likely typo away. In a fixed order.
fn close_keys(reads: &[Read], key: &str) -> Vec<String> {
    use rain_diagnostics::suggest::distance;
    if key.contains('"') {
        // A test: its name's words are what one remembers of it.
        let name = key.split('"').nth(1).unwrap_or("").to_lowercase();
        let mut hits: Vec<String> = reads
            .iter()
            .flat_map(|r| &r.defs)
            .filter(|f| {
                let have = f.key.split('"').nth(1).unwrap_or("").to_lowercase();
                !name.is_empty()
                    && !have.is_empty()
                    && (have.contains(&name)
                        || name.contains(&have)
                        || distance(&have, &name) <= name.chars().count() / 3)
            })
            .map(|f| f.key.clone())
            .collect();
        hits.sort();
        hits.dedup();
        hits.truncate(5);
        return hits;
    }
    let name = bare_name(key);
    let limit = (name.chars().count() / 3).max(1);
    let mut hits: Vec<(usize, usize, &str)> = reads
        .iter()
        .flat_map(|r| &r.defs)
        .filter(|f| !f.key.contains('"'))
        .filter_map(|f| {
            let d = distance(bare_name(&f.key), name);
            (d <= limit).then(|| (d, distance(&f.key, key), f.key.as_str()))
        })
        .collect();
    hits.sort();
    hits.dedup();
    let best = hits.first().map_or(0, |h| h.0);
    hits.into_iter()
        .filter(|h| h.0 == best)
        .take(5)
        .map(|h| h.2.to_string())
        .collect()
}

fn rel(file: &Path, root: &Path) -> String {
    let r = file.strip_prefix(root).unwrap_or(file);
    let s = r.to_string_lossy().replace('\\', "/");
    s.strip_prefix("./").map(str::to_string).unwrap_or(s)
}

/// The 1-based line of a byte offset.
/// A definition's contract clauses as written (SPEC §3, "Contracts"): a
/// method's `expects` and `ensures`, a type's `invariant`s (not its
/// methods'); `None` when its text doesn't parse alone.
fn clauses_in(def_text: &str) -> Option<Vec<String>> {
    use rain_syntax::ast::ExprKind as AK;
    let parsed = rain_syntax::parse(FileId(0), def_text);
    if !parsed.complete {
        return None;
    }
    let line = |e: &rain_syntax::ast::Expr| {
        def_text
            .get(e.span.start as usize..e.span.end as usize)
            .map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
    };
    Some(match parsed.file.items.first().map(|e| &e.kind) {
        Some(AK::Def(d)) => d.contracts.iter().filter_map(line).collect(),
        Some(AK::TypeDecl(t)) => t
            .body
            .iter()
            .filter(|e| matches!(e.kind, AK::Contract(_)))
            .filter_map(line)
            .collect(),
        _ => Vec::new(),
    })
}

fn line_of(text: &str, at: usize) -> usize {
    text[..at.min(text.len())].matches('\n').count() + 1
}

/// What `show` and a refused edit say about one definition.
fn described(r: &Read, f: &Found, root: &Path) -> Value {
    let parent = f.parent.map(|p| r.defs[p].key.clone());
    json!({
        "key": f.key,
        "kind": f.kind,
        "name": f.name,
        "file": rel(&r.file, root),
        "line": line_of(&r.text, f.start),
        "end_line": line_of(&r.text, f.end),
        "in": parent,
        "hash": edit_hash(&r.text[f.start..f.end]),
        "draft": f.draft,
        "text": &r.text[f.start..f.end],
    })
}

/// The files of a scope, read; a file nothing can split is left out,
/// unless it's the only one.
fn read_all(files: &[PathBuf]) -> Result<Vec<Read>, String> {
    let mut reads = Vec::new();
    for f in files {
        match read_file(f) {
            Ok(r) => reads.push(r),
            Err(e) if files.len() == 1 => return Err(e),
            Err(_) => {}
        }
    }
    Ok(reads)
}

/// One definition as `show` gives it, with how its file was split.
fn shown_one(r: &Read, f: &Found, root: &Path) -> Value {
    let mut v = described(r, f, root);
    v["split"] = json!(if r.by_layout { "layout" } else { "syntax" });
    v
}

/// The human form of one definition `show` gives.
fn shown_human(v: &Value) -> String {
    format!(
        "{}:{}-{}  {} `{}`  hash {}{}\n{}\n",
        v["file"].as_str().unwrap_or(""),
        v["line"],
        v["end_line"],
        v["kind"].as_str().unwrap_or(""),
        v["key"].as_str().unwrap_or(""),
        v["hash"].as_str().unwrap_or(""),
        if v["draft"] == json!(true) {
            "  (draft)"
        } else {
            ""
        },
        v["text"].as_str().unwrap_or("")
    )
}

/// Whether a definition is a function or method (what has callers).
fn is_function(kind: &str) -> bool {
    matches!(kind, "def" | "method" | "class_method")
}

/// The callers of a function, from the definition index as the last check
/// left it, each with its text and hash from the files as they are now
/// (so it can go straight into an edit). `at` is what was checked
/// ([`checkable`]). An error when there's no index.
fn callers_of(reads: &[Read], key: &str, root: &Path, at: &Path) -> Result<Vec<Value>, String> {
    let out = index_query::dependents(at, key, index_query::Edges::Calls, false, true, true)?;
    let j: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let mut list = Vec::new();
    for d in j["dependents"].as_array().into_iter().flatten() {
        let ckey = d["key"].as_str().unwrap_or("");
        let file = d["file"].as_str().unwrap_or("");
        // In the file the index names it in, else anywhere (it moved).
        let here: Vec<usize> = (0..reads.len())
            .filter(|&i| rel(&reads[i].file, root) == file)
            .collect();
        let hit = here
            .iter()
            .find_map(|&i| {
                let only = std::slice::from_ref(&reads[i]);
                find(only, local_key(ckey), root)
                    .ok()
                    .map(|(_, di)| (i, di))
            })
            .or_else(|| find(reads, ckey, root).ok());
        let mut v = match hit {
            Some((fi, di)) => described(&reads[fi], &reads[fi].defs[di], root),
            None => json!({
                "key": local_key(ckey),
                "file": file,
                "error": "not in the files as they are now (the index is older than them); run `rain check`",
            }),
        };
        v["depth"] = d["depth"].clone();
        list.push(v);
    }
    Ok(list)
}

/// `rain query show KEY... [--callers] [--path P]`: one key without
/// `--callers` answers with the definition itself, as before; several keys
/// or `--callers` answer with `{version, definitions, callers?, missing?}`.
/// Counted in the drop's usage file ([`count`]).
pub fn show(path: &Path, keys: &[String], callers: bool, json_out: bool) -> Result<String, String> {
    let r = show_uncounted(path, keys, callers, json_out);
    count(path, |u| {
        bump(u, &["show", "calls"], 1);
        if from_mcp() {
            bump(u, &["show", "from_mcp"], 1);
        }
        bump(u, &["show", "keys"], keys.len() as u64);
        if callers {
            bump(u, &["show", "with_callers"], 1);
        }
        if r.is_err() {
            bump(u, &["show", "not_found"], 1);
        }
    });
    r
}

fn show_uncounted(
    path: &Path,
    keys: &[String],
    callers: bool,
    json_out: bool,
) -> Result<String, String> {
    let (root, files) = scope(path);
    let reads = read_all(&files)?;
    if keys.is_empty() {
        return Err("give at least one key".into());
    }
    if keys.len() == 1 && !callers {
        let (fi, di) = find(&reads, &keys[0], &root)?;
        let mut v = shown_one(&reads[fi], &reads[fi].defs[di], &root);
        v["version"] = json!(1);
        if json_out {
            return Ok(format!("{v}\n"));
        }
        return Ok(shown_human(&v));
    }
    let mut defs = Vec::new();
    let mut missing = Vec::new();
    let mut found: Vec<(String, &'static str)> = Vec::new();
    let mut seen = BTreeSet::new();
    for key in keys {
        match find(&reads, key, &root) {
            Ok((fi, di)) => {
                let f = &reads[fi].defs[di];
                // A key given twice (or two keys for one definition) once.
                if seen.insert((fi, di)) {
                    defs.push(shown_one(&reads[fi], f, &root));
                    found.push((f.key.clone(), f.kind));
                }
            }
            Err(e) => missing.push(json!({"key": key, "error": e})),
        }
    }
    if defs.is_empty() {
        let errors: Vec<&str> = missing.iter().filter_map(|m| m["error"].as_str()).collect();
        return Err(errors.join("\n"));
    }
    let mut v = json!({"version": 1, "definitions": defs});
    if callers {
        // Callers may be anywhere in the drop, also with --path FILE.
        let drop_reads;
        let all = if path.extension().is_some_and(|e| e == "rn") {
            drop_reads = read_all(&scope(&root).1)?;
            &drop_reads
        } else {
            &reads
        };
        let at = checkable(path, &root).unwrap_or_else(|_| root.clone());
        let mut by_key = serde_json::Map::new();
        let mut notes = Vec::new();
        for (key, kind) in &found {
            if !is_function(kind) {
                continue;
            }
            match callers_of(all, key, &root, &at) {
                Ok(list) => {
                    by_key.insert(key.clone(), json!(list));
                }
                Err(e) => {
                    notes.push(json!(format!("callers of `{key}`: {e}")));
                }
            }
        }
        v["callers"] = Value::Object(by_key);
        if !notes.is_empty() {
            v["notes"] = json!(notes);
        }
    }
    if !missing.is_empty() {
        v["missing"] = json!(missing);
    }
    if json_out {
        return Ok(format!("{v}\n"));
    }
    let mut out = String::new();
    for d in v["definitions"].as_array().into_iter().flatten() {
        out.push_str(&shown_human(d));
        out.push('\n');
    }
    for (key, list) in v["callers"].as_object().into_iter().flatten() {
        let list = list.as_array().map(Vec::as_slice).unwrap_or_default();
        out.push_str(&if list.is_empty() {
            format!("callers of `{key}`: none\n\n")
        } else {
            format!("callers of `{key}`:\n\n")
        });
        for c in list {
            if let Some(e) = c["error"].as_str() {
                out.push_str(&format!("`{}`: {e}\n\n", c["key"].as_str().unwrap_or("")));
            } else {
                out.push_str(&shown_human(c));
                out.push('\n');
            }
        }
    }
    for n in v["notes"].as_array().into_iter().flatten() {
        out.push_str(&format!("note: {}\n", n.as_str().unwrap_or("")));
    }
    for m in v["missing"].as_array().into_iter().flatten() {
        out.push_str(&format!("missing: {}\n", m["error"].as_str().unwrap_or("")));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Edits.

/// One edit of a batch.
#[derive(Clone, Debug)]
pub enum Op {
    /// Replace a definition (doc comment to `end`) with `text`.
    Replace {
        key: String,
        expect: String,
        text: String,
    },
    /// Replace `old` with `new` inside a definition (doc comment to
    /// `end`), exactly as written: a small edit without the whole text.
    /// `old` must be there once, or `all` replaces each. `old` is itself
    /// what the definition is expected to hold, so `expect` is optional.
    ReplaceIn {
        key: String,
        expect: Option<String>,
        old: String,
        new: String,
        all: bool,
    },
    /// Remove a definition and its doc comment.
    Remove { key: String, expect: String },
    /// Add `text` after a definition, at its indentation.
    AddAfter {
        key: String,
        expect: Option<String>,
        text: String,
    },
    /// Add `text` at the end of a type, before its `end`.
    AddIn {
        key: String,
        expect: Option<String>,
        text: String,
    },
    /// Add `text` at the end of a file of the drop (made if it's missing).
    AddToFile { file: String, text: String },
    /// Add `require "X"` to a file, after its other requires; nothing
    /// when it has it already.
    AddRequire { file: String, require: String },
    /// Rename a function, method, constant or type to `to`, with every
    /// reference the checker finds (overriding methods too).
    Rename {
        key: String,
        expect: String,
        to: String,
    },
    /// Change a function's parameters to `params` (in their new order;
    /// one left out is removed), and every call of it.
    Signature {
        key: String,
        expect: String,
        params: Vec<refactor::ParamSpec>,
    },
    /// Move a definition to the end of another file, or into a type,
    /// with the `require` lines that needs.
    Move {
        key: String,
        expect: String,
        file: Option<String>,
        into: Option<String>,
    },
}

impl Op {
    fn name(&self) -> &'static str {
        match self {
            Op::Replace { .. } => "replace",
            Op::ReplaceIn { .. } => "replace_in",
            Op::Remove { .. } => "remove",
            Op::AddAfter { .. } => "add_after",
            Op::AddIn { .. } => "add_in",
            Op::AddToFile { .. } => "add_to_file",
            Op::AddRequire { .. } => "add_require",
            Op::Rename { .. } => "rename",
            Op::Signature { .. } => "signature",
            Op::Move { .. } => "move",
        }
    }
    fn key(&self) -> Option<&str> {
        match self {
            Op::Replace { key, .. }
            | Op::ReplaceIn { key, .. }
            | Op::Remove { key, .. }
            | Op::AddAfter { key, .. }
            | Op::AddIn { key, .. }
            | Op::Rename { key, .. }
            | Op::Signature { key, .. }
            | Op::Move { key, .. } => Some(key),
            Op::AddToFile { .. } | Op::AddRequire { .. } => None,
        }
    }
    fn expect(&self) -> Option<&str> {
        match self {
            Op::Replace { expect, .. }
            | Op::Remove { expect, .. }
            | Op::Rename { expect, .. }
            | Op::Signature { expect, .. }
            | Op::Move { expect, .. } => Some(expect),
            Op::ReplaceIn { expect, .. }
            | Op::AddAfter { expect, .. }
            | Op::AddIn { expect, .. } => expect.as_deref(),
            Op::AddToFile { .. } | Op::AddRequire { .. } => None,
        }
    }
    fn text(&self) -> Option<&str> {
        match self {
            Op::Replace { text, .. }
            | Op::AddAfter { text, .. }
            | Op::AddIn { text, .. }
            | Op::AddToFile { text, .. } => Some(text),
            Op::ReplaceIn { .. }
            | Op::Remove { .. }
            | Op::AddRequire { .. }
            | Op::Rename { .. }
            | Op::Signature { .. }
            | Op::Move { .. } => None,
        }
    }
}

/// A batch from JSON: `{"edits": [...]}` or the list itself; each edit
/// `{"op", "key", "expect", "text", "file"}` (`op` defaults to replace, or
/// to replace_in with `old`; `hash`, what `show` calls it, is `expect`).
pub fn ops_from_json(text: &str) -> Result<Vec<Op>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| format!("the edits aren't JSON: {e}"))?;
    let list = match &v {
        Value::Array(a) => a,
        Value::Object(o) => match o.get("edits") {
            Some(Value::Array(a)) => a,
            _ => return Err("expected {\"edits\": [...]} or a list of edits".into()),
        },
        _ => return Err("expected {\"edits\": [...]} or a list of edits".into()),
    };
    if list.is_empty() {
        return Err("no edits".into());
    }
    list.iter()
        .enumerate()
        .map(|(i, e)| op_from_json(e).map_err(|m| format!("edit {}: {m}", i + 1)))
        .collect()
}

fn op_from_json(e: &Value) -> Result<Op, String> {
    let Some(o) = e.as_object() else {
        return Err("each edit is an object".into());
    };
    let known = [
        "op", "key", "expect", "hash", "text", "old", "new", "all", "file", "require", "to",
        "params", "into",
    ];
    if let Some(k) = o.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(format!(
            "unknown field `{k}` (an edit has op, key, expect, text, old, new, all, file, require, to, params, into)"
        ));
    }
    let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
    // `show` calls it `hash`, so an edit may too.
    if let (Some(a), Some(b)) = (s("expect"), s("hash"))
        && a != b
    {
        return Err("`expect` and `hash` are the same thing, and differ here".into());
    }
    let s = |k: &str| match k {
        "expect" => s("expect").or_else(|| s("hash")),
        _ => s(k),
    };
    let need = |k: &str, op: &str| s(k).ok_or_else(|| format!("`{op}` needs `{k}`"));
    let op = s("op").unwrap_or_else(|| {
        if o.contains_key("old") && !o.contains_key("text") {
            "replace_in".into()
        } else {
            "replace".into()
        }
    });
    Ok(match op.as_str() {
        "replace" => Op::Replace {
            key: need("key", &op)?,
            expect: need("expect", &op)?,
            text: need("text", &op)?,
        },
        "replace_in" => Op::ReplaceIn {
            key: need("key", &op)?,
            expect: s("expect"),
            old: need("old", &op)?,
            new: need("new", &op)?,
            all: match o.get("all") {
                None => false,
                Some(Value::Bool(b)) => *b,
                Some(_) => return Err("`all` is true or false".into()),
            },
        },
        "remove" => Op::Remove {
            key: need("key", &op)?,
            expect: need("expect", &op)?,
        },
        "add_after" => Op::AddAfter {
            key: need("key", &op)?,
            expect: s("expect"),
            text: need("text", &op)?,
        },
        "add_in" => Op::AddIn {
            key: need("key", &op)?,
            expect: s("expect"),
            text: need("text", &op)?,
        },
        "add_to_file" => Op::AddToFile {
            file: need("file", &op)?,
            text: need("text", &op)?,
        },
        "add_require" => Op::AddRequire {
            file: need("file", &op)?,
            require: need("require", &op)?,
        },
        "rename" => Op::Rename {
            key: need("key", &op)?,
            expect: need("expect", &op)?,
            to: need("to", &op)?,
        },
        "move" => {
            let (file, into) = (s("file"), s("into"));
            if file.is_none() && into.is_none() {
                return Err("`move` needs `file` (where it goes), `into` (a type), or both".into());
            }
            Op::Move {
                key: need("key", &op)?,
                expect: need("expect", &op)?,
                file,
                into,
            }
        }
        "signature" => Op::Signature {
            key: need("key", &op)?,
            expect: need("expect", &op)?,
            params: match o.get("params") {
                Some(Value::Array(a)) => a
                    .iter()
                    .map(refactor::ParamSpec::from_json)
                    .collect::<Result<_, _>>()?,
                _ => return Err("`signature` needs `params`: the new parameters, in order".into()),
            },
        },
        other => {
            return Err(format!(
                "unknown op `{other}` (replace, replace_in, remove, add_after, add_in, add_to_file, add_require, rename, signature, move)"
            ));
        }
    })
}

/// Options of `rain edit`.
pub struct Options {
    /// A drop folder, or one `.rn` file to find keys in.
    pub path: PathBuf,
    /// Check the drop after writing (default).
    pub check: bool,
    /// Then apply the fixes `rain fix` applies, checking again (bounded
    /// rounds, as `rain fix`).
    pub fix: bool,
}

/// What `rain edit` answers, and whether it's a failure (exit 1).
pub struct Answer {
    pub json: Value,
    pub failed: bool,
}

/// The new text, without the indentation its lines share and without
/// blank lines around it; formatted as `rain fmt` would when it parses.
/// An error when it doesn't parse, or isn't what the edit puts there.
fn prepared(op: &Op, text: &str) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    let first = lines.iter().position(|l| !l.trim().is_empty());
    let Some(first) = first else {
        return Err("the new text is empty (use op `remove` to delete a definition)".into());
    };
    let last = lines
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .unwrap_or(first);
    let lines = &lines[first..=last];
    let shared = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    let body: Vec<&str> = lines
        .iter()
        .map(|l| {
            if l.len() >= shared {
                &l[shared..]
            } else {
                l.trim_start()
            }
        })
        .collect();
    let body = body.join("\n");
    let parsed = rain_syntax::parse(FileId(0), &body);
    if !parsed.complete {
        let e = parsed
            .errors
            .first()
            .map_or_else(|| "a syntax error".to_string(), |d| d.message.clone());
        return Err(format!("the new text doesn't parse: {e}"));
    }
    let (defs, _) = merge::definitions(&body)?;
    let top = defs.iter().filter(|d| d.parent.is_none()).count();
    if matches!(op, Op::Replace { .. }) && (top != 1 || parsed.file.items.len() != 1) {
        return Err(format!(
            "a replace takes exactly one definition (the new text has {}); add the others with add_after",
            parsed.file.items.len()
        ));
    }
    if top == 0 {
        return Err("the new text has no definition in it".into());
    }
    Ok(match rain_syntax::fmt::format_source(FileId(0), &body) {
        Ok(f) => f.trim_end().to_string(),
        Err(_) => body,
    })
}

/// `text`'s lines with `indent` before each but the first (which goes
/// where the old text started) unless `first` is set; blank lines stay
/// empty.
fn indented(text: &str, indent: &str, first: bool) -> String {
    text.lines()
        .enumerate()
        .map(|(i, l)| {
            if l.is_empty() || (i == 0 && !first) {
                l.to_string()
            } else {
                format!("{indent}{l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where a line starts.
fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// One change to a file's text: replace `start..end` with `with`; `mark`
/// is where the new definition starts inside `with`, for its new key.
struct Splice {
    start: usize,
    end: usize,
    with: String,
    mark: Option<usize>,
    op: usize,
}

/// A file inside the drop, from a path relative to its folder.
fn inside(root: &Path, file: &str) -> Result<PathBuf, String> {
    let p = Path::new(file);
    if p.is_absolute()
        || p.components()
            .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(format!("`{file}` isn't a path inside the drop"));
    }
    if p.extension().is_none_or(|e| e != "rn") {
        return Err(format!("`{file}` isn't a .rn file"));
    }
    Ok(root.join(p))
}

/// Holds one lock file per edited file until dropped.
struct Locks(Vec<File>);

impl Drop for Locks {
    fn drop(&mut self) {
        for f in &self.0 {
            let _ = f.unlock();
        }
    }
}

fn lock(root: &Path, files: &BTreeSet<PathBuf>) -> Result<Locks, String> {
    let dir = root.join(".rain").join("locks");
    std::fs::create_dir_all(&dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    let mut held = Vec::new();
    for f in files {
        let abs = std::fs::canonicalize(f).unwrap_or_else(|_| f.clone());
        let name = format!("edit-{}.lock", edit_hash(&abs.to_string_lossy()));
        let file = File::create(dir.join(name)).map_err(|e| format!("can't lock: {e}"))?;
        file.lock().map_err(|e| format!("can't lock: {e}"))?;
        held.push(file);
    }
    Ok(Locks(held))
}

/// Writes through a file beside it, renamed over it, so a reader never
/// sees half a file.
fn write_whole(file: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = file.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    }
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let tmp = file.with_file_name(format!(".{name}.rain-edit"));
    std::fs::write(&tmp, text).map_err(|e| format!("can't write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, file).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("can't write {}: {e}", file.display())
    })
}

/// `rain edit`: applies the batch, or nothing. Counted in the drop's
/// usage file ([`count`]).
pub fn run(ops: &[Op], o: &Options) -> Answer {
    let a = match apply(ops, o) {
        Ok(a) => a,
        Err(e) => Answer {
            json: json!({"version": 1, "written": false, "error": e}),
            failed: true,
        },
    };
    count(&o.path, |u| {
        bump(u, &["edit", "calls"], 1);
        if from_mcp() {
            bump(u, &["edit", "from_mcp"], 1);
        }
        for op in ops {
            bump(u, &["edit", "ops", op.name()], 1);
        }
        if o.fix {
            bump(u, &["edit", "with_fix"], 1);
        }
        match a.json["written"].as_array() {
            Some(files) => {
                bump(u, &["edit", "written"], 1);
                for f in files.iter().filter_map(Value::as_str) {
                    bump(u, &["files", f], 1);
                }
                if a.json["check"]["errors"].as_u64().is_some_and(|n| n > 0) {
                    bump(u, &["edit", "check_failed"], 1);
                }
                if a.json["fixes"].is_object() {
                    bump(u, &["edit", "fixes_offered"], 1);
                }
            }
            None if a.json["stale"].is_array() => bump(u, &["edit", "stale"], 1),
            None => bump(u, &["edit", "refused"], 1),
        }
    });
    a
}

// ---------------------------------------------------------------------------
// Counting use.

/// Where `show` and `edit` count their use: the drop's
/// `.rain/edit-usage.json`.
pub fn usage_file(root: &Path) -> PathBuf {
    root.join(".rain").join("edit-usage.json")
}

/// Adds to the counts in the usage file of the drop at `path`, so it can
/// be seen whether agents edit by definition.
/// Counts only, with
/// sorted keys: no times, nothing sent anywhere. Not in a folder without
/// `rain.yml`, or with `RAIN_EDIT_USAGE=0`.
fn count(path: &Path, add: impl FnOnce(&mut Value)) {
    if std::env::var_os("RAIN_EDIT_USAGE").is_some_and(|v| v == "0") {
        return;
    }
    let root = drop::project_root(path);
    let root = if root.is_file() {
        root.parent().map(Path::to_path_buf).unwrap_or_default()
    } else {
        root
    };
    if !root.join("rain.yml").is_file() {
        return;
    }
    let file = usage_file(&root);
    let mut u: Value = std::fs::read_to_string(&file)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .filter(|v: &Value| v["version"] == 1)
        .unwrap_or_else(|| json!({"version": 1}));
    add(&mut u);
    let _ = write_whole(&file, &format!("{}\n", sorted(&u)));
}

/// Whether this run came through `rain mcp` (it sets `RAIN_EDIT_VIA`).
fn from_mcp() -> bool {
    std::env::var_os("RAIN_EDIT_VIA").is_some_and(|v| v == "mcp")
}

/// `n` added to the number at `path` in `u`, made if missing.
fn bump(u: &mut Value, path: &[&str], n: u64) {
    let mut cur = u;
    for (i, k) in path.iter().enumerate() {
        if !cur.is_object() {
            *cur = json!({});
        }
        let map = cur.as_object_mut().expect("an object");
        let last = i + 1 == path.len();
        let next = map
            .entry(k.to_string())
            .or_insert_with(|| if last { json!(0) } else { json!({}) });
        cur = next;
    }
    *cur = json!(cur.as_u64().unwrap_or(0) + n);
}

/// JSON with every object's keys sorted, two-space indented.
fn sorted(v: &Value) -> String {
    fn norm(v: &Value) -> Value {
        match v {
            Value::Object(m) => {
                let s: BTreeMap<&String, Value> = m.iter().map(|(k, v)| (k, norm(v))).collect();
                Value::Object(s.into_iter().map(|(k, v)| (k.clone(), v)).collect())
            }
            other => other.clone(),
        }
    }
    serde_json::to_string_pretty(&norm(v)).unwrap_or_default()
}

fn apply(ops: &[Op], o: &Options) -> Result<Answer, String> {
    let (root, scope_files) = scope(&o.path);
    // Which files the keys are in (read once to find out), then lock those
    // and read them again under the lock.
    let mut wanted: BTreeSet<PathBuf> = BTreeSet::new();
    // Refactoring ops' edits, from the checker's references (before the
    // lock: checking takes a while; the files are compared again under it).
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let by_canon: BTreeMap<PathBuf, PathBuf> =
        scope_files.iter().map(|f| (canon(f), f.clone())).collect();
    let pre: Vec<Read> = scope_files
        .iter()
        .filter_map(|f| read_file(f).ok())
        .collect();
    // A move into a type that makes a free function its class method.
    let qualify: BTreeMap<usize, String> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| match op {
            Op::Move {
                key,
                into: Some(ty),
                ..
            } => {
                let (fi, di) = find(&pre, key, &root).ok()?;
                let f = &pre[fi].defs[di];
                (f.kind == "def" && !f.key.starts_with("self."))
                    .then(|| (i, local_key(ty).to_string()))
            }
            _ => None,
        })
        .collect();
    let mut plans: BTreeMap<usize, refactor::Plan> = BTreeMap::new();
    if !qualify.is_empty()
        || ops
            .iter()
            .any(|o| matches!(o, Op::Rename { .. } | Op::Signature { .. }))
    {
        let c = refactor::check(
            &checkable(&o.path, &root).unwrap_or_else(|_| root.clone()),
            "this edit",
        )?;
        for (i, op) in ops.iter().enumerate() {
            let plan = match op {
                Op::Rename { key, to, .. } => refactor::rename(&c, key, to, &scope_files),
                Op::Signature { key, params, .. } => refactor::signature(&c, key, params),
                Op::Move { key, .. } if qualify.contains_key(&i) => {
                    refactor::qualify(&c, key, &qualify[&i])
                }
                _ => continue,
            };
            {
                let plan = plan.map_err(|e| format!("edit {}: {e}", i + 1))?;
                for f in plan.texts.keys() {
                    // A template isn't among the .rn files: named from the
                    // folder given all the same.
                    let named = || match f.strip_prefix(canon(&root)) {
                        Ok(rest) => root.join(rest),
                        Err(_) => f.clone(),
                    };
                    wanted.insert(by_canon.get(f).cloned().unwrap_or_else(named));
                }
                plans.insert(i, plan);
            }
        }
    }
    {
        let reads = &pre;
        for op in ops {
            match op {
                Op::AddToFile { file, .. } | Op::AddRequire { file, .. } => {
                    wanted.insert(inside(&root, file)?);
                }
                _ => {
                    let (fi, _) = find_for(reads, op, &root)?;
                    wanted.insert(reads[fi].file.clone());
                }
            }
            if let Op::Move { file, into, .. } = op {
                match (file, into) {
                    (Some(file), _) => {
                        let path = inside(&root, file)?;
                        wanted.insert(by_canon.get(&canon(&path)).cloned().unwrap_or(path));
                    }
                    (None, Some(ty)) => {
                        let (fi, _) = find(reads, ty, &root)?;
                        wanted.insert(reads[fi].file.clone());
                    }
                    (None, None) => {}
                }
            }
        }
    }
    let _locks = lock(&root, &wanted)?;
    let mut reads: Vec<Read> = Vec::new();
    for f in &wanted {
        if f.exists() {
            reads.push(read_file(f)?);
        } else {
            reads.push(Read {
                file: f.clone(),
                text: String::new(),
                defs: Vec::new(),
                by_layout: false,
            });
        }
    }
    // The files a plan was made from are still as the checker read them.
    for plan in plans.values() {
        for (f, text) in &plan.texts {
            if !reads
                .iter()
                .any(|r| canon(&r.file) == *f && r.text == *text)
            {
                return Err(format!(
                    "{} changed while the references were being found; nothing was written, try again",
                    rel(f, &canon(&root))
                ));
            }
        }
    }
    // Every key found and every hash as expected, or nothing is written.
    let mut stale = Vec::new();
    let mut missing = Vec::new();
    let mut at: Vec<Option<(usize, usize)>> = Vec::new();
    for op in ops {
        let Some(key) = op.key() else {
            at.push(None);
            continue;
        };
        match find_for(&reads, op, &root) {
            Ok((fi, di)) => {
                let r = &reads[fi];
                let f = &r.defs[di];
                let now = edit_hash(&r.text[f.start..f.end]);
                if let Some(want) = op.expect()
                    && want != now
                {
                    let mut d = described(r, f, &root);
                    d["expected"] = json!(want);
                    stale.push(d);
                }
                at.push(Some((fi, di)));
            }
            Err(e) => {
                missing.push(json!({"key": key, "error": e}));
                at.push(None);
            }
        }
    }
    if !stale.is_empty() || !missing.is_empty() {
        let mut v = json!({"version": 1, "written": false});
        let n = stale.len();
        v["error"] = json!(if !missing.is_empty() {
            "a definition wasn't found; nothing was written".to_string()
        } else {
            format!(
                "{n} definition{} changed since {} read; nothing was written. `stale` has the current text and hash: make the edit again against it",
                if n == 1 { "" } else { "s" },
                if n == 1 { "it was" } else { "they were" }
            )
        });
        if !stale.is_empty() {
            v["stale"] = json!(stale);
        }
        if !missing.is_empty() {
            v["missing"] = json!(missing);
        }
        return Ok(Answer {
            json: v,
            failed: true,
        });
    }
    // Where each replace_in's text is in its definition, and what the
    // definition becomes with all of the batch's.
    let mut found_at: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut unmatched = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        let (Op::ReplaceIn { old, all, .. }, Some((fi, di))) = (op, at[i]) else {
            continue;
        };
        if old.is_empty() {
            return Err(format!("edit {}: `old` is empty", i + 1));
        }
        let r = &reads[fi];
        let f = &r.defs[di];
        let hits: Vec<usize> = r.text[f.start..f.end]
            .match_indices(old.as_str())
            .map(|(n, _)| f.start + n)
            .collect();
        if hits.is_empty() || (hits.len() > 1 && !all) {
            let mut d = described(r, f, &root);
            d["edit"] = json!(i + 1);
            d["old"] = json!(old);
            d["found"] = json!(hits.len());
            if !hits.is_empty() {
                let lines: BTreeSet<usize> = hits.iter().map(|&h| line_of(&r.text, h)).collect();
                d["found_on_lines"] = json!(lines);
            }
            unmatched.push(d);
            continue;
        }
        found_at.insert(i, hits);
    }
    if !unmatched.is_empty() {
        let d = &unmatched[0];
        let key = d["key"].as_str().unwrap_or("");
        let error = if d["found"] == json!(0) {
            format!(
                "edit {}: the old text isn't in `{key}`; nothing was written. `unmatched` has the definition's current text",
                d["edit"]
            )
        } else {
            format!(
                "edit {}: the old text is in `{key}` {} times; nothing was written. Give more of the text around it, or `all` to replace each",
                d["edit"], d["found"]
            )
        };
        return Ok(Answer {
            json: json!({"version": 1, "written": false, "error": error, "unmatched": unmatched}),
            failed: true,
        });
    }
    let mut changed_in: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
    for i in found_at.keys() {
        if let Some(d) = at[*i] {
            changed_in.entry(d).or_default().push(*i);
        }
    }
    for (&(fi, di), list) in &changed_in {
        let r = &reads[fi];
        let f = &r.defs[di];
        // Code being typed needn't parse before or after.
        if f.draft {
            continue;
        }
        let mut subs: Vec<(usize, usize, &str)> = Vec::new();
        for i in list {
            if let Op::ReplaceIn { old, new, .. } = &ops[*i] {
                subs.extend(
                    found_at[i]
                        .iter()
                        .map(|&h| (h, h + old.len(), new.as_str())),
                );
            }
        }
        subs.sort();
        let mut text = String::new();
        let mut cursor = f.start;
        for (a, b, with) in subs {
            if a < cursor {
                return Err(format!(
                    "two replace_in edits overlap in `{}`; nothing was written",
                    f.key
                ));
            }
            text.push_str(&r.text[cursor..a]);
            text.push_str(with);
            cursor = b;
        }
        text.push_str(&r.text[cursor..f.end]);
        let p = rain_syntax::parse(FileId(0), &text);
        let e = if !p.complete {
            p.errors
                .first()
                .map_or_else(|| "a syntax error".to_string(), |d| d.message.clone())
        } else if p.file.items.len() != 1 {
            format!(
                "it would be {} definitions, not one: use add_after or remove for that",
                p.file.items.len()
            )
        } else {
            continue;
        };
        return Err(format!(
            "edit {}: `{}` wouldn't parse with the new text ({e}); nothing was written",
            list[0] + 1,
            f.key
        ));
    }
    // The new texts, each parsed on its own.
    let mut texts: Vec<Option<String>> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        texts.push(match op.text() {
            Some(t) => Some(prepared(op, t).map_err(|e| format!("edit {}: {e}", i + 1))?),
            None => None,
        });
    }
    // Splices per file.
    let mut splices: BTreeMap<usize, Vec<Splice>> = BTreeMap::new();
    // Each move's file it left and file it went to.
    let mut moves: Vec<(String, String)> = Vec::new();
    // add_require edits whose file has the require already.
    let mut has_it: BTreeSet<usize> = BTreeSet::new();
    for (i, op) in ops.iter().enumerate() {
        if let Op::Move { file, into, .. } = op {
            let (sfi, sdi) = at[i].ok_or_else(|| format!("edit {}: nothing to move", i + 1))?;
            let (sp, moved) = move_splices(MoveFrom {
                reads: &reads,
                sfi,
                sdi,
                file: file.as_deref(),
                into: into.as_deref(),
                plan: plans.get(&i),
                qualify: qualify.contains_key(&i),
                root: &root,
                op: i,
            })
            .map_err(|e| format!("edit {}: {e}", i + 1))?;
            let dest = sp
                .iter()
                .find(|(_, s)| s.mark.is_some())
                .map_or(sfi, |(fi, _)| *fi);
            moves.push((rel(&reads[sfi].file, &root), rel(&reads[dest].file, &root)));
            for (fi, s) in sp {
                splices.entry(fi).or_default().push(s);
            }
            let _ = moved;
            continue;
        }
        if let Some(plan) = plans.get(&i) {
            for (f, a, b, with) in &plan.edits {
                let Some(fi) = reads.iter().position(|r| canon(&r.file) == *f) else {
                    return Err(format!("edit {}: {} wasn't read", i + 1, f.display()));
                };
                splices.entry(fi).or_default().push(Splice {
                    start: *a,
                    end: *b,
                    with: with.clone(),
                    mark: None,
                    op: i,
                });
            }
            continue;
        }
        if let (Op::ReplaceIn { old, new, .. }, Some((fi, _))) = (op, at[i]) {
            for &h in &found_at[&i] {
                splices.entry(fi).or_default().push(Splice {
                    start: h,
                    end: h + old.len(),
                    with: new.clone(),
                    mark: None,
                    op: i,
                });
            }
            continue;
        }
        let new = texts[i].as_deref().unwrap_or("");
        let (fi, sp) = match (op, at[i]) {
            (Op::AddToFile { file, .. }, _) => {
                let path = inside(&root, file)?;
                let fi = reads.iter().position(|r| r.file == path).unwrap_or(0);
                let t = &reads[fi].text;
                let end = t.trim_end().len();
                let lead = if end == 0 { "" } else { "\n\n" };
                let with = format!("{lead}{new}\n");
                (
                    fi,
                    Splice {
                        start: end,
                        end: t.len(),
                        mark: Some(lead.len()),
                        with,
                        op: i,
                    },
                )
            }
            (Op::AddRequire { file, require }, _) => {
                let path = inside(&root, file)?;
                let fi = reads.iter().position(|r| r.file == path).unwrap_or(0);
                if reads[fi].text.is_empty() && !path.exists() {
                    return Err(format!("edit {}: there's no file `{file}`", i + 1));
                }
                match require_splice(&reads[fi].text, require) {
                    Some((at, with)) => (
                        fi,
                        Splice {
                            start: at,
                            end: at,
                            with,
                            mark: None,
                            op: i,
                        },
                    ),
                    None => {
                        has_it.insert(i);
                        continue;
                    }
                }
            }
            (_, Some((fi, di))) => {
                let r = &reads[fi];
                let f = &r.defs[di];
                let t = &r.text;
                let sp = match op {
                    Op::Replace { .. } => Splice {
                        start: f.start,
                        end: f.end,
                        with: indented(new, &f.indent, false),
                        mark: Some(0),
                        op: i,
                    },
                    Op::Remove { .. } => {
                        let ls = line_start(t, f.start);
                        let mut end = f.end;
                        if t[end..].starts_with('\n') {
                            end += 1;
                        }
                        // One blank line between what was above and below.
                        if t[..ls].ends_with("\n\n") && t[end..].starts_with('\n') {
                            end += 1;
                        }
                        Splice {
                            start: ls,
                            end,
                            with: String::new(),
                            mark: None,
                            op: i,
                        }
                    }
                    Op::AddAfter { .. } => Splice {
                        start: f.end,
                        end: f.end,
                        with: format!("\n\n{}", indented(new, &f.indent, true)),
                        mark: Some(2 + f.indent.len()),
                        op: i,
                    },
                    Op::AddIn { .. } => {
                        let is_type = matches!(f.kind, "struct" | "class" | "module" | "enum");
                        let close = f.end.saturating_sub(3);
                        let ls = line_start(t, close);
                        if !is_type
                            || !t[f.start..f.end].ends_with("end")
                            || !t[ls..close].trim().is_empty()
                            || ls <= f.def_start
                        {
                            return Err(format!(
                                "edit {}: `{}` isn't a type whose `end` is on a line of its own",
                                i + 1,
                                f.key
                            ));
                        }
                        let inner = format!("{}  ", f.indent);
                        let header_end = t[f.def_start..]
                            .find('\n')
                            .map_or(t.len(), |n| f.def_start + n + 1);
                        let empty = t[header_end.min(ls)..ls].trim().is_empty();
                        let lead = if empty { "" } else { "\n" };
                        Splice {
                            start: ls,
                            end: ls,
                            with: format!("{lead}{}\n", indented(new, &inner, true)),
                            mark: Some(lead.len() + inner.len()),
                            op: i,
                        }
                    }
                    Op::AddToFile { .. }
                    | Op::AddRequire { .. }
                    | Op::ReplaceIn { .. }
                    | Op::Rename { .. }
                    | Op::Signature { .. }
                    | Op::Move { .. } => unreachable!(),
                };
                (fi, sp)
            }
            (_, None) => return Err(format!("edit {}: nothing to edit", i + 1)),
        };
        splices.entry(fi).or_default().push(sp);
    }
    // Apply each file's splices in order; overlapping ones are refused.
    struct Out {
        fi: usize,
        text: String,
        /// (op, where its new definition starts in `text`).
        marks: Vec<(usize, usize)>,
    }
    let mut outs: Vec<Out> = Vec::new();
    for (fi, mut list) in splices {
        list.sort_by_key(|s| (s.start, s.end, s.op));
        let old = &reads[fi].text;
        let mut text = String::new();
        let mut cursor = 0;
        let mut marks = Vec::new();
        // The definitions replace_in changes, and how far what's before
        // each has moved it.
        let inner: Vec<(usize, &Vec<usize>)> = changed_in
            .iter()
            .filter(|((f, _), _)| *f == fi)
            .map(|((_, d), ops)| (reads[fi].defs[*d].start, ops))
            .collect();
        let mut inner = inner.into_iter().peekable();
        for s in &list {
            while let Some((start, of)) = inner.next_if(|(start, _)| *start <= s.start) {
                if start < cursor {
                    return Err(format!(
                        "edit {} overlaps another edit in {}; nothing was written",
                        of[0] + 1,
                        rel(&reads[fi].file, &root)
                    ));
                }
                marks.extend(of.iter().map(|&op| (op, text.len() + start - cursor)));
            }
            if s.start < cursor {
                return Err(format!(
                    "edit {} overlaps another edit in {}; nothing was written",
                    s.op + 1,
                    rel(&reads[fi].file, &root)
                ));
            }
            text.push_str(&old[cursor..s.start]);
            // Where two edits meet (a removal, then an addition at the same
            // place), one blank line between, not two.
            let mut with = s.with.as_str();
            let mut cut = 0;
            // A replace_in's text goes in exactly as it was given.
            let exact = matches!(ops[s.op], Op::ReplaceIn { .. });
            while !exact && with.starts_with('\n') && text.ends_with("\n\n") {
                with = &with[1..];
                cut += 1;
            }
            if let Some(m) = s.mark {
                marks.push((s.op, text.len() + m - cut));
            }
            text.push_str(with);
            cursor = s.end;
        }
        text.push_str(&old[cursor..]);
        // A file that parsed still parses (the pieces each did, but not
        // necessarily where they went).
        if !reads[fi].by_layout && !reads[fi].text.is_empty() {
            let p = rain_syntax::parse(FileId(0), &text);
            if !p.complete {
                let e = p
                    .errors
                    .first()
                    .map_or_else(String::new, |d| d.message.clone());
                return Err(format!(
                    "{} wouldn't parse after the edits ({e}); nothing was written",
                    rel(&reads[fi].file, &root)
                ));
            }
        }
        // A replace_in's text goes in as it was given; a file that was
        // formatted before stays so.
        if changed_in.keys().any(|(f, _)| *f == fi)
            && rain_syntax::fmt::format_source(FileId(0), old).is_ok_and(|f| f == *old)
            && let Ok(formatted) = rain_syntax::fmt::format_source(FileId(0), &text)
            && formatted != text
        {
            let starts = |t: &str| -> Vec<usize> {
                merge::definitions(t)
                    .map(|(d, _)| d.iter().map(|d| d.start).collect())
                    .unwrap_or_default()
            };
            let (was, now) = (starts(&text), starts(&formatted));
            if was.len() == now.len() {
                for m in &mut marks {
                    if let Some(k) = was.iter().position(|&s| s >= m.1) {
                        m.1 = now[k];
                    }
                }
                text = formatted;
            }
        }
        outs.push(Out { fi, text, marks });
    }
    // Callers of the functions replaced or removed, from the index as the
    // last check left it (before the edit, so a signature change that
    // breaks them still lists them). None when there's no index yet.
    let check_at = checkable(&o.path, &root);
    let mut callers = serde_json::Map::new();
    for (i, op) in ops.iter().enumerate() {
        let Some((fi, di)) = at[i] else { continue };
        let f = &reads[fi].defs[di];
        if !matches!(f.kind, "def" | "method" | "class_method")
            || !matches!(
                op,
                Op::Replace { .. } | Op::ReplaceIn { .. } | Op::Remove { .. }
            )
        {
            continue;
        }
        let r = index_query::dependents(
            check_at.as_deref().unwrap_or(&root),
            &f.key,
            index_query::Edges::Calls,
            false,
            true,
            true,
        );
        if let Ok(out) = r
            && let Ok(j) = serde_json::from_str::<Value>(&out)
        {
            callers.insert(f.key.clone(), j["dependents"].clone());
        }
    }
    // Write them all.
    for out in &outs {
        write_whole(&reads[out.fi].file, &out.text)?;
    }
    // What each edit made.
    let mut edits: Vec<Value> = ops
        .iter()
        .map(|op| json!({"op": op.name(), "key": op.key()}))
        .collect();
    for out in &outs {
        let (defs, _) = merge::definitions(&out.text).unwrap_or_default();
        let file = rel(&reads[out.fi].file, &root);
        for &(op, mark) in &out.marks {
            let e = &mut edits[op];
            e["file"] = json!(file);
            // Exactly there; a replace_in may have taken the lines the
            // definition started with, so the next one.
            let exact = !matches!(ops[op], Op::ReplaceIn { .. });
            let Some(f) = defs
                .iter()
                .filter(|d| d.start == mark || (!exact && d.start > mark))
                .min_by_key(|d| d.start)
            else {
                continue;
            };
            e["new_key"] = json!(f.key);
            e["hash"] = json!(edit_hash(&out.text[f.start..f.end]));
            e["line"] = json!(line_of(&out.text, f.start));
            e["end_line"] = json!(line_of(&out.text, f.end));
            // Its contract, which callers must keep (SPEC §3, "Contracts").
            let now = clauses_in(&out.text[f.def_start..f.end]);
            if let Some(c) = now.as_ref().filter(|c| !c.is_empty()) {
                e["contracts"] = json!(c);
            }
            if let (Op::Replace { .. } | Op::ReplaceIn { .. }, Some((ofi, odi))) =
                (&ops[op], at[op])
            {
                let old = &reads[ofi].defs[odi];
                let before = clauses_in(&reads[ofi].text[old.def_start..old.end]);
                let contract = before != now;
                e["signature_changed"] = json!(old.sig_hash != f.sig_hash || old.key != f.key);
                e["contract_changed"] = json!(contract);
                // Clause lines are the definition's own: a change to them
                // alone isn't a body change.
                e["body_changed"] = json!(
                    old.body_hash != f.body_hash
                        && !(contract && {
                            let strip = |t: &str| {
                                t.lines()
                                    .filter(|l| {
                                        let w = l.trim_start();
                                        let w = w.strip_prefix("dev ").unwrap_or(w);
                                        !(w.starts_with("expects ")
                                            || w.starts_with("ensures ")
                                            || w.starts_with("invariant "))
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            };
                            strip(&reads[ofi].text[old.def_start..old.end])
                                == strip(&out.text[f.def_start..f.end])
                        })
                );
            }
        }
    }
    for (i, op) in ops.iter().enumerate() {
        if let (Op::Remove { .. }, Some((fi, _))) = (op, at[i]) {
            edits[i]["file"] = json!(rel(&reads[fi].file, &root));
        }
        if let (Op::Move { .. }, Some((fi, _))) = (op, at[i]) {
            edits[i]["from_file"] = json!(rel(&reads[fi].file, &root));
            if let Some(plan) = plans.get(&i) {
                edits[i]["references"] = json!(plan.references);
                edits[i]["not_updated"] = json!(plan.left);
            }
        } else if let (Some(plan), Some((fi, _))) = (plans.get(&i), at[i]) {
            let file = &reads[fi].file;
            let e = &mut edits[i];
            e["file"] = json!(rel(file, &root));
            e["new_key"] = json!(plan.new_key);
            let text = outs
                .iter()
                .find(|o| o.fi == fi)
                .map_or(reads[fi].text.as_str(), |o| o.text.as_str());
            if let Ok((defs, _)) = merge::definitions(text)
                && let Some(f) = defs.iter().find(|d| d.key == plan.new_key)
            {
                e["hash"] = json!(edit_hash(&text[f.start..f.end]));
                e["line"] = json!(line_of(text, f.start));
                e["end_line"] = json!(line_of(text, f.end));
            }
            e["signature_changed"] = json!(true);
            e["references"] = json!(plan.references);
            e["files"] = json!(plan.texts.len());
            if !plan.also.is_empty() {
                e["also_renamed"] = json!(plan.also);
            }
            e["not_updated"] = json!(plan.left);
            if !plan.removed.is_empty() {
                e["removed"] = json!(plan.removed);
            }
        }
        if let Op::AddRequire { file, require } = op {
            edits[i]["file"] = json!(rel(&inside(&root, file)?, &root));
            edits[i]["require"] = json!(require);
            edits[i]["unchanged"] = json!(has_it.contains(&i));
        }
    }
    let written: Vec<String> = outs.iter().map(|o| rel(&reads[o.fi].file, &root)).collect();
    let mut v = json!({"version": 1, "written": written, "edits": edits});
    let mut failed = false;
    if !moves.is_empty() {
        match tidy_requires(&root, &moves) {
            Ok((added, removed)) => {
                v["requires"] = json!({"added": added, "removed": removed});
            }
            Err(e) => v["requires_error"] = json!(e),
        }
    }
    if o.check {
        let made: Vec<PathBuf> = outs.iter().map(|o| reads[o.fi].file.clone()).collect();
        let at = match &check_at {
            Ok(at) => at,
            Err(why) => {
                v["check"] = json!({"not_checked": written, "why": why});
                if !callers.is_empty() {
                    v["callers"] = Value::Object(callers);
                }
                return Ok(Answer { json: v, failed });
            }
        };
        if o.fix {
            // As `rain fix` does: apply, check again, up to ten rounds.
            match crate::fix::fix_loop(at, false, crate::fix::Accept::Auto, 10) {
                Ok((_, applied)) if !applied.is_empty() => {
                    v["fixed"] = json!(
                        applied
                            .iter()
                            .map(|a| json!({"code": a.code, "fix": a.message, "file": rel_name(&a.file, &root), "line": a.line}))
                            .collect::<Vec<_>>()
                    );
                    refresh(&mut v, &root);
                }
                Ok(_) => {}
                Err(e) => v["fix_error"] = json!(e),
            }
        }
        let (diags, errors, warnings, fixes, unread) = check(at, &root, &made);
        failed = errors > 0;
        // A rename changes no meaning, so the warnings are the ones there
        // before: counted, not listed (nor their fixes), since a big drop
        // has many.
        let only_renames = ops.iter().all(|op| matches!(op, Op::Rename { .. }));
        let (diags, fixes) = if only_renames && !o.fix {
            let errors: Vec<Value> = diags
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["severity"] == json!("error"))
                .cloned()
                .collect();
            let fixes = fixes.filter(|_| !errors.is_empty());
            (json!(errors), fixes)
        } else {
            (diags, fixes)
        };
        v["check"] = json!({"errors": errors, "warnings": warnings, "diagnostics": diags});
        if !unread.is_empty() {
            v["check"]["not_checked"] = json!(unread);
            v["check"]["why"] = json!(
                "`rain check` doesn't read them: nothing the drop starts from requires them (`rain test` checks the files in test/)"
            );
        }
        if let Some(f) = fixes {
            v["fixes"] = f;
        }
    }
    if !callers.is_empty() {
        v["callers"] = Value::Object(callers);
    }
    Ok(Answer { json: v, failed })
}

/// What [`move_splices`] works from.
struct MoveFrom<'a> {
    reads: &'a [Read],
    /// The definition: its file and index there.
    sfi: usize,
    sdi: usize,
    file: Option<&'a str>,
    into: Option<&'a str>,
    /// Its calls qualified (a free function becoming a class method).
    plan: Option<&'a refactor::Plan>,
    qualify: bool,
    root: &'a Path,
    op: usize,
}

/// The splices of a move: its removal, its text where it goes (marked, for
/// its new key), and the plan's call edits outside it (those inside it are
/// made in the moved text). Also the moved text.
fn move_splices(m: MoveFrom) -> Result<(Vec<(usize, Splice)>, String), String> {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let r = &m.reads[m.sfi];
    let f = &r.defs[m.sdi];
    let t = &r.text;
    let mut out = Vec::new();
    // The plan's edits: inside the definition, made in its text.
    let mut inner: Vec<(usize, usize, String)> = Vec::new();
    if let Some(plan) = m.plan {
        for (p, a, b, with) in &plan.edits {
            let fi = m
                .reads
                .iter()
                .position(|x| canon(&x.file) == *p)
                .ok_or_else(|| format!("{} wasn't read", p.display()))?;
            if fi == m.sfi && *a >= f.start && *b <= f.end {
                inner.push((a - f.start, b - f.start, with.clone()));
            } else {
                out.push((
                    fi,
                    Splice {
                        start: *a,
                        end: *b,
                        with: with.clone(),
                        mark: None,
                        op: m.op,
                    },
                ));
            }
        }
    }
    let mut moved = t[f.start..f.end].to_string();
    if m.qualify {
        // `def name` becomes `def self.name`.
        let at = f.def_start - f.start;
        let k = moved[at..]
            .find("def ")
            .map(|k| at + k + 4)
            .ok_or("its `def` isn't where it was found")?;
        inner.push((k, k, "self.".to_string()));
    }
    inner.sort_by_key(|(a, b, _)| std::cmp::Reverse((*a, *b)));
    for (a, b, with) in inner {
        moved.replace_range(a..b, &with);
    }
    // Its lines at the indentation of where it goes.
    let moved: Vec<&str> = moved
        .lines()
        .enumerate()
        .map(|(k, l)| {
            if k == 0 {
                l
            } else {
                l.strip_prefix(f.indent.as_str()).unwrap_or(l)
            }
        })
        .collect();
    let new = prepared(
        &Op::AddToFile {
            file: String::new(),
            text: String::new(),
        },
        &moved.join("\n"),
    )?;
    // Where it was: removed, as `remove` does.
    let ls = line_start(t, f.start);
    let mut end = f.end;
    if t[end..].starts_with('\n') {
        end += 1;
    }
    if t[..ls].ends_with("\n\n") && t[end..].starts_with('\n') {
        end += 1;
    }
    out.push((
        m.sfi,
        Splice {
            start: ls,
            end,
            with: String::new(),
            mark: None,
            op: m.op,
        },
    ));
    // Where it goes.
    let dest = match m.file {
        Some(file) => {
            let path = canon(&inside(m.root, file)?);
            m.reads
                .iter()
                .position(|x| canon(&x.file) == path)
                .ok_or_else(|| format!("{file} wasn't read"))?
        }
        None => m.sfi,
    };
    let owner = |key: &str| -> Option<String> {
        let head = key.split('/').next().unwrap_or(key);
        head.rsplit_once(['#', '.']).map(|(o, _)| o.to_string())
    };
    match m.into {
        None => {
            if f.parent.is_some() {
                return Err(format!(
                    "`{}` is inside a type: give `into` (the type, declared again in the file it goes to)",
                    f.key
                ));
            }
            let d = &m.reads[dest].text;
            let end = if dest == m.sfi {
                d.len()
            } else {
                d.trim_end().len()
            };
            let (start, lead) = if dest == m.sfi {
                (d.len(), if d.trim_end().is_empty() { "" } else { "\n" })
            } else {
                (end, if end == 0 { "" } else { "\n\n" })
            };
            out.push((
                dest,
                Splice {
                    start,
                    end: d.len(),
                    with: format!("{lead}{new}\n"),
                    mark: Some(lead.len()),
                    op: m.op,
                },
            ));
        }
        Some(ty) => {
            let ty = local_key(ty);
            if !m.qualify && owner(&f.key).as_deref() != Some(ty) {
                return Err(format!(
                    "`{}` belongs to {}: it can move only into its own type (a free function can move into any type, as its class method)",
                    f.key,
                    owner(&f.key).map_or("no type".to_string(), |o| format!("`{o}`"))
                ));
            }
            let dr = &m.reads[dest];
            let ti = dr
                .defs
                .iter()
                .position(|d| {
                    d.key == ty
                        && d.parent.is_none()
                        && matches!(d.kind, "struct" | "class" | "module" | "enum")
                })
                .ok_or_else(|| {
                    format!(
                        "no type `{ty}` declared at the top of {}",
                        rel(&dr.file, m.root)
                    )
                })?;
            let td = &dr.defs[ti];
            let d = &dr.text;
            let close = td.end.saturating_sub(3);
            let ls = line_start(d, close);
            if !d[td.start..td.end].ends_with("end")
                || !d[ls..close].trim().is_empty()
                || ls <= td.def_start
            {
                return Err(format!(
                    "`{ty}` isn't a type whose `end` is on a line of its own"
                ));
            }
            let inner = format!("{}  ", td.indent);
            let header_end = d[td.def_start..]
                .find('\n')
                .map_or(d.len(), |n| td.def_start + n + 1);
            let empty = d[header_end.min(ls)..ls].trim().is_empty();
            let lead = if empty { "" } else { "\n" };
            out.push((
                dest,
                Splice {
                    start: ls,
                    end: ls,
                    with: format!("{lead}{}\n", indented(&new, &inner, true)),
                    mark: Some(lead.len() + inner.len()),
                    op: m.op,
                },
            ));
        }
    }
    Ok((out, new))
}

/// After a move: adds the `require` lines files now need (the checker's
/// own E0216 fixes) and removes the ones left unused in the files moved
/// from and in files that required them (a require is used when a
/// definition of the file names something defined in the file it
/// requires, by the definition index the check leaves). What it added and
/// removed, `{file, require}` each.
fn tidy_requires(
    root: &Path,
    moves: &[(String, String)],
) -> Result<(Vec<Value>, Vec<Value>), String> {
    let moved_from: BTreeSet<String> = moves.iter().map(|(a, _)| a.clone()).collect();
    // A file nobody requires isn't loaded, so the checker can't say it's
    // missing: the file left, and each file that required it, require
    // where it went (the ones not needed go again below).
    let mut tried: Vec<Value> = Vec::new();
    for (from, to) in moves {
        if from == to {
            continue;
        }
        let mut files: BTreeSet<String> = BTreeSet::from([from.clone()]);
        let mut src = Vec::new();
        for dir in ["src", "test"] {
            rn_files(&root.join(dir), &mut src);
        }
        let base = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        for f in &src {
            let r = rel(
                &std::fs::canonicalize(f).unwrap_or_else(|_| f.clone()),
                &base,
            );
            let text = std::fs::read_to_string(f).unwrap_or_default();
            if refactor::require_lines(&text)
                .iter()
                .any(|(_, _, q)| refactor::required_file(&r, q).as_deref() == Some(from.as_str()))
            {
                files.insert(r);
            }
        }
        for f in files {
            let Some(req) = relative_require(&f, to) else {
                continue;
            };
            let path = root.join(&f);
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if let Some((at, with)) = require_splice(&text, &req) {
                let mut t = text;
                t.insert_str(at, &with);
                write_whole(&path, &t)?;
                tried.push(json!({"file": f, "require": req}));
            }
        }
    }
    let mut added = tried.clone();
    added.extend(add_missing_requires(root)?);
    // The index as a check now leaves it.
    let _ = check(root, root, &[]);
    let defs = index_query::indexed(root)?;
    let mut files_of: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for d in &defs {
        let key = d.key.split('~').next().unwrap_or(&d.key).to_string();
        files_of.entry(key).or_default().insert(d.file.as_str());
    }
    // What each file's definitions use: files, and other drops.
    let mut uses: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for d in &defs {
        let u = uses.entry(d.file.as_str()).or_default();
        for x in &d.deps {
            for f in files_of
                .get(&format!("{}|{}", x.drop, x.name))
                .into_iter()
                .flatten()
            {
                u.insert(f.to_string());
            }
            u.insert(format!("drop:{}", x.drop));
        }
    }
    let mut removed = Vec::new();
    let candidates: BTreeSet<&str> = uses.keys().copied().collect();
    for file in candidates {
        let path = root.join(file);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut cut: Vec<(usize, usize, String)> = Vec::new();
        for (a, b, req) in refactor::require_lines(&text) {
            let used = &uses[file];
            let ours = tried.contains(&json!({"file": file, "require": req}));
            let gone = match refactor::required_file(file, &req) {
                // Only requires of a file a definition left, in it, or
                // added above.
                Some(target) => {
                    (moved_from.contains(file) || moved_from.contains(&target) || ours)
                        && target != file
                        && !used.contains(&target)
                }
                // A drop's, in a file a definition left.
                None => moved_from.contains(file) && !used.contains(&format!("drop:{req}")),
            };
            if gone {
                cut.push((a, b, req));
            }
        }
        if cut.is_empty() {
            continue;
        }
        let mut t = text.clone();
        for (a, b, req) in cut.iter().rev() {
            t.replace_range(*a..*b, "");
            removed.push(json!({"file": file, "require": req}));
        }
        // No blank line left at the top.
        let t = if text.starts_with("require ") {
            t.trim_start_matches('\n').to_string()
        } else {
            t
        };
        write_whole(&path, &t)?;
    }
    // Added above and gone again: neither.
    removed.retain(|r| {
        let ours = tried.contains(r);
        if ours {
            added.retain(|a| a != r);
        }
        !ours
    });
    // One removed that was needed after all comes back.
    for back in add_missing_requires(root)? {
        if let Some(k) = removed.iter().position(|r| *r == back) {
            removed.remove(k);
        } else {
            added.push(back);
        }
    }
    Ok((added, removed))
}

/// How file `from` requires file `to` (both relative to the drop's
/// folder): `./cart`, `../src/cart`.
fn relative_require(from: &str, to: &str) -> Option<String> {
    let to = to.strip_suffix(".rn")?;
    let mut a: Vec<&str> = from.split('/').collect();
    a.pop();
    let b: Vec<&str> = to.split('/').collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let ups = a.len() - common;
    let rest = b[common..].join("/");
    Some(if ups == 0 {
        format!("./{rest}")
    } else {
        format!("{}{rest}", "../".repeat(ups))
    })
}

/// Adds the `require` lines the checker says files of the drop miss
/// (E0216), as `add_require` places them, checking again until none are
/// missing (five rounds at most): `{file, require}` each.
fn add_missing_requires(root: &Path) -> Result<Vec<Value>, String> {
    let base = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut added = Vec::new();
    for _ in 0..5 {
        let project = crate::fix::check(root, false);
        let mut want: BTreeSet<(PathBuf, String)> = BTreeSet::new();
        for d in &project.diagnostics {
            let Some(fix) = &d.fix else { continue };
            if d.code.id != "E0216" {
                continue;
            }
            for e in &fix.edits {
                let name = &project.map.file(e.span.file).name;
                if let (Some(req), Ok(real)) =
                    (require_of(&e.replacement), std::fs::canonicalize(name))
                    && real.starts_with(&base)
                {
                    want.insert((real, req));
                }
            }
        }
        if want.is_empty() {
            break;
        }
        for (file, req) in want {
            let text = std::fs::read_to_string(&file)
                .map_err(|e| format!("can't read {}: {e}", file.display()))?;
            if let Some((at, with)) = require_splice(&text, &req) {
                let mut t = text;
                t.insert_str(at, &with);
                write_whole(&file, &t)?;
                added.push(json!({"file": rel(&file, &base), "require": req}));
            }
        }
    }
    Ok(added)
}

/// After `--fix` changed files: each edit's definition as it is now (its
/// hash and lines), so the answer's hashes are the next edit's `expect`.
fn refresh(v: &mut Value, root: &Path) {
    let Some(edits) = v["edits"].as_array_mut() else {
        return;
    };
    for e in edits {
        let (Some(key), Some(file)) = (e["new_key"].as_str(), e["file"].as_str()) else {
            continue;
        };
        let Ok(r) = read_file(&root.join(file)) else {
            continue;
        };
        let Ok((_, di)) = find(std::slice::from_ref(&r), key, root) else {
            continue;
        };
        let f = &r.defs[di];
        e["hash"] = json!(edit_hash(&r.text[f.start..f.end]));
        e["line"] = json!(line_of(&r.text, f.start));
        e["end_line"] = json!(line_of(&r.text, f.end));
    }
}

/// Where `require "X"` goes in a file, and the text to add there: after
/// the file's last top-level `require`, else at its top (with a blank line
/// after it). `None` when the file requires X already.
fn require_splice(text: &str, req: &str) -> Option<(usize, String)> {
    let line = format!("require \"{req}\"");
    let mut after = None;
    let mut at = 0;
    for l in text.split_inclusive('\n') {
        let t = l.trim_end();
        if t == line {
            return None;
        }
        if t.starts_with("require \"") {
            after = Some(at + l.len());
        }
        at += l.len();
    }
    Some(match after {
        Some(a) if text[..a].ends_with('\n') => (a, format!("{line}\n")),
        Some(a) => (a, format!("\n{line}")),
        None if text.trim().is_empty() => (0, format!("{line}\n")),
        None => (0, format!("{line}\n\n")),
    })
}

/// Checks the drop as `rain check` does (with its cache and index): its
/// diagnostics as `rain check --format=json` gives them, the counts, and
/// the fixes it offers as edits ([`fix_edits`]).
fn check(
    at: &Path,
    root: &Path,
    made: &[PathBuf],
) -> (Value, usize, usize, Option<Value>, Vec<String>) {
    let mut project = drop::load_with_interfaces(at);
    crate::check_with_cache(&mut project, at);
    crate::mark_root_causes(&mut project.diagnostics);
    let errors = render::count(&project.diagnostics, Severity::Error);
    let warnings = render::count(&project.diagnostics, Severity::Warning);
    let j: Value = serde_json::from_str(&render::json(&project.map, &project.diagnostics))
        .unwrap_or(Value::Null);
    let diags = j.get("diagnostics").cloned().unwrap_or(j);
    let fixes = fix_edits(&project, root);
    let read: BTreeSet<PathBuf> = project
        .drops
        .iter()
        .flat_map(|d| &d.files)
        .filter_map(|f| std::fs::canonicalize(&f.path).ok())
        .collect();
    let unread = made
        .iter()
        // A template is checked with the file that reads it.
        .filter(|f| f.extension().is_some_and(|e| e == "rn"))
        .filter(|f| std::fs::canonicalize(f).is_ok_and(|f| !read.contains(&f)))
        .map(|f| rel(f, root))
        .collect();
    (diags, errors, warnings, fixes, unread)
}

// ---------------------------------------------------------------------------
// Fixes in the answer.

/// A file's name in a source map, relative to the drop's folder.
fn rel_name(name: &str, root: &Path) -> String {
    let p = Path::new(name);
    let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let base = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    rel(&abs, &base)
}

/// `require "X"` alone (with its line break): X.
fn require_of(text: &str) -> Option<String> {
    let t = text.trim();
    let rest = t.strip_prefix("require \"")?.strip_suffix('"')?;
    (!rest.is_empty() && !rest.contains('"') && !t.contains('\n')).then(|| rest.to_string())
}

/// Where one edit of a fix goes.
enum Place {
    /// Inside definition `di` of file `fi`: bytes a..b of the file.
    Def(usize, usize, usize, usize, String),
    /// A `require` line added to file `fi`.
    Require(usize, String),
}

/// The automatic fixes a check offers (`rain fix applies this`), as edits
/// `rain edit` takes: one `replace` per definition they change (all of its
/// fixes at once, against its hash now) and an `add_require` per missing
/// require. `from` lists the fixes they come from; `other` the automatic
/// fixes that aren't edits by definition (`rain.yml`, text between
/// definitions), which `rain edit --fix` or `rain fix` apply. `None` when
/// there are none. Fixes that overlap an earlier one wait, as in `rain fix`.
fn fix_edits(project: &drop::Project, root: &Path) -> Option<Value> {
    use rain_diagnostics::Applicability;
    let map = &project.map;
    let base = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut reads: Vec<Read> = Vec::new();
    let mut read_of: BTreeMap<FileId, Option<usize>> = BTreeMap::new();
    let mut taken: BTreeMap<FileId, Vec<(usize, usize)>> = BTreeMap::new();
    let mut places: Vec<Place> = Vec::new();
    let (mut from, mut other) = (Vec::new(), Vec::new());
    for d in &project.diagnostics {
        let Some(fix) = &d.fix else { continue };
        if fix.applicability != Applicability::Auto || fix.edits.is_empty() {
            continue;
        }
        let span = d.span.unwrap_or(fix.edits[0].span);
        let sf = map.file(span.file);
        let entry = json!({
            "code": d.code.id,
            "fix": fix.message,
            "file": rel_name(&sf.name, root),
            "line": sf.line_col(span.start).line,
        });
        // Only the drop's own files, as `rain fix`.
        let editable = fix.edits.iter().all(|e| {
            let n = &map.file(e.span.file).name;
            !n.starts_with("std/")
                && std::fs::canonicalize(n).is_ok_and(|real| real.starts_with(&base))
        });
        if !editable {
            continue;
        }
        let clash = fix.edits.iter().any(|e| {
            let (a, b) = (e.span.start as usize, e.span.end as usize);
            taken
                .get(&e.span.file)
                .is_some_and(|t| t.iter().any(|&(x, y)| a < y.max(x + 1) && x < b.max(a + 1)))
        });
        if clash {
            continue;
        }
        let mut placed = Vec::new();
        for e in &fix.edits {
            let file = map.file(e.span.file);
            let fi = *read_of.entry(e.span.file).or_insert_with(|| {
                if !file.name.ends_with(".rn") {
                    return None;
                }
                let r = read_file(Path::new(&file.name)).ok()?;
                // Changed since the check: its offsets don't hold.
                if r.text != file.text {
                    return None;
                }
                reads.push(r);
                Some(reads.len() - 1)
            });
            let Some(fi) = fi else {
                placed.clear();
                break;
            };
            let (a, b) = (e.span.start as usize, e.span.end as usize);
            let inner = reads[fi]
                .defs
                .iter()
                .enumerate()
                .filter(|(_, f)| {
                    f.start <= a && b <= f.end && !(a == b && (a == f.start || a == f.end))
                })
                .min_by_key(|(_, f)| f.end - f.start);
            match (inner, require_of(&e.replacement)) {
                (Some((di, _)), _) => placed.push(Place::Def(fi, di, a, b, e.replacement.clone())),
                (None, Some(req)) if a == b => placed.push(Place::Require(fi, req)),
                _ => {
                    placed.clear();
                    break;
                }
            }
        }
        if placed.is_empty() {
            other.push(entry);
            continue;
        }
        for e in &fix.edits {
            taken
                .entry(e.span.file)
                .or_default()
                .push((e.span.start as usize, e.span.end as usize));
        }
        places.extend(placed);
        from.push(entry);
    }
    if from.is_empty() && other.is_empty() {
        return None;
    }
    // One replace per definition, with all its fixes.
    // (file, definition) to its fixes' (start, end, replacement).
    type Fixes = Vec<(usize, usize, String)>;
    let mut per_def: BTreeMap<(usize, usize), Fixes> = BTreeMap::new();
    let mut requires: BTreeSet<(usize, String)> = BTreeSet::new();
    for p in places {
        match p {
            Place::Def(fi, di, a, b, r) => per_def.entry((fi, di)).or_default().push((a, b, r)),
            Place::Require(fi, req) => {
                requires.insert((fi, req));
            }
        }
    }
    let mut edits = Vec::new();
    for (fi, req) in &requires {
        edits.push(json!({
            "op": "add_require",
            "file": rel_name(&reads[*fi].file.to_string_lossy(), root),
            "require": req,
        }));
    }
    for ((fi, di), mut list) in per_def {
        let r = &reads[fi];
        let f = &r.defs[di];
        let old = &r.text[f.start..f.end];
        let mut text = old.to_string();
        list.sort_by_key(|(a, b, _)| std::cmp::Reverse((*a, *b)));
        for (a, b, rep) in list {
            text.replace_range(a - f.start..b - f.start, &rep);
        }
        edits.push(json!({
            "op": "replace",
            "key": f.key,
            "expect": edit_hash(old),
            "text": text,
        }));
    }
    let mut v = json!({"edits": edits, "from": from});
    if !other.is_empty() {
        v["other"] = json!(other);
    }
    Some(v)
}

/// The human form of an answer.
pub fn human(v: &Value) -> String {
    let mut out = String::new();
    if let Some(e) = v["error"].as_str() {
        out.push_str(&format!("error: {e}\n"));
    }
    for s in v["stale"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "stale: `{}` at {}:{} is now hash {} (expected {})\n{}\n",
            s["key"].as_str().unwrap_or(""),
            s["file"].as_str().unwrap_or(""),
            s["line"],
            s["hash"].as_str().unwrap_or(""),
            s["expected"].as_str().unwrap_or(""),
            s["text"].as_str().unwrap_or("")
        ));
    }
    for m in v["missing"].as_array().into_iter().flatten() {
        out.push_str(&format!("missing: {}\n", m["error"].as_str().unwrap_or("")));
    }
    for u in v["unmatched"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "`{}` at {}:{}, hash {}:\n{}\n",
            u["key"].as_str().unwrap_or(""),
            u["file"].as_str().unwrap_or(""),
            u["line"],
            u["hash"].as_str().unwrap_or(""),
            u["text"].as_str().unwrap_or("")
        ));
    }
    for e in v["edits"].as_array().into_iter().flatten() {
        let what = e["new_key"].as_str().or(e["key"].as_str()).unwrap_or("");
        let mut notes = Vec::new();
        if e["signature_changed"] == json!(true) {
            notes.push("signature changed");
        } else if e["body_changed"] == json!(true) {
            notes.push("body changed");
        }
        if e["contract_changed"] == json!(true) {
            notes.push("contract changed");
        }
        let refs;
        if let Some(n) = e["references"].as_u64() {
            refs = format!("{n} reference{} updated", if n == 1 { "" } else { "s" });
            notes.push(&refs);
        }
        if e["op"] == json!("rename") {
            let count = |n: &Value, what: &str| {
                let n = n.as_u64().unwrap_or(0);
                format!("{n} {what}{}", if n == 1 { "" } else { "s" })
            };
            out.push_str(&format!(
                "renamed `{}` to `{what}`: {} updated, {} changed\n",
                e["key"].as_str().unwrap_or(""),
                count(&e["references"], "reference"),
                count(&e["files"], "file"),
            ));
            continue;
        }
        out.push_str(&format!(
            "{} `{what}` in {}{}{}\n",
            e["op"].as_str().unwrap_or(""),
            e["file"].as_str().unwrap_or(""),
            e["hash"]
                .as_str()
                .map(|h| format!(", now hash {h}"))
                .unwrap_or_default(),
            if notes.is_empty() {
                String::new()
            } else {
                format!(" ({})", notes.join(", "))
            }
        ));
    }
    for e in v["edits"].as_array().into_iter().flatten() {
        for a in e["also_renamed"].as_array().into_iter().flatten() {
            out.push_str(&format!("  also renamed `{}`\n", a.as_str().unwrap_or("")));
        }
        for l in e["not_updated"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  not updated: {}:{}:{} (in a {})\n",
                l["file"].as_str().unwrap_or(""),
                l["line"],
                l["col"],
                l["in"].as_str().unwrap_or("")
            ));
        }
    }
    if let Some(c) = v["callers"].as_object() {
        for (k, list) in c {
            let n = list.as_array().map_or(0, Vec::len);
            if n > 0 {
                let names: Vec<&str> = list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d["name"].as_str())
                    .collect();
                out.push_str(&format!("callers of `{k}`: {}\n", names.join(", ")));
            }
        }
    }
    for f in v["fixed"].as_array().into_iter().flatten() {
        out.push_str(&format!(
            "fixed: {} {}:{}: {}\n",
            f["code"].as_str().unwrap_or(""),
            f["file"].as_str().unwrap_or(""),
            f["line"],
            f["fix"].as_str().unwrap_or("")
        ));
    }
    if let Some(e) = v["fix_error"].as_str() {
        out.push_str(&format!("fix: {e}\n"));
    }
    if v["check"].is_object() {
        let e = v["check"]["errors"].as_u64().unwrap_or(0);
        let w = v["check"]["warnings"].as_u64().unwrap_or(0);
        if v["check"]["errors"].is_u64() {
            out.push_str(&format!("check: {e} errors, {w} warnings\n"));
        }
        if let Some(files) = v["check"]["not_checked"].as_array() {
            let files: Vec<&str> = files.iter().filter_map(Value::as_str).collect();
            out.push_str(&format!(
                "not checked: {}: {}\n",
                files.join(", "),
                v["check"]["why"].as_str().unwrap_or("")
            ));
        }
        for d in v["check"]["diagnostics"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  {} {}:{}: {}\n",
                d["code"].as_str().unwrap_or(""),
                d["span"]["file"].as_str().unwrap_or(""),
                d["span"]["line"],
                d["message"].as_str().unwrap_or("")
            ));
        }
    }
    if let Some(n) = v["fixes"]["from"]
        .as_array()
        .map(Vec::len)
        .filter(|n| *n > 0)
    {
        out.push_str(&format!(
            "{n} fix{} `rain edit --fix` (or `rain fix`) applies; as edits: `fixes` in --format=json\n",
            if n == 1 { "" } else { "es" }
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CART: &str = "struct Cart\n  getter items : Array(Int32)\n\n  # The sum of the items.\n  def total : Int32\n    sum = 0\n    @items.each { |i| sum += i }\n    sum\n  end\n\n  def size : Int32\n    @items.size\n  end\nend\n\n# Tax on an amount.\ndef tax_for(amount : Int32) : Int32\n  amount // 10\nend\n";

    /// A folder of its own for one test, removed afterwards.
    struct TempDir(PathBuf);

    impl TempDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl std::ops::Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn drop_with(files: &[(&str, &str)]) -> TempDir {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let d = TempDir(std::env::temp_dir().join(format!("rain-edit-{}-{n}", std::process::id())));
        let _ = std::fs::remove_dir_all(d.path());
        std::fs::create_dir_all(d.path()).unwrap();
        std::fs::write(d.path().join("rain.yml"), "name: shop\nedition: \"2026\"\n").unwrap();
        for (p, t) in files {
            let f = d.path().join(p);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        }
        d
    }

    fn opts(d: &TempDir) -> Options {
        Options {
            path: d.path().to_path_buf(),
            check: false,
            fix: false,
        }
    }

    fn shown(d: &TempDir, key: &str) -> Value {
        serde_json::from_str(&show(d.path(), &[key.to_string()], false, true).unwrap()).unwrap()
    }

    fn read(d: &TempDir, f: &str) -> String {
        std::fs::read_to_string(d.path().join(f)).unwrap()
    }

    #[test]
    fn show_gives_the_text_from_the_doc_comment_and_its_hash() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let v = shown(&d, "shop|Cart#total/0");
        assert_eq!(v["key"], "Cart#total/0");
        assert_eq!(v["in"], "Cart");
        assert_eq!(v["line"], 4);
        assert!(
            v["text"]
                .as_str()
                .unwrap()
                .starts_with("# The sum of the items.\n  def total")
        );
        assert_eq!(v["hash"], edit_hash(v["text"].as_str().unwrap()));
        // Without the arity, when only one answers.
        assert_eq!(shown(&d, "Cart#size")["key"], "Cart#size/0");
        assert!(
            show(d.path(), &["Cart#nope/0".to_string()], false, true)
                .unwrap_err()
                .contains("no definition")
        );
    }

    fn show_many(d: &TempDir, keys: &[&str], callers: bool) -> Value {
        let keys: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
        serde_json::from_str(&show(d.path(), &keys, callers, true).unwrap()).unwrap()
    }

    const SHOP: &str = "# Tax on an amount.\ndef tax_for(amount : Int32) : Int32\n  amount // 10\nend\n\ndef total(amount : Int32) : Int32\n  amount + tax_for(amount)\nend\n\ndef unrelated : Int32\n  7\nend\n\ndef main\n  puts total(100)\n  puts tax_for(5)\nend\n";

    #[test]
    fn show_gives_several_definitions_at_once() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let v = show_many(
            &d,
            &["Cart#size", "tax_for/1", "Cart#size/0", "nope"],
            false,
        );
        let defs = v["definitions"].as_array().unwrap();
        // A definition named twice comes once; the missing key is listed.
        assert_eq!(defs.len(), 2, "{v}");
        assert_eq!(defs[0]["key"], "Cart#size/0");
        assert_eq!(defs[1]["key"], "tax_for/1");
        assert_eq!(
            defs[1]["hash"],
            edit_hash(defs[1]["text"].as_str().unwrap())
        );
        assert_eq!(v["missing"][0]["key"], "nope");
        assert!(v.get("callers").is_none());
        // None found is an error.
        let none = ["a/0".to_string(), "b/0".to_string()];
        assert!(show(d.path(), &none, false, true).is_err());
    }

    #[test]
    fn show_with_callers_gives_their_text_and_hash() {
        let d = drop_with(&[("src/shop.rn", SHOP)]);
        // No index yet: the definitions come, with a note.
        let v = show_many(&d, &["tax_for/1"], true);
        assert_eq!(v["definitions"][0]["key"], "tax_for/1");
        assert!(
            v["notes"][0].as_str().unwrap().contains("rain check"),
            "{v}"
        );
        let (_, errors, ..) = check(d.path(), d.path(), &[]);
        assert_eq!(errors, 0);
        let v = show_many(&d, &["tax_for/1", "unrelated/0"], true);
        let callers = v["callers"]["tax_for/1"].as_array().unwrap();
        let keys: Vec<&str> = callers.iter().filter_map(|c| c["key"].as_str()).collect();
        assert_eq!(keys, ["total/1", "main/0"], "{v}");
        let total = &callers[0];
        assert_eq!(total["depth"], 1);
        assert!(
            total["text"]
                .as_str()
                .unwrap()
                .contains("amount + tax_for(amount)")
        );
        // The hash is the one an edit expects.
        assert_eq!(total["hash"], shown(&d, "total/1")["hash"]);
        assert_eq!(v["callers"]["unrelated/0"], json!([]));
        // A caller edited since the check still comes with its text now.
        let edited = SHOP.replace("amount + tax_for(amount)", "tax_for(amount) + amount");
        std::fs::write(d.path().join("src/shop.rn"), edited).unwrap();
        let v = show_many(&d, &["tax_for/1"], true);
        assert!(
            v["callers"]["tax_for/1"][0]["text"]
                .as_str()
                .unwrap()
                .contains("tax_for(amount) + amount"),
            "{v}"
        );
    }

    fn opts_checked(d: &TempDir) -> Options {
        Options {
            path: d.path().to_path_buf(),
            check: true,
            fix: false,
        }
    }

    const FLAGS: &str = "def greet(loud : Bool) : String\n  loud ? \"HI\" : \"hi\"\nend\n\ndef main\n  puts greet(true)\nend\n";

    #[test]
    fn the_answer_has_the_fixes_the_check_offers_as_edits() {
        let d = drop_with(&[("src/shop.rn", FLAGS)]);
        let main = shown(&d, "main/0");
        let a = run(
            &[Op::Replace {
                key: "main/0".into(),
                expect: main["hash"].as_str().unwrap().into(),
                text: "def main\n  puts greet(true)\n  puts greet(false)\nend".into(),
            }],
            &opts_checked(&d),
        );
        assert!(!a.failed, "{}", a.json);
        let fixes = &a.json["fixes"];
        // Both arguments' names, in one replace of `main`.
        assert_eq!(fixes["from"].as_array().map(Vec::len), Some(2), "{fixes}");
        assert_eq!(fixes["from"][0]["code"], "L0002");
        let edits = fixes["edits"].as_array().unwrap();
        assert_eq!(edits.len(), 1, "{fixes}");
        assert_eq!(edits[0]["op"], "replace");
        assert_eq!(edits[0]["key"], "main/0");
        assert_eq!(edits[0]["expect"], shown(&d, "main/0")["hash"]);
        assert!(
            edits[0]["text"]
                .as_str()
                .unwrap()
                .contains("greet(loud: true)\n  puts greet(loud: false)"),
            "{fixes}"
        );
        // Sent back as they are, they apply, and nothing is left.
        let ops = ops_from_json(&json!({"edits": fixes["edits"]}).to_string()).unwrap();
        let b = run(&ops, &opts_checked(&d));
        assert!(!b.failed, "{}", b.json);
        assert!(b.json.get("fixes").is_none(), "{}", b.json);
        assert!(read(&d, "src/shop.rn").contains("puts greet(loud: false)"));
    }

    #[test]
    fn a_missing_require_is_an_add_require_edit() {
        let d = drop_with(&[
            (
                "src/shop.rn",
                "require \"./cart\"\nrequire \"./report\"\n\ndef main\n  puts report\nend\n",
            ),
            ("src/cart.rn", "def price : Int32 = 3\n"),
            ("src/report.rn", "def report : Int32 = 1\n"),
        ]);
        let r = shown(&d, "report/0");
        let a = run(
            &[Op::Replace {
                key: "report/0".into(),
                expect: r["hash"].as_str().unwrap().into(),
                text: "def report : Int32 = price + 1".into(),
            }],
            &opts_checked(&d),
        );
        // The check fails, but the fix is in the answer.
        assert!(a.failed);
        let edits = &a.json["fixes"]["edits"];
        assert_eq!(
            edits,
            &json!([{"op": "add_require", "file": "src/report.rn", "require": "./cart"}]),
            "{}",
            a.json
        );
        let ops = ops_from_json(&json!({"edits": edits}).to_string()).unwrap();
        let b = run(&ops, &opts_checked(&d));
        assert!(!b.failed, "{}", b.json);
        assert_eq!(
            read(&d, "src/report.rn"),
            "require \"./cart\"\n\ndef report : Int32 = price + 1\n"
        );
        // Again: already there, nothing changes.
        let c = run(&ops, &opts(&d));
        assert!(!c.failed, "{}", c.json);
        assert_eq!(c.json["edits"][0]["unchanged"], true);
    }

    #[test]
    fn edit_with_fix_applies_them_in_the_same_run() {
        let d = drop_with(&[("src/shop.rn", FLAGS)]);
        let main = shown(&d, "main/0");
        let a = run(
            &[Op::Replace {
                key: "main/0".into(),
                expect: main["hash"].as_str().unwrap().into(),
                text: "def main\n  puts greet(false)\nend".into(),
            }],
            &Options {
                fix: true,
                ..opts_checked(&d)
            },
        );
        assert!(!a.failed, "{}", a.json);
        assert_eq!(a.json["fixed"][0]["code"], "L0002", "{}", a.json);
        assert!(a.json.get("fixes").is_none(), "{}", a.json);
        assert!(read(&d, "src/shop.rn").contains("puts greet(loud: false)"));
        // The answer's hash is the definition's after the fixes.
        assert_eq!(a.json["edits"][0]["hash"], shown(&d, "main/0")["hash"]);
    }

    const RENAME: &str = "# Tax on an amount; see tax_for's tests.\ndef tax_for(amount : Int64) : Int64\n  amount // 10\nend\n\nLIMIT = 3\n\nstruct Cart\n  getter items : Array(Int64)\n\n  def total : Int64\n    sum = 0\n    @items.each { |i| sum += i }\n    sum + tax_for(sum)\n  end\nend\n\nabstract class Shape\n  abstract def area : Int64\nend\n\nclass Square < Shape\n  getter side : Int64\n\n  def area : Int64\n    @side * @side\n  end\nend\n\ndef describe(s : Shape) : Int64\n  s.area + LIMIT\nend\n\ndef main\n  c = Cart.new([1, 2])\n  puts c.total\n  puts tax_for(c.total)\n  puts \"tax_for: #{tax_for(5)}\"\n  puts describe(Square.new(2))\nend\n";

    fn rename_op(d: &TempDir, key: &str, to: &str) -> Op {
        Op::Rename {
            key: key.into(),
            expect: shown(d, key)["hash"].as_str().unwrap().into(),
            to: to.into(),
        }
    }

    #[test]
    fn rename_updates_every_call_the_checker_finds() {
        let d = drop_with(&[
            ("src/shop.rn", RENAME),
            (
                "test/shop_test.rn",
                "test \"tax\" do\n  assert Shop.tax_for(100) == 10\nend\n",
            ),
        ]);
        let a = run(&[rename_op(&d, "tax_for/1", "tax_on")], &opts_checked(&d));
        assert!(!a.failed, "{}", a.json);
        let e = &a.json["edits"][0];
        assert_eq!(e["new_key"], "tax_on/1", "{e}");
        // In `total`, twice in `main` (once inside a string's `#{}`) and
        // once in the test file.
        assert_eq!(e["references"], 4, "{e}");
        let t = read(&d, "src/shop.rn");
        assert!(t.contains("def tax_on(amount : Int64)"), "{t}");
        assert!(t.contains("sum + tax_on(sum)"), "{t}");
        assert!(t.contains("puts tax_on(c.total)"), "{t}");
        assert!(read(&d, "test/shop_test.rn").contains("assert Shop.tax_on(100) == 10"));
        // The doc comment and the string aren't code: listed, not changed.
        assert!(t.contains("see tax_for's tests"), "{t}");
        assert!(t.contains("\"tax_for: #{tax_on(5)}\""), "{t}");
        let left: Vec<&str> = e["not_updated"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|l| l["in"].as_str())
            .collect();
        assert_eq!(left, ["comment", "string"], "{e}");
        // The hash is the renamed definition's, for the next edit.
        assert_eq!(e["hash"], shown(&d, "tax_on/1")["hash"]);
    }

    #[test]
    fn rename_takes_overrides_along_and_renames_constants() {
        let d = drop_with(&[("src/shop.rn", RENAME)]);
        let a = run(
            &[
                rename_op(&d, "Shape#area/0", "surface"),
                rename_op(&d, "LIMIT", "MAX_ITEMS"),
            ],
            &opts_checked(&d),
        );
        assert!(!a.failed, "{}", a.json);
        assert_eq!(a.json["edits"][0]["also_renamed"], json!(["Square#area/0"]));
        assert_eq!(a.json["edits"][1]["new_key"], "MAX_ITEMS");
        let t = read(&d, "src/shop.rn");
        assert!(t.contains("abstract def surface : Int64"), "{t}");
        assert!(
            t.contains("  def surface : Int64\n    @side * @side"),
            "{t}"
        );
        assert!(t.contains("s.surface + MAX_ITEMS"), "{t}");
        assert!(t.contains("MAX_ITEMS = 3"), "{t}");
    }

    #[test]
    fn rename_is_refused_without_writing_when_it_cannot_be_done() {
        let d = drop_with(&[("src/shop.rn", RENAME)]);
        // A name that's taken.
        let a = run(&[rename_op(&d, "tax_for/1", "describe")], &opts(&d));
        assert!(a.failed);
        assert_eq!(read(&d, "src/shop.rn"), RENAME);
        // Not a name.
        let a = run(&[rename_op(&d, "tax_for/1", "Tax")], &opts(&d));
        assert!(a.failed);
        assert!(
            a.json["error"]
                .as_str()
                .unwrap()
                .contains("isn't a function name")
        );
        // A stale hash.
        let a = run(
            &[Op::Rename {
                key: "tax_for/1".into(),
                expect: "0000".into(),
                to: "tax_on".into(),
            }],
            &opts(&d),
        );
        assert!(a.failed);
        assert_eq!(a.json["stale"][0]["key"], "tax_for/1");
        // A drop that doesn't check.
        std::fs::write(
            d.path().join("src/shop.rn"),
            format!("{RENAME}\ndef broken : Int64 = \"x\"\n"),
        )
        .unwrap();
        let a = run(&[rename_op(&d, "tax_for/1", "tax_on")], &opts(&d));
        assert!(a.failed);
        assert!(
            a.json["error"]
                .as_str()
                .unwrap()
                .contains("check without errors"),
            "{}",
            a.json
        );
        assert!(read(&d, "src/shop.rn").contains("def tax_for"));
    }

    const SIG: &str = "def tax_for(amount : Int64, rate : Int64 = 10) : Int64\n  amount * rate // 100\nend\n\ndef total(amount : Int64) : Int64\n  amount + tax_for(amount)\nend\n\ndef scale(x : Int64, by : Int64) : Int64 = x * by\n\ndef greet(name : String, times : Int64) : String = name.clone\n\ndef fact(n : Int64) : Int64\n  n <= 1 ? 1_i64 : n * fact(n - 1)\nend\n\ndef main\n  puts total(100)\n  puts tax_for(5, 20)\n  puts tax_for(tax_for(1000), rate: 5)\n  puts scale(2, 3) + scale(by: 4, x: 1)\n  puts greet(\"a\", 1)\n  puts fact(5)\nend\n";

    fn sig_op(d: &TempDir, key: &str, params: Value) -> Op {
        let e = json!([{"op": "signature", "key": key, "expect": shown(d, key)["hash"], "params": params}]);
        ops_from_json(&e.to_string()).unwrap().remove(0)
    }

    #[test]
    fn a_new_parameter_and_a_renamed_one_reach_every_call() {
        let d = drop_with(&[("src/shop.rn", SIG)]);
        let op = sig_op(
            &d,
            "tax_for/2",
            json!([
                {"name": "price", "from": "amount"},
                {"name": "rate"},
                {"name": "round", "type": "Bool", "value": "false", "values": {"main/0": "true"}}
            ]),
        );
        let a = run(&[op], &opts_checked(&d));
        assert!(a.json["written"].is_array(), "{}", a.json);
        let e = &a.json["edits"][0];
        assert_eq!(e["new_key"], "tax_for/3", "{e}");
        assert_eq!(e["references"], 4, "{e}");
        let t = read(&d, "src/shop.rn");
        for want in [
            "def tax_for(price : Int64, rate : Int64 = 10, round : Bool) : Int64\n  price * rate // 100",
            "amount + tax_for(amount, round: false)",
            "puts tax_for(5, 20, round: true)",
            "puts tax_for(tax_for(1000, round: true), rate: 5, round: true)",
        ] {
            assert!(t.contains(want), "{want}\n{t}");
        }
        assert_eq!(a.json["check"]["errors"], 0, "{}", a.json);
    }

    #[test]
    fn reordered_parameters_are_named_in_the_order_written() {
        let d = drop_with(&[("src/shop.rn", SIG)]);
        let a = run(
            &[
                sig_op(&d, "scale/2", json!([{"name": "by"}, {"name": "x"}])),
                sig_op(&d, "greet/2", json!([{"name": "name"}])),
                sig_op(&d, "fact/1", json!([{"name": "k", "from": "n"}])),
            ],
            &opts_checked(&d),
        );
        assert!(!a.failed, "{}", a.json);
        let t = read(&d, "src/shop.rn");
        for want in [
            "def scale(by : Int64, x : Int64) : Int64 = x * by",
            "puts scale(x: 2, by: 3) + scale(by: 4, x: 1)",
            "def greet(name : String) : String = name.clone",
            "puts greet(\"a\")",
            "def fact(k : Int64) : Int64\n  k <= 1 ? 1_i64 : k * fact(k - 1)",
        ] {
            assert!(t.contains(want), "{want}\n{t}");
        }
        assert_eq!(a.json["edits"][1]["removed"], json!(["times"]));
    }

    #[test]
    fn a_signature_change_that_cannot_be_done_writes_nothing() {
        let d = drop_with(&[("src/shop.rn", SIG)]);
        for (params, why) in [
            (
                json!([{"name": "amount"}, {"name": "rate"}, {"name": "round", "type": "Bool"}]),
                "give it a `default`",
            ),
            (
                json!([{"name": "amount"}, {"name": "extra"}]),
                "give its `type`",
            ),
            (
                json!([{"name": "amount", "type": "Int32"}]),
                "existing parameter",
            ),
            (
                json!([{"name": "x", "from": "nope"}]),
                "no parameter `nope`",
            ),
        ] {
            let a = run(&[sig_op(&d, "tax_for/2", params)], &opts(&d));
            assert!(a.failed);
            assert!(
                a.json["error"].as_str().unwrap().contains(why),
                "{why}: {}",
                a.json
            );
        }
        assert_eq!(read(&d, "src/shop.rn"), SIG);
    }

    const MOVE_MAIN: &str = "require \"./cart\"\nrequire \"./tax\"\n\ndef main\n  c = Cart.new([1_i64, 2_i64])\n  puts c.total\n  puts tax_for(c.total)\n  puts cart_tax(c)\nend\n";
    const MOVE_CART: &str = "require \"./tax\"\n\nstruct Cart\n  getter items : Array(Int64)\n\n  def total : Int64\n    sum = 0_i64\n    @items.each { |i| sum += i }\n    sum\n  end\nend\n\n# The tax on a cart.\ndef cart_tax(c : Cart) : Int64 = tax_for(c.total)\n";
    const MOVE_TAX: &str = "def tax_for(amount : Int64) : Int64\n  amount // 10\nend\n";

    fn move_drop() -> TempDir {
        drop_with(&[
            ("src/shop.rn", MOVE_MAIN),
            ("src/cart.rn", MOVE_CART),
            ("src/tax.rn", MOVE_TAX),
        ])
    }

    fn move_op(d: &TempDir, key: &str, file: Option<&str>, into: Option<&str>) -> Op {
        Op::Move {
            key: key.into(),
            expect: shown(d, key)["hash"].as_str().unwrap().into(),
            file: file.map(str::to_string),
            into: into.map(str::to_string),
        }
    }

    #[test]
    fn a_move_to_another_file_takes_its_requires_along() {
        let d = move_drop();
        let a = run(
            &[move_op(&d, "cart_tax/1", Some("src/tax.rn"), None)],
            &opts_checked(&d),
        );
        assert!(!a.failed, "{}", a.json);
        let e = &a.json["edits"][0];
        assert_eq!(e["file"], "src/tax.rn", "{e}");
        assert_eq!(e["from_file"], "src/cart.rn", "{e}");
        assert_eq!(e["hash"], shown(&d, "cart_tax/1")["hash"]);
        // tax.rn now needs cart.rn; cart.rn no longer needs tax.rn.
        assert_eq!(
            read(&d, "src/tax.rn"),
            "require \"./cart\"\n\ndef tax_for(amount : Int64) : Int64\n  amount // 10\nend\n\n# The tax on a cart.\ndef cart_tax(c : Cart) : Int64 = tax_for(c.total)\n"
        );
        assert!(
            read(&d, "src/cart.rn").starts_with("struct Cart\n"),
            "{}",
            read(&d, "src/cart.rn")
        );
        assert!(!read(&d, "src/cart.rn").contains("cart_tax"));
        assert_eq!(
            a.json["requires"],
            json!({"added": [{"file": "src/tax.rn", "require": "./cart"}], "removed": [{"file": "src/cart.rn", "require": "./tax"}]}),
            "{}",
            a.json
        );
    }

    #[test]
    fn a_free_function_moved_into_a_type_is_called_through_it() {
        let d = move_drop();
        let a = run(
            &[move_op(&d, "cart_tax/1", None, Some("Cart"))],
            &opts_checked(&d),
        );
        assert!(!a.failed, "{}", a.json);
        let e = &a.json["edits"][0];
        assert_eq!(e["new_key"], "Cart.cart_tax/1", "{e}");
        assert_eq!(e["references"], 1, "{e}");
        let cart = read(&d, "src/cart.rn");
        assert!(
            cart.contains("    sum\n  end\n\n  # The tax on a cart.\n  def self.cart_tax(c : Cart) : Int64 = tax_for(c.total)\nend\n"),
            "{cart}"
        );
        assert!(read(&d, "src/shop.rn").contains("puts Cart.cart_tax(c)"));
    }

    #[test]
    fn moves_that_would_change_what_a_method_belongs_to_are_refused() {
        let d = move_drop();
        let a = run(
            &[move_op(&d, "Cart#total/0", Some("src/tax.rn"), None)],
            &opts(&d),
        );
        assert!(a.failed);
        assert!(
            a.json["error"].as_str().unwrap().contains("give `into`"),
            "{}",
            a.json
        );
        let a = run(
            &[move_op(&d, "Cart#total/0", None, Some("Nope"))],
            &opts(&d),
        );
        assert!(a.failed, "{}", a.json);
        assert_eq!(read(&d, "src/cart.rn"), MOVE_CART);
    }

    #[test]
    fn show_and_edit_count_their_use_in_the_drop() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let size = shown(&d, "Cart#size/0");
        let keys = ["tax_for/1".to_string(), "Cart".to_string()];
        let _ = show(d.path(), &keys, false, true);
        let ops = [Op::Replace {
            key: "Cart#size/0".into(),
            expect: size["hash"].as_str().unwrap().into(),
            text: "def size : Int32\n  0\nend".into(),
        }];
        assert!(!run(&ops, &opts(&d)).failed);
        // The same hash again is stale.
        assert!(run(&ops, &opts(&d)).failed);
        let u: Value =
            serde_json::from_str(&std::fs::read_to_string(usage_file(d.path())).unwrap()).unwrap();
        assert_eq!(
            u,
            json!({
                "version": 1,
                "show": {"calls": 2, "keys": 3},
                "edit": {"calls": 2, "written": 1, "stale": 1, "ops": {"replace": 2}},
                "files": {"src/shop.rn": 1}
            })
        );
        // Sorted keys, so the file is the same for the same use.
        let text = std::fs::read_to_string(usage_file(d.path())).unwrap();
        assert!(text.find("\"edit\"").unwrap() < text.find("\"files\"").unwrap());
    }

    #[test]
    fn a_replace_says_when_the_contract_changed() {
        let d = drop_with(&[(
            "src/shop.rn",
            "def half(x : Int32) : Int32\n  expects x % 2 == 0\n  x // 2\nend\n",
        )]);
        let edit = |text: &str| {
            let v = shown(&d, "half/1");
            run(
                &[Op::Replace {
                    key: "half/1".into(),
                    expect: v["hash"].as_str().unwrap().into(),
                    text: text.into(),
                }],
                &opts(&d),
            )
        };
        // Only a clause: the contract changed, not the body.
        let a = edit(
            "def half(x : Int32) : Int32\n  expects x % 2 == 0, \"even\"\n  expects x > 0\n  x // 2\nend\n",
        );
        assert!(!a.failed, "{}", a.json);
        let e = &a.json["edits"][0];
        assert_eq!(e["contract_changed"], true, "{e}");
        assert_eq!(e["body_changed"], false, "{e}");
        assert_eq!(e["signature_changed"], false, "{e}");
        assert_eq!(
            e["contracts"],
            json!(["expects x % 2 == 0, \"even\"", "expects x > 0"])
        );
        // Only the body: the contract is the same, and still listed.
        let a = edit(
            "def half(x : Int32) : Int32\n  expects x % 2 == 0, \"even\"\n  expects x > 0\n  x >> 1\nend\n",
        );
        let e = &a.json["edits"][0];
        assert_eq!(e["contract_changed"], false, "{e}");
        assert_eq!(e["body_changed"], true, "{e}");
        assert_eq!(e["contracts"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn a_replace_with_the_hash_it_read_writes_reindented_and_formatted() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let v = shown(&d, "Cart#total/0");
        let new = "# The sum.\ndef total : Int32\n  @items.sum(0)\nend\n";
        let a = run(
            &[Op::Replace {
                key: "Cart#total/0".into(),
                expect: v["hash"].as_str().unwrap().into(),
                text: new.into(),
            }],
            &opts(&d),
        );
        assert!(!a.failed, "{}", a.json);
        let t = read(&d, "src/shop.rn");
        assert!(
            t.contains(
                "\n  # The sum.\n  def total : Int32\n    @items.sum(0)\n  end\n\n  def size"
            ),
            "{t}"
        );
        assert_eq!(a.json["edits"][0]["new_key"], "Cart#total/0");
        assert_eq!(a.json["edits"][0]["body_changed"], true);
        assert_eq!(a.json["edits"][0]["signature_changed"], false);
        assert_eq!(
            a.json["edits"][0]["hash"],
            shown(&d, "Cart#total/0")["hash"]
        );
    }

    #[test]
    fn a_stale_hash_is_refused_with_the_current_text_and_nothing_is_written() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let size = shown(&d, "Cart#size/0");
        let a = run(
            &[
                Op::Replace {
                    key: "Cart#size/0".into(),
                    expect: size["hash"].as_str().unwrap().into(),
                    text: "def size : Int32\n  0\nend".into(),
                },
                Op::Replace {
                    key: "tax_for/1".into(),
                    expect: "0000".into(),
                    text: "def tax_for(amount : Int32) : Int32\n  0\nend".into(),
                },
            ],
            &opts(&d),
        );
        assert!(a.failed);
        assert_eq!(a.json["written"], false);
        assert_eq!(a.json["stale"][0]["key"], "tax_for/1");
        assert!(
            a.json["stale"][0]["text"]
                .as_str()
                .unwrap()
                .contains("amount // 10")
        );
        assert_eq!(read(&d, "src/shop.rn"), CART);
    }

    #[test]
    fn a_new_text_that_does_not_parse_writes_nothing() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let size = shown(&d, "Cart#size/0");
        let a = run(
            &[Op::Replace {
                key: "Cart#size/0".into(),
                expect: size["hash"].as_str().unwrap().into(),
                text: "def size : Int32\n  @items.size(\nend".into(),
            }],
            &opts(&d),
        );
        assert!(a.failed);
        assert!(a.json["error"].as_str().unwrap().contains("doesn't parse"));
        assert_eq!(read(&d, "src/shop.rn"), CART);
    }

    #[test]
    fn adds_and_removes_keep_blank_lines_and_indentation() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let size = shown(&d, "Cart#size/0")["hash"]
            .as_str()
            .unwrap()
            .to_string();
        let a = run(
            &[
                Op::AddIn {
                    key: "Cart".into(),
                    expect: None,
                    text: "def empty? : Bool\n  @items.empty?\nend".into(),
                },
                Op::Remove {
                    key: "Cart#size/0".into(),
                    expect: size,
                },
                Op::AddAfter {
                    key: "tax_for/1".into(),
                    expect: None,
                    text: "def double(x : Int32) : Int32\n  x * 2\nend".into(),
                },
                Op::AddToFile {
                    file: "src/extra.rn".into(),
                    text: "LIMIT = 3".into(),
                },
            ],
            &opts(&d),
        );
        assert!(!a.failed, "{}", a.json);
        let t = read(&d, "src/shop.rn");
        assert_eq!(
            t,
            "struct Cart\n  getter items : Array(Int32)\n\n  # The sum of the items.\n  def total : Int32\n    sum = 0\n    @items.each { |i| sum += i }\n    sum\n  end\n\n  def empty? : Bool\n    @items.empty?\n  end\nend\n\n# Tax on an amount.\ndef tax_for(amount : Int32) : Int32\n  amount // 10\nend\n\ndef double(x : Int32) : Int32\n  x * 2\nend\n"
        );
        assert_eq!(read(&d, "src/extra.rn"), "LIMIT = 3\n");
        assert_eq!(a.json["edits"][0]["new_key"], "Cart#empty?/0");
        assert_eq!(a.json["edits"][2]["new_key"], "double/1");
    }

    #[test]
    fn half_typed_code_elsewhere_in_the_file_is_left_alone() {
        let half = format!("{CART}\ndef draft(x : Int32)\n  if x >\nend\n");
        let d = drop_with(&[("src/shop.rn", &half)]);
        let v = shown(&d, "tax_for/1");
        let a = run(
            &[Op::Replace {
                key: "tax_for/1".into(),
                expect: v["hash"].as_str().unwrap().into(),
                text: "# Tax.\ndef tax_for(amount : Int32) : Int32\n  amount // 5\nend".into(),
            }],
            &opts(&d),
        );
        assert!(!a.failed, "{}", a.json);
        let t = read(&d, "src/shop.rn");
        assert!(t.contains("amount // 5"));
        assert!(t.ends_with("def draft(x : Int32)\n  if x >\nend\n"), "{t}");
    }

    #[test]
    fn a_no_op_edit_leaves_the_file_as_it_was() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let v = shown(&d, "Cart#total/0");
        let text = v["text"].as_str().unwrap().to_string();
        let a = run(
            &[Op::Replace {
                key: "Cart#total/0".into(),
                expect: v["hash"].as_str().unwrap().into(),
                text,
            }],
            &opts(&d),
        );
        assert!(!a.failed, "{}", a.json);
        assert_eq!(read(&d, "src/shop.rn"), CART);
    }

    #[test]
    fn overlapping_edits_are_refused() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let cart = shown(&d, "Cart")["hash"].as_str().unwrap().to_string();
        let size = shown(&d, "Cart#size/0")["hash"]
            .as_str()
            .unwrap()
            .to_string();
        let a = run(
            &[
                Op::Remove {
                    key: "Cart".into(),
                    expect: cart,
                },
                Op::Remove {
                    key: "Cart#size/0".into(),
                    expect: size,
                },
            ],
            &opts(&d),
        );
        assert!(a.failed);
        assert!(a.json["error"].as_str().unwrap().contains("overlaps"));
        assert_eq!(read(&d, "src/shop.rn"), CART);
    }

    #[test]
    fn two_agents_editing_one_file_at_once_both_land() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let total = shown(&d, "Cart#total/0")["hash"]
            .as_str()
            .unwrap()
            .to_string();
        let tax = shown(&d, "tax_for/1")["hash"].as_str().unwrap().to_string();
        let path = d.path().to_path_buf();
        let threads: Vec<_> = (0..2)
            .map(|i| {
                let path = path.clone();
                let (key, expect, text) = if i == 0 {
                    ("Cart#total/0", total.clone(), "def total : Int32\n  0\nend")
                } else {
                    (
                        "tax_for/1",
                        tax.clone(),
                        "def tax_for(amount : Int32) : Int32\n  1\nend",
                    )
                };
                std::thread::spawn(move || {
                    run(
                        &[Op::Replace {
                            key: key.into(),
                            expect,
                            text: text.into(),
                        }],
                        &Options {
                            path,
                            check: false,
                            fix: false,
                        },
                    )
                })
            })
            .collect();
        for t in threads {
            let a = t.join().unwrap();
            assert!(!a.failed, "{}", a.json);
        }
        let t = read(&d, "src/shop.rn");
        assert!(t.contains("  def total : Int32\n    0\n  end"), "{t}");
        assert!(
            t.contains("def tax_for(amount : Int32) : Int32\n  1\nend"),
            "{t}"
        );
    }

    #[test]
    fn batches_come_from_json() {
        let ops = ops_from_json(
            r#"{"edits": [{"key": "a/0", "expect": "h", "text": "def a\nend"}, {"op": "remove", "key": "b/0", "expect": "h"}]}"#,
        )
        .unwrap();
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[1].name(), "remove");
        assert!(
            ops_from_json(r#"[{"op": "replace", "key": "a/0", "text": "x"}]"#)
                .unwrap_err()
                .contains("needs `expect`")
        );
        assert!(
            ops_from_json(r#"[{"op": "add_to_file", "file": "../x.rn", "text": "X = 1"}]"#).is_ok()
        );
    }

    /// Like [`CART`]'s, but it checks.
    const TAX: &str = "def tax_for(amount : Int64) : Int64\n  amount // 10\nend\n";

    /// A folder as `std/NAME` is: code beside `test/`, no `rain.yml`.
    fn loose(files: &[(&str, &str)]) -> TempDir {
        let d = drop_with(files);
        std::fs::remove_file(d.path().join("rain.yml")).unwrap();
        d
    }

    fn small(key: &str, old: &str, new: &str, all: bool) -> Op {
        Op::ReplaceIn {
            key: key.into(),
            expect: None,
            old: old.into(),
            new: new.into(),
            all,
        }
    }

    #[test]
    fn code_beside_a_test_folder_is_found() {
        let d = loose(&[
            ("shop.rn", TAX),
            (
                "test/shop_test.rn",
                "test \"adds\" do\n  assert true\nend\n",
            ),
        ]);
        assert_eq!(shown(&d, "tax_for/1")["file"], "shop.rn");
        assert_eq!(shown(&d, "test \"adds\"")["file"], "test/shop_test.rn");
        // Nothing there says what program to check, which the answer says
        // instead of "0 errors".
        let mut o = opts(&d);
        o.check = true;
        let a = run(&[small("tax_for", "// 10", "// 20", false)], &o);
        assert!(!a.failed, "{}", a.json);
        assert!(read(&d, "shop.rn").contains("amount // 20"));
        assert_eq!(a.json["check"]["not_checked"], json!(["shop.rn"]));
        assert!(a.json["check"]["errors"].is_null());
        // Its file, checked as a program of its own.
        o.path = d.path().join("shop.rn");
        let a = run(&[small("tax_for", "// 20", "// nope", false)], &o);
        assert!(a.failed);
        assert_eq!(a.json["check"]["errors"], 1, "{}", a.json);
        assert_eq!(a.json["edits"][0]["file"], "shop.rn");
    }

    #[test]
    fn files_the_check_does_not_read_are_named() {
        let d = drop_with(&[
            ("src/shop.rn", TAX),
            ("src/lost.rn", "def lost : Int32 = 1\n"),
            (
                "test/shop_test.rn",
                "require \"shop\"\n\ntest \"tax\" do\n  assert Shop.tax_for(10) == 1\nend\n",
            ),
        ]);
        let mut o = opts(&d);
        o.check = true;
        let a = run(
            &[
                small("lost", "= 1", "= 2", false),
                small("test \"tax\"", "== 1", "!= 0", false),
                small("tax_for", "// 10", "// 20", false),
            ],
            &o,
        );
        assert_eq!(a.json["check"]["errors"], 0, "{}", a.json);
        assert_eq!(
            a.json["check"]["not_checked"],
            json!(["src/lost.rn", "test/shop_test.rn"])
        );
    }

    #[test]
    fn an_unknown_key_suggests_close_ones() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let err = |k: &str| show(d.path(), &[k.to_string()], false, true).unwrap_err();
        // With a module in front, `.` for `#`, another type's name, a typo.
        for k in [
            "Shop::Cart#total/0",
            "Cart.total",
            "Basket#total",
            "Cart#totl",
            "total",
        ] {
            assert!(
                err(k).ends_with("did you mean `Cart#total/0`?"),
                "{}",
                err(k)
            );
        }
        assert!(err("Shop.tax_for").ends_with("did you mean `tax_for/1`?"));
        assert!(!err("Cart#checkout").contains("did you mean"));
        assert_eq!(bare_name("Vec#//1"), "/");
        assert_eq!(bare_name("Geo::Point"), "Point");
    }

    #[test]
    fn hash_is_another_name_for_expect() {
        let ops = ops_from_json(r#"[{"key": "a/0", "hash": "h", "text": "def a\nend"}]"#).unwrap();
        assert_eq!(ops[0].expect(), Some("h"));
        assert!(
            ops_from_json(r#"[{"key": "a/0", "hash": "h", "expect": "g", "text": "x"}]"#)
                .unwrap_err()
                .contains("differ")
        );
        let ops = ops_from_json(r#"[{"key": "a/0", "old": "1", "new": "2"}]"#).unwrap();
        assert_eq!((ops[0].name(), ops[0].expect()), ("replace_in", None));
    }

    #[test]
    fn a_small_edit_replaces_text_in_one_definition() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let before = shown(&d, "Cart#total/0");
        let a = run(
            &[
                small("Cart#total", "sum = 0", "sum = 1", false),
                small("tax_for", "// 10", "// 20", false),
                small("Cart#total", "# The sum", "# The full sum", false),
            ],
            &opts(&d),
        );
        assert!(!a.failed, "{}", a.json);
        assert_eq!(
            read(&d, "src/shop.rn"),
            CART.replace("sum = 0", "sum = 1")
                .replace("// 10", "// 20")
                .replace("# The sum", "# The full sum")
        );
        let e = &a.json["edits"];
        assert_eq!(e[0]["body_changed"], true);
        assert_eq!(e[0]["new_key"], "Cart#total/0");
        assert_eq!(e[1]["new_key"], "tax_for/1");
        assert_ne!(e[0]["hash"], before["hash"]);
        assert_eq!(e[0]["hash"], shown(&d, "Cart#total/0")["hash"]);
        assert_eq!(e[1]["hash"], shown(&d, "tax_for/1")["hash"]);
        // The hash is still held to when it's given.
        let mut op = small("tax_for", "// 20", "// 30", false);
        if let Op::ReplaceIn { expect, .. } = &mut op {
            *expect = Some("0".into());
        }
        let a = run(&[op], &opts(&d));
        assert_eq!(a.json["stale"][0]["key"], "tax_for/1");
    }

    #[test]
    fn a_small_edit_that_is_not_clear_writes_nothing() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        // Not there: the answer has the definition as it is.
        let a = run(&[small("tax_for", "// 11", "// 20", false)], &opts(&d));
        assert!(a.failed);
        assert_eq!(a.json["unmatched"][0]["found"], 0);
        assert_eq!(
            a.json["unmatched"][0]["text"],
            shown(&d, "tax_for/1")["text"]
        );
        // There more than once.
        let a = run(&[small("Cart#total", "sum", "all", false)], &opts(&d));
        assert!(a.json["error"].as_str().unwrap().contains("4 times"));
        assert_eq!(
            a.json["unmatched"][0]["found_on_lines"],
            json!([4, 6, 7, 8])
        );
        // Wouldn't parse, or wouldn't be one definition any more.
        let a = run(&[small("tax_for", "// 10", "// (", false)], &opts(&d));
        assert!(a.json["error"].as_str().unwrap().contains("wouldn't parse"));
        let two = small("tax_for", "end", "end\n\ndef b\nend", false);
        let a = run(&[two], &opts(&d));
        assert!(a.json["error"].as_str().unwrap().contains("2 definitions"));
        let a = run(
            &[
                small("tax_for", "amount // 10", "1", false),
                small("tax_for", "// 10", "// 2", false),
            ],
            &opts(&d),
        );
        assert!(a.json["error"].as_str().unwrap().contains("overlap"));
        assert_eq!(read(&d, "src/shop.rn"), CART);
        // Each of them, when asked.
        let a = run(&[small("Cart#total", "sum", "all", true)], &opts(&d));
        assert!(!a.failed, "{}", a.json);
        assert!(read(&d, "src/shop.rn").contains("    all = 0\n    @items.each { |i| all += i }"));
    }

    #[test]
    fn a_small_edit_keeps_a_file_formatted_and_strings_as_they_are() {
        let src = "def a : String\n  x = \"one\ntwo\"\n  x\nend\n\ndef b : Int32\n  1\nend\n";
        let d = drop_with(&[("src/shop.rn", src)]);
        let a = run(
            &[
                small("a", "  x\n", "  if true\n  puts( 1 )\n  end\n  x\n", false),
                small("b", "1", "2", false),
            ],
            &opts(&d),
        );
        assert!(!a.failed, "{}", a.json);
        assert_eq!(
            read(&d, "src/shop.rn"),
            "def a : String\n  x = \"one\ntwo\"\n  if true\n    puts(1)\n  end\n  x\nend\n\ndef b : Int32\n  2\nend\n"
        );
        assert_eq!(a.json["edits"][1]["hash"], shown(&d, "b")["hash"]);
        assert_eq!(a.json["edits"][1]["line"], 10);
        // One that wasn't formatted is left alone around the edit.
        let odd = "def a : Int32\n  f( 1 )\nend\n\ndef b : Int32\n  1\nend\n";
        let d = drop_with(&[("src/shop.rn", odd)]);
        run(&[small("b", "1", "2", false)], &opts(&d));
        assert_eq!(read(&d, "src/shop.rn"), odd.replace("  1\n", "  2\n"));
    }

    #[test]
    fn a_small_edit_inside_another_edits_text_is_refused() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let cart = shown(&d, "Cart");
        let whole = Op::Replace {
            key: "Cart".into(),
            expect: cart["hash"].as_str().unwrap().into(),
            text: cart["text"].as_str().unwrap().into(),
        };
        let a = run(
            &[whole, small("Cart#total", "sum = 0", "sum = 1", false)],
            &opts(&d),
        );
        assert!(a.json["error"].as_str().unwrap().contains("overlaps"));
        // One in the type's text that reaches into the method's.
        let into = small(
            "Cart",
            "Int32)\n\n  # The sum",
            "Int32)\n\n  # A sum",
            false,
        );
        let a = run(
            &[into, small("Cart#total", "sum = 0", "sum = 1", false)],
            &opts(&d),
        );
        assert!(a.json["error"].as_str().unwrap().contains("overlaps"));
        assert_eq!(read(&d, "src/shop.rn"), CART);
    }

    #[test]
    fn a_small_edit_works_in_code_that_does_not_parse() {
        let broken = "def a : Int32\n  f(1\nend\n\ndef b : Int32\n  1\nend\n";
        let d = drop_with(&[("src/shop.rn", broken)]);
        let a = run(&[small("a", "f(1", "f(1)", false)], &opts(&d));
        assert!(!a.failed, "{}", a.json);
        assert_eq!(read(&d, "src/shop.rn"), broken.replace("f(1", "f(1)"));
    }

    #[test]
    fn files_outside_the_drop_are_refused() {
        let d = drop_with(&[("src/shop.rn", CART)]);
        let a = run(
            &[Op::AddToFile {
                file: "../evil.rn".into(),
                text: "X = 1".into(),
            }],
            &opts(&d),
        );
        assert!(a.failed);
        assert!(
            a.json["error"]
                .as_str()
                .unwrap()
                .contains("inside the drop")
        );
    }
}
