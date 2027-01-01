//! The `rain query` commands that read the definition index (docs/index.md,
//! docs/query.md): `definitions`, `dependents`, `callers`, `changed` and
//! `snapshot`.

use crate::index::{self, Def, Dep};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The index of the drop at `path`, checked first unless `from_index`.
fn load(path: &Path, from_index: bool) -> Result<(String, Vec<Def>), String> {
    load_with_files(path, from_index).map(|(drop, _, defs)| (drop, defs))
}

/// A drop's name, the files its index was written from (path and text
/// hash) and its definitions.
type Loaded = (String, Vec<(String, String)>, Vec<Def>);

/// [`load`], with the files the index was written from.
fn load_with_files(path: &Path, from_index: bool) -> Result<Loaded, String> {
    if !from_index {
        crate::check_quietly(path)?;
    }
    let file = index::db_path(path);
    let Some(db) = index::open_read(&file) else {
        return Err(if from_index {
            "there's no definition index for this drop yet; run `rain check` first".into()
        } else {
            "the definition index couldn't be written (RAIN_INDEX=0, or another `rain` held it); run `rain check` again".into()
        });
    };
    let defs = index::read_defs(&db).map_err(|e| e.to_string())?;
    let files = index::read_files(&db).map_err(|e| e.to_string())?;
    Ok((index::meta(&db, "drop").unwrap_or_default(), files, defs))
}

/// The drop's definitions as its index has them (the last check's), for
/// `rain edit`'s moves.
pub(crate) fn indexed(path: &Path) -> Result<Vec<Def>, String> {
    load(path, true).map(|(_, defs)| defs)
}

/// `path`'s file as the index names it (relative to its drop's folder), if
/// `path` is a `.rn` file.
fn file_filter(path: &Path) -> Option<String> {
    if path.extension().is_none_or(|e| e != "rn") {
        return None;
    }
    let abs = std::fs::canonicalize(path).ok()?;
    let root = crate::drop::find_manifest(path)
        .and_then(|m| m.parent().map(Path::to_path_buf))
        .and_then(|r| {
            std::fs::canonicalize(if r.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                r
            })
            .ok()
        });
    Some(match root {
        Some(r) => abs.strip_prefix(&r).map_or_else(
            |_| crate::display(&abs),
            |p| p.to_string_lossy().replace('\\', "/"),
        ),
        None => abs.file_name()?.to_string_lossy().into_owned(),
    })
}

fn at(d: &Def) -> String {
    format!("{}:{}:{}", d.file, d.span.0, d.span.1)
}

/// `rain query definitions [PATH]`.
pub fn definitions(path: &Path, from_index: bool, json_out: bool) -> Result<String, String> {
    let (drop, files, defs) = load_with_files(path, from_index)?;
    let only = file_filter(path);
    let defs: Vec<&Def> = defs
        .iter()
        .filter(|d| only.as_ref().is_none_or(|f| &d.file == f))
        .collect();
    if json_out {
        let files: Vec<(String, String)> = files
            .into_iter()
            .filter(|(p, _)| only.as_ref().is_none_or(|f| p == f))
            .collect();
        return Ok(format!("{}\n", index::listing_json(&drop, &files, &defs)));
    }
    let mut out = String::new();
    for d in &defs {
        out.push_str(&format!(
            "{} {} {}  {}\n",
            at(d),
            d.kind,
            d.name,
            d.definition_hash
        ));
    }
    if out.is_empty() {
        out.push_str("no definitions\n");
    }
    Ok(out)
}

/// What `dependents` follows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Edges {
    /// Every name a definition uses: calls, types, constants.
    All,
    /// Calls only (`rain query callers`).
    Calls,
}

/// The kind of reference a definition is named by.
pub(crate) fn ref_kind(kind: &str) -> &'static str {
    match kind {
        "struct" | "class" | "module" | "enum" | "lib" | "c_struct" => "type",
        "constant" => "constant",
        _ => "function",
    }
}

/// A definition as something others name.
pub(crate) fn as_dep(d: &Def) -> Dep {
    Dep {
        drop: d.drop.clone(),
        kind: ref_kind(&d.kind).to_string(),
        name: d
            .key
            .strip_prefix(&format!("{}|", d.drop))
            .unwrap_or(&d.key)
            .to_string(),
    }
}

/// What `name` stands for: definitions of the drop, else names of other
/// drops that its definitions use.
fn targets(defs: &[Def], name: &str) -> Vec<Dep> {
    let local: BTreeSet<Dep> = defs
        .iter()
        .filter(|d| {
            d.name == name
                || d.key == name
                || d.key == format!("{}|{name}", d.drop)
                || (ref_kind(&d.kind) != "function" && d.name.rsplit("::").next() == Some(name))
        })
        .map(as_dep)
        .collect();
    if !local.is_empty() {
        return local.into_iter().collect();
    }
    // A name of another drop (`String#size`, `core|String#size/0`).
    let mut out = BTreeSet::new();
    for d in defs {
        for x in &d.deps {
            let base = x.name.split('/').next().unwrap_or(&x.name);
            if x.name == name
                || base == name
                || format!("{}|{}", x.drop, x.name) == name
                || x.name.rsplit("::").next() == Some(name)
            {
                out.insert(x.clone());
            }
        }
    }
    out.into_iter().collect()
}

/// `rain query dependents NAME` and `rain query callers NAME`.
pub fn dependents(
    path: &Path,
    name: &str,
    edges: Edges,
    all: bool,
    from_index: bool,
    json_out: bool,
) -> Result<String, String> {
    let (_, defs) = load(path, from_index)?;
    let mut want: Vec<Dep> = targets(&defs, name);
    if edges == Edges::Calls {
        want.retain(|t| t.kind == "function");
        if want.is_empty() && !targets(&defs, name).is_empty() {
            return Err(format!(
                "`{name}` isn't a function or method; `rain query dependents {name}` lists what names it"
            ));
        }
    }
    if want.is_empty() {
        return Err(format!("nothing in the definition index is named `{name}`"));
    }
    // Who names each name, from the dependencies (one pass over them).
    let mut named_by: BTreeMap<&Dep, Vec<usize>> = BTreeMap::new();
    for (i, d) in defs.iter().enumerate() {
        if edges == Edges::Calls && ref_kind(&d.kind) == "type" {
            continue;
        }
        for x in &d.deps {
            if edges == Edges::Calls && x.kind != "function" {
                continue;
            }
            named_by.entry(x).or_default().push(i);
        }
    }
    let mut depth: BTreeMap<usize, usize> = BTreeMap::new();
    let mut frontier: Vec<Dep> = want.clone();
    let mut level = 1;
    while !frontier.is_empty() {
        let mut next = Vec::new();
        for t in &frontier {
            for &i in named_by.get(t).into_iter().flatten() {
                if let std::collections::btree_map::Entry::Vacant(e) = depth.entry(i) {
                    e.insert(level);
                    next.push(as_dep(&defs[i]));
                }
            }
        }
        if !all {
            break;
        }
        frontier = next;
        level += 1;
    }
    // The targets themselves aren't their own dependents.
    depth.retain(|i, _| !want.contains(&as_dep(&defs[*i])));
    let mut found: Vec<(usize, usize)> = depth.into_iter().map(|(i, l)| (l, i)).collect();
    found.sort_by(|a, b| {
        let (da, db) = (&defs[a.1], &defs[b.1]);
        (a.0, &da.file, da.bytes.0, &da.key).cmp(&(b.0, &db.file, db.bytes.0, &db.key))
    });
    if json_out {
        let list: Vec<Value> = found
            .iter()
            .map(|(l, i)| {
                let d = &defs[*i];
                json!({
                    "key": d.key, "name": d.name, "kind": d.kind, "file": d.file,
                    "span": {"line": d.span.0, "col": d.span.1, "end_line": d.span.2, "end_col": d.span.3},
                    "depth": l,
                })
            })
            .collect();
        return Ok(format!(
            "{}\n",
            json!({
                "version": 1,
                "name": name,
                "targets": want.iter().map(|t| json!({"drop": t.drop, "kind": t.kind, "name": t.name})).collect::<Vec<_>>(),
                "dependents": list,
            })
        ));
    }
    let mut out = String::new();
    for (l, i) in &found {
        let d = &defs[*i];
        let via = if all && *l > 1 {
            format!("  (depth {l})")
        } else {
            String::new()
        };
        out.push_str(&format!("{} {} {}{via}\n", at(d), d.kind, d.name));
    }
    if out.is_empty() {
        let what = if edges == Edges::Calls {
            "calls"
        } else {
            "names"
        };
        out.push_str(&format!("nothing {what} `{name}`\n"));
    }
    Ok(out)
}

/// What changed between two listings ([`changed`]).
#[derive(Default)]
pub struct Diff<'a> {
    pub added: Vec<&'a Def>,
    pub removed: Vec<&'a Def>,
    /// (old, new): same kind and body, another key.
    pub renamed: Vec<(&'a Def, &'a Def)>,
    /// (old, new, body changed, signature changed).
    pub changed: Vec<(&'a Def, &'a Def, bool, bool)>,
    /// Same body and signature, but something they name changed.
    pub through_deps: Vec<(&'a Def, &'a Def)>,
}

/// Compares two listings by key; a removed definition and an added one of
/// What changed in a definition, in words: `signature`, `body`,
/// `contract`, or two or three of them.
pub fn change_kind(body: bool, sig: bool, contract: bool) -> &'static str {
    match (sig, body, contract) {
        (true, true, true) => "signature, body and contract",
        (true, true, false) => "signature and body",
        (true, false, true) => "signature and contract",
        (true, false, false) => "signature",
        (false, true, true) => "body and contract",
        (false, false, true) => "contract",
        _ => "body",
    }
}

/// the same kind and body hash are a rename (first by key, preferring the
/// same file).
pub fn diff<'a>(old: &'a [Def], new: &'a [Def]) -> Diff<'a> {
    let olds: BTreeMap<&str, &Def> = old.iter().map(|d| (d.key.as_str(), d)).collect();
    let news: BTreeMap<&str, &Def> = new.iter().map(|d| (d.key.as_str(), d)).collect();
    let mut out = Diff::default();
    let mut added: Vec<&Def> = Vec::new();
    for (k, n) in &news {
        match olds.get(k) {
            None => added.push(n),
            Some(o) => {
                let body = o.body_hash != n.body_hash;
                let sig = o.signature_hash != n.signature_hash || o.kind != n.kind;
                // Only its contract clauses changed: changed too (SPEC §3,
                // "Contracts"), told apart by its `contract_hash`.
                let contract = o.contract_hash != n.contract_hash;
                if body || sig || contract {
                    out.changed.push((o, n, body, sig));
                } else if o.definition_hash != n.definition_hash {
                    out.through_deps.push((o, n));
                }
            }
        }
    }
    let mut taken = vec![false; added.len()];
    for (k, o) in &olds {
        if news.contains_key(k) {
            continue;
        }
        let same = |i: &usize| {
            !taken[*i] && added[*i].kind == o.kind && added[*i].body_hash == o.body_hash
        };
        let pick = (0..added.len())
            .filter(same)
            .find(|i| added[*i].file == o.file)
            .or_else(|| (0..added.len()).find(same));
        match pick {
            Some(i) => {
                taken[i] = true;
                out.renamed.push((o, added[i]));
            }
            None => out.removed.push(o),
        }
    }
    out.added = added
        .into_iter()
        .zip(taken)
        .filter(|(_, t)| !t)
        .map(|(d, _)| d)
        .collect();
    out
}

/// `rain query changed OLD [NEW]`.
pub fn changed(
    old: &Path,
    new: Option<&Path>,
    path: &Path,
    json_out: bool,
) -> Result<String, String> {
    let (_, old_defs) = index::read_listing(old)?;
    let (_, new_defs) = match new {
        Some(n) => index::read_listing(n)?,
        None => load(path, false)?,
    };
    let d = diff(&old_defs, &new_defs);
    let brief = |x: &Def| json!({"key": x.key, "name": x.name, "kind": x.kind, "file": x.file, "line": x.span.0});
    if json_out {
        return Ok(format!(
            "{}\n",
            json!({
                "version": 1,
                "added": d.added.iter().map(|x| brief(x)).collect::<Vec<_>>(),
                "removed": d.removed.iter().map(|x| brief(x)).collect::<Vec<_>>(),
                "renamed": d.renamed.iter().map(|(o, n)| json!({"from": brief(o), "to": brief(n), "signature_changed": o.signature_hash != n.signature_hash})).collect::<Vec<_>>(),
                "changed": d.changed.iter().map(|(o, n, body, sig)| {
                    let mut v = brief(n);
                    v["body"] = json!(body);
                    v["signature"] = json!(sig);
                    v["contract"] = json!(o.contract_hash != n.contract_hash);
                    v
                }).collect::<Vec<_>>(),
                "dependencies_changed": d.through_deps.iter().map(|(_, n)| brief(n)).collect::<Vec<_>>(),
            })
        ));
    }
    let mut out = String::new();
    for x in &d.added {
        out.push_str(&format!("added    {} {} ({})\n", x.kind, x.name, at(x)));
    }
    for x in &d.removed {
        out.push_str(&format!("removed  {} {} ({})\n", x.kind, x.name, at(x)));
    }
    for (o, n) in &d.renamed {
        out.push_str(&format!(
            "renamed  {} {} -> {} ({})\n",
            n.kind,
            o.name,
            n.name,
            at(n)
        ));
    }
    for (o, n, body, sig) in &d.changed {
        let what = change_kind(*body, *sig, o.contract_hash != n.contract_hash);
        out.push_str(&format!(
            "changed  {} {} ({what}; {})\n",
            n.kind,
            n.name,
            at(n)
        ));
    }
    for (_, n) in &d.through_deps {
        out.push_str(&format!(
            "changed  {} {} (what it depends on; {})\n",
            n.kind,
            n.name,
            at(n)
        ));
    }
    if out.is_empty() {
        out.push_str("no definitions changed\n");
    }
    Ok(out)
}

/// `rain query snapshot FILE`: a consistent copy of the index (SQLite's
/// `VACUUM INTO`), even while another process updates it.
pub fn snapshot(path: &Path, file: &Path, json: bool) -> Result<String, String> {
    // Not `exists()`, which follows a symlink: a dangling one (another
    // agent's, in a shared folder) made VACUUM INTO create the file it
    // points to, anywhere.
    if std::fs::symlink_metadata(file).is_ok() {
        return Err(format!("{} exists; give a new file", crate::display(file)));
    }
    crate::check_quietly(path)?;
    let db = index::open_read(&index::db_path(path))
        .ok_or("the definition index couldn't be written; run `rain check` again")?;
    db.execute("VACUUM INTO ?1", rusqlite::params![file.to_string_lossy()])
        .map_err(|e| e.to_string())?;
    if json {
        let v = serde_json::json!({"version": 1, "wrote": file.to_string_lossy()});
        return Ok(format!("{v}\n"));
    }
    Ok(format!("wrote {}\n", file.to_string_lossy()))
}
