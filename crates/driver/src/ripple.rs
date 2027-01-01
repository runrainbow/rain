//! `rain ripple` (docs/ripple.md): after a change, every definition that
//! depends on what changed, transitive ones included, innermost first,
//! each with why (a signature it uses changed, or only a body or meaning)
//! and the tests that reach it; and review marks, so the list carries over
//! to a later session or another agent.
//!
//! It reads the definition index (docs/index.md) and keeps its own small
//! database beside it in the cache (`ripple/HASH/ripple.db`, the same
//! `HASH` as the index's folder): where the list starts (the definitions
//! as they were) and the marks. Unlike the index, that can't be worked out
//! from the source again, so it isn't in the index, which may be deleted
//! and rebuilt at any time.

use crate::index::{self, Def, Dep};
use crate::index_query::{as_dep, diff, ref_kind};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The ripple database's schema (its `meta` table's `schema`).
const SCHEMA: &str = "2";

/// What `rain ripple` was asked to do.
pub struct Options {
    /// Items to check off, by name or key.
    pub done: Vec<String>,
    /// Check off every open item.
    pub done_all: bool,
    /// Start the list from this snapshot (or listing).
    pub since: Option<PathBuf>,
    pub json: bool,
    /// Print the list's export (its start and marks) instead of the list.
    pub export: bool,
    /// Merge an export's marks (`-`: standard input) before listing.
    pub import: Option<PathBuf>,
}

/// What a run printed, and how many items are left open (`--check` exits 1
/// when there are any).
pub struct Outcome {
    pub text: String,
    pub open: usize,
}

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS start (
  key TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  kind TEXT NOT NULL,
  file TEXT NOT NULL,
  line INTEGER NOT NULL,
  col INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  end_col INTEGER NOT NULL,
  body_hash TEXT NOT NULL,
  signature_hash TEXT NOT NULL,
  definition_hash TEXT NOT NULL,
  deps TEXT NOT NULL,
  contract_hash TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS marks (
  key TEXT NOT NULL,
  item_hash TEXT NOT NULL,
  under_hash TEXT NOT NULL,
  PRIMARY KEY (key, item_hash, under_hash)
) WITHOUT ROWID;
";

/// Where the list of the project whose index is `index_file` is kept.
fn store_path(index_file: &Path) -> PathBuf {
    let hash = index_file
        .parent()
        .and_then(Path::file_name)
        .map_or_else(|| "none".into(), |h| h.to_string_lossy().into_owned());
    crate::native::cache_dir()
        .join("ripple")
        .join(hash)
        .join("ripple.db")
}

/// Opens (making it if needed) the ripple database at `file`. One of
/// another schema is made again, empty.
fn open_store(file: &Path) -> rusqlite::Result<Connection> {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
        crate::cache::used(dir);
    }
    let db = Connection::open(file)?;
    // Another `rain ripple` of the same drop finishes first.
    db.busy_timeout(std::time::Duration::from_secs(10))?;
    let schema: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
            r.get(0)
        })
        .optional()
        .unwrap_or(None);
    if schema.as_deref() != Some(SCHEMA) {
        for t in [
            "meta",
            "start",
            "marks",
            "start_dep_drops",
            "start_dep_definitions",
        ] {
            db.execute(&format!("DROP TABLE IF EXISTS {t}"), [])?;
        }
        db.execute_batch(TABLES)?;
        db.execute(
            "INSERT INTO meta (key, value) VALUES ('schema', ?1)",
            params![SCHEMA],
        )?;
    }
    // Where the list starts in each dependency drop (added after schema
    // 1's first tables, so made on every open: a list from before has
    // none, and its dependencies start from the next run).
    db.execute_batch(&index::dep_tables("start_"))?;
    Ok(db)
}

/// Makes the list start where `ex`'s did, put onto the code as it is now
/// (`cur`, `cur_versions`): the export's start rows over today's (with,
/// when `with_previous`, the versions the index kept from before this
/// folder's own edits under them, as a first `rain ripple` takes them),
/// the keys it didn't have left out, and each dependency drop at the
/// export's version: today's rows if that's today's version, else the
/// export's (a drop it has no rows for is left out: it starts from now).
fn take_export_start(
    tx: &Connection,
    idx: &Connection,
    cur: &[Def],
    cur_versions: &BTreeMap<String, String>,
    ex: &Export,
    with_previous: bool,
) -> rusqlite::Result<()> {
    let under = if with_previous {
        from_previous(idx, cur)?
    } else {
        cur.to_vec()
    };
    let mut by_key: BTreeMap<String, Def> = under.into_iter().map(|d| (d.key.clone(), d)).collect();
    for k in &ex.start_absent {
        by_key.remove(k);
    }
    for d in &ex.start_changed {
        by_key.insert(d.key.clone(), d.clone());
    }
    let mut defs: Vec<Def> = by_key.into_values().collect();
    defs.sort_by(|a, b| (&a.file, a.span, &a.key).cmp(&(&b.file, b.span, &b.key)));
    write_start(tx, &defs)?;
    set_meta(tx, "since", &ex.since_from)?;
    match &ex.snapshot {
        Some(snap) => set_meta(tx, "snapshot", snap)?,
        None => {
            tx.execute("DELETE FROM meta WHERE key = 'snapshot'", [])?;
        }
    }
    set_meta(tx, "drops", ex.drops.as_deref().unwrap_or("?"))?;
    let versions: BTreeMap<String, String> = ex
        .dep_versions
        .iter()
        .filter(|(n, v)| {
            cur_versions.get(*n) == Some(*v) || ex.dep_defs.iter().any(|d| &d.drop == *n)
        })
        .map(|(n, v)| (n.clone(), v.clone()))
        .collect();
    tx.execute("DELETE FROM start_dep_drops", [])?;
    sync_start_deps(tx, &versions, &|n| {
        if cur_versions.get(n) == versions.get(n) {
            dep_defs_of(idx, "", n)
        } else {
            Ok(ex
                .dep_defs
                .iter()
                .filter(|d| d.drop == n)
                .cloned()
                .collect())
        }
    })
}

/// Merges `ex`'s marks into the list's; how many were new.
fn merge_marks(tx: &Connection, ex: &Export) -> rusqlite::Result<usize> {
    let mut added = 0;
    for (k, i, u) in &ex.marks {
        added += tx.execute(
            "INSERT OR IGNORE INTO marks (key, item_hash, under_hash) VALUES (?1, ?2, ?3)",
            params![k, i, u],
        )?;
    }
    Ok(added)
}

/// The export in `file`, when it is one (`--since` takes a snapshot, a
/// listing or an export); `None` for anything else.
fn export_in(file: &Path) -> Option<Result<Export, String>> {
    // A snapshot isn't read whole here, and a FIFO or device not at all
    // (read_listing says what's wrong with it).
    if index::is_sqlite(file).unwrap_or(true) {
        return None;
    }
    let bytes = std::fs::read(file).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    (v["format"] == "rain-ripple-export").then(|| {
        if bytes.len() as u64 > EXPORT_LIMIT {
            return Err(format!(
                "{} is larger than an export can be ({} MiB)",
                crate::display(file),
                EXPORT_LIMIT >> 20
            ));
        }
        parse_export(&bytes).map_err(|why| format!("{}: {why}", crate::display(file)))
    })
}

/// Makes the list's start in the dependency drops (`start_` tables) what
/// `versions` and `defs_of` say, rewriting only the drops whose version
/// differs.
fn sync_start_deps(
    db: &Connection,
    versions: &BTreeMap<String, String>,
    defs_of: &dyn Fn(&str) -> rusqlite::Result<Vec<Def>>,
) -> rusqlite::Result<()> {
    let have = index::read_dep_versions(db, "start_");
    for (name, v) in versions {
        if have.get(name) != Some(v) {
            index::write_dep_drop(db, "start_", name, v, &defs_of(name)?)?;
        }
    }
    for name in have.keys() {
        if !versions.contains_key(name) {
            index::remove_dep_drop(db, "start_", name)?;
        }
    }
    Ok(())
}

/// Whether the list starts at `cur` (and `versions`, `drops`): nothing on
/// it.
fn start_is(
    db: &Connection,
    cur: &[Def],
    versions: &BTreeMap<String, String>,
    drops: &str,
) -> rusqlite::Result<bool> {
    let key = |d: &Def| {
        (
            d.key.clone(),
            d.kind.clone(),
            d.body_hash.clone(),
            d.signature_hash.clone(),
            d.contract_hash.clone(),
        )
    };
    let start: BTreeSet<_> = read_start(db)?.iter().map(key).collect();
    let now: BTreeSet<_> = cur.iter().map(key).collect();
    Ok(start == now
        && index::read_dep_versions(db, "start_") == *versions
        && meta(db, "drops").as_deref() == Some(drops))
}

/// One drop's definitions in a database's dependency tables.
fn dep_defs_of(db: &Connection, prefix: &str, name: &str) -> rusqlite::Result<Vec<Def>> {
    index::read_dep_defs(db, prefix, &BTreeSet::from([name.to_string()]))
}

fn meta(db: &Connection, key: &str) -> Option<String> {
    db.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
        r.get(0)
    })
    .optional()
    .ok()
    .flatten()
}

fn set_meta(db: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![key, value],
    )
    .map(|_| ())
}

fn deps_text(deps: &[Dep]) -> String {
    index::deps_to_text(deps)
}

fn parse_deps(text: &str) -> Vec<Dep> {
    index::deps_from_text(text)
}

/// A definition as a stored row keeps it (no text hash, bytes or doc
/// lines: the list doesn't need them).
#[allow(clippy::too_many_arguments)]
fn stored_def(
    key: String,
    name: String,
    kind: String,
    file: String,
    span: (u32, u32, u32, u32),
    hashes: (String, String, String, String),
    deps: &str,
) -> Def {
    Def {
        drop: key.split('|').next().unwrap_or("").to_string(),
        key,
        name,
        kind,
        file,
        span,
        bytes: (0, 0),
        doc: None,
        text_hash: String::new(),
        body_hash: hashes.0,
        signature_hash: hashes.1,
        definition_hash: hashes.2,
        contract_hash: hashes.3,
        deps: parse_deps(deps),
        refs: None,
    }
}

/// The definitions the list starts from.
fn read_start(db: &Connection) -> rusqlite::Result<Vec<Def>> {
    let mut q = db.prepare(
        "SELECT key, name, kind, file, line, col, end_line, end_col, body_hash, signature_hash, definition_hash, deps, contract_hash FROM start ORDER BY file, line, col, key",
    )?;
    let rows = q.query_map([], |r| {
        Ok(stored_def(
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            (r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?),
            (r.get(8)?, r.get(9)?, r.get(10)?, r.get(12)?),
            &r.get::<_, String>(11)?,
        ))
    })?;
    rows.collect()
}

fn write_start(db: &Connection, defs: &[Def]) -> rusqlite::Result<()> {
    db.execute("DELETE FROM start", [])?;
    let mut add = db.prepare(
        "INSERT OR REPLACE INTO start (key, name, kind, file, line, col, end_line, end_col, body_hash, signature_hash, definition_hash, deps, contract_hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
    )?;
    for d in defs {
        add.execute(params![
            d.key,
            d.name,
            d.kind,
            d.file,
            d.span.0,
            d.span.1,
            d.span.2,
            d.span.3,
            d.body_hash,
            d.signature_hash,
            d.definition_hash,
            deps_text(&d.deps),
            d.contract_hash,
        ])?;
    }
    Ok(())
}

/// The index's definitions with the versions it kept from before they
/// changed (its `previous` table) put back: the code as it was when the
/// index started keeping them.
fn from_previous(idx: &Connection, current: &[Def]) -> rusqlite::Result<Vec<Def>> {
    let mut by_key: BTreeMap<String, Def> =
        current.iter().map(|d| (d.key.clone(), d.clone())).collect();
    let mut q = idx.prepare(
        "SELECT key, present, name, kind, file, line, col, end_line, end_col, body_hash, signature_hash, definition_hash, deps, contract_hash FROM previous",
    )?;
    let rows = q.query_map([], |r| {
        let key: String = r.get(0)?;
        if r.get::<_, i64>(1)? == 0 {
            return Ok((key, None));
        }
        let def = stored_def(
            key.clone(),
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            (r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?),
            (
                r.get(9)?,
                r.get(10)?,
                r.get(11)?,
                r.get::<_, Option<String>>(13)?.unwrap_or_default(),
            ),
            &r.get::<_, Option<String>>(12)?.unwrap_or_default(),
        );
        Ok((key, Some(def)))
    })?;
    for r in rows {
        match r? {
            (k, None) => {
                by_key.remove(&k);
            }
            (k, Some(d)) => {
                by_key.insert(k, d);
            }
        }
    }
    let mut out: Vec<Def> = by_key.into_values().collect();
    out.sort_by(|a, b| (&a.file, a.span, &a.key).cmp(&(&b.file, b.span, &b.key)));
    Ok(out)
}

/// Forgets the index's kept versions: the list has them now (or caught
/// up). Best effort: a busy index keeps them until the next time.
fn clear_previous(idx: &Connection) {
    let _ = idx.execute_batch(
        "BEGIN IMMEDIATE; DELETE FROM previous; DELETE FROM meta WHERE key = 'previous_drops'; DELETE FROM previous_dep_drops; DELETE FROM previous_dep_definitions; COMMIT;",
    );
}

/// `name hash` lines as a map.
fn parse_drops(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(n, h)| (n.to_string(), h.to_string()))
        .collect()
}

fn is_test(kind: &str) -> bool {
    matches!(kind, "test" | "property" | "fuzz")
}

/// Something changed since the list's start.
struct Root<'a> {
    /// Its definition now (the old one when removed).
    def: &'a Def,
    /// Its definition at the start, if it had one (under another key when
    /// renamed).
    old: Option<&'a Def>,
    change: &'static str,
}

/// Why an item is on the list: what it names that changed.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Src {
    Root(usize),
    Item(usize),
    /// A dependency drop's definition that changed, or names one that did
    /// (an index into [`Deps::reached`]).
    Dep(usize),
}

/// A dependency drop's definition that changed since the list's start.
struct DepChange {
    /// Its definition now (as it was, when removed).
    def: Def,
    change: &'static str,
}

/// What changed in the dependency drops, definition by definition.
#[derive(Default)]
struct Deps {
    /// The definitions that changed, by drop and position.
    changes: Vec<DepChange>,
    /// Every dependency definition that changed or names one that did
    /// (in its drop or another dependency drop), with the changes it
    /// reaches.
    reached: Vec<(Def, BTreeSet<usize>)>,
    /// The dependency drops' types, for calls through a parent's method.
    types: Vec<Def>,
}

/// Compares the dependency drops' definitions at the list's start
/// (`base`, of the drops whose version changed) with today's (`cur`, every
/// dependency drop's): what changed, and every definition that reaches a
/// change through what it names.
fn dep_changes(base: &[Def], cur: Vec<Def>, changed_drops: &BTreeSet<String>) -> Deps {
    let cur_by: BTreeMap<&str, &Def> = cur.iter().map(|d| (d.key.as_str(), d)).collect();
    let base_by: BTreeMap<&str, &Def> = base.iter().map(|d| (d.key.as_str(), d)).collect();
    let mut changes: Vec<DepChange> = Vec::new();
    for d in cur.iter().filter(|d| changed_drops.contains(&d.drop)) {
        let change = match base_by.get(d.key.as_str()) {
            None => "added",
            Some(o) => {
                let body = o.body_hash != d.body_hash;
                let sig = o.signature_hash != d.signature_hash || o.kind != d.kind;
                let contract = o.contract_hash != d.contract_hash;
                if !(body || sig || contract) {
                    continue;
                }
                crate::index_query::change_kind(body, sig, contract)
            }
        };
        changes.push(DepChange {
            def: d.clone(),
            change,
        });
    }
    for o in base {
        if !cur_by.contains_key(o.key.as_str()) {
            changes.push(DepChange {
                def: o.clone(),
                change: "removed",
            });
        }
    }
    changes.sort_by(|a, b| {
        (&a.def.drop, &a.def.file, a.def.span, &a.def.key).cmp(&(
            &b.def.drop,
            &b.def.file,
            b.def.span,
            &b.def.key,
        ))
    });
    let mut types: BTreeMap<String, &Def> = BTreeMap::new();
    for x in base.iter().chain(&cur) {
        if ref_kind(&x.kind) == "type" {
            types.insert(x.key.clone(), x);
        }
    }
    // What names what among the dependency definitions, now or at the
    // start.
    let all: Vec<&Def> = cur
        .iter()
        .chain(base.iter().filter(|o| !cur_by.contains_key(o.key.as_str())))
        .collect();
    let mut named_by: BTreeMap<&Dep, BTreeSet<usize>> = BTreeMap::new();
    for (i, d) in all.iter().enumerate() {
        let old = base_by.get(d.key.as_str());
        for x in d
            .deps
            .iter()
            .chain(old.into_iter().flat_map(|o| o.deps.iter()))
        {
            named_by.entry(x).or_default().insert(i);
        }
    }
    let at: BTreeMap<&str, usize> = all
        .iter()
        .enumerate()
        .map(|(i, d)| (d.key.as_str(), i))
        .collect();
    let mut reaches: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (c, ch) in changes.iter().enumerate() {
        let Some(&start) = at.get(ch.def.key.as_str()) else {
            continue;
        };
        let mut work = vec![start];
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        while let Some(i) = work.pop() {
            if !seen.insert(i) {
                continue;
            }
            reaches.entry(i).or_default().insert(c);
            for t in targets_of(all[i], &types) {
                work.extend(named_by.get(&t).into_iter().flatten());
            }
        }
    }
    let reached = reaches
        .into_iter()
        .map(|(i, cs)| (all[i].clone(), cs))
        .collect();
    let types = types.into_values().cloned().collect();
    Deps {
        changes,
        reached,
        types,
    }
}

/// One item: a definition (an index into the current ones) to review.
struct Item {
    def: usize,
    via: BTreeSet<Src>,
    reason: &'static str,
    depth: usize,
    item_hash: String,
    under_hash: String,
    tests: Vec<String>,
    edited: bool,
}

/// What the list holds now.
struct List<'a> {
    roots: Vec<Root<'a>>,
    /// What changed in dependency drops, definition by definition.
    deps: &'a Deps,
    items: Vec<Item>,
    /// Tests that reach a change or an item, in file order.
    tests: Vec<String>,
}

/// What other definitions name when they use `d`: `d` itself, and for a
/// method `T#m/n`, the same method of each type `T`'s declaration names
/// (its parent, what it includes: calls through those can land in it).
fn targets_of(d: &Def, types: &BTreeMap<String, &Def>) -> Vec<Dep> {
    let mut out = vec![as_dep(d)];
    if d.kind == "method" {
        let own = d
            .key
            .strip_prefix(&format!("{}|", d.drop))
            .unwrap_or(&d.key);
        if let Some((owner, rest)) = own.split_once('#')
            && let Some(t) = types.get(&format!("{}|{owner}", d.drop))
        {
            for p in t.deps.iter().filter(|p| p.kind == "type") {
                out.push(Dep {
                    drop: p.drop.clone(),
                    kind: "function".into(),
                    name: format!("{}#{rest}", p.name),
                });
            }
        }
    }
    out
}

fn compute<'a>(
    base: &'a [Def],
    cur: &'a [Def],
    deps: &'a Deps,
    test_inputs: &[(String, String)],
) -> List<'a> {
    let d = diff(base, cur);
    let mut roots: Vec<Root> = Vec::new();
    // `old_of[new key]`: a current definition's version at the start.
    let mut old_of: BTreeMap<&str, &Def> = BTreeMap::new();
    let base_by_key: BTreeMap<&str, &Def> = base.iter().map(|x| (x.key.as_str(), x)).collect();
    for c in cur {
        if let Some(o) = base_by_key.get(c.key.as_str()) {
            old_of.insert(&c.key, o);
        }
    }
    for (o, n, body, sig) in &d.changed {
        let change =
            crate::index_query::change_kind(*body, *sig, o.contract_hash != n.contract_hash);
        roots.push(Root {
            def: n,
            old: Some(o),
            change,
        });
    }
    for (o, n) in &d.renamed {
        old_of.insert(&n.key, o);
        if o.signature_hash != n.signature_hash {
            roots.push(Root {
                def: n,
                old: Some(o),
                change: "signature",
            });
        }
    }
    // A removed and an added definition of the same name and kind (a
    // parameter added or dropped changes the key): one changed signature.
    let count = |xs: &[&Def], x: &Def| {
        xs.iter()
            .filter(|y| y.name == x.name && y.kind == x.kind)
            .count()
    };
    let mut paired: BTreeSet<&str> = BTreeSet::new();
    for r in &d.removed {
        if count(&d.removed, r) != 1 {
            continue;
        }
        if let Some(a) = d
            .added
            .iter()
            .find(|a| a.name == r.name && a.kind == r.kind)
            .filter(|a| count(&d.added, a) == 1)
        {
            paired.insert(&a.key);
            paired.insert(&r.key);
            old_of.insert(&a.key, r);
            roots.push(Root {
                def: a,
                old: Some(r),
                change: if a.body_hash == r.body_hash {
                    "signature"
                } else {
                    "signature and body"
                },
            });
        }
    }
    for a in d.added.iter().filter(|a| !paired.contains(a.key.as_str())) {
        roots.push(Root {
            def: a,
            old: None,
            change: "added",
        });
    }
    for r in d
        .removed
        .iter()
        .filter(|r| !paired.contains(r.key.as_str()))
    {
        roots.push(Root {
            def: r,
            old: Some(r),
            change: "removed",
        });
    }
    roots.retain(|r| !is_test(&r.def.kind));
    roots.sort_by(|a, b| {
        (&a.def.file, a.def.span, &a.def.key).cmp(&(&b.def.file, b.def.span, &b.def.key))
    });

    // Types by key, for the methods' targets (today's, else the start's;
    // the dependency drops' too).
    let mut types: BTreeMap<String, &Def> = BTreeMap::new();
    for x in deps.types.iter().chain(base).chain(cur) {
        if ref_kind(&x.kind) == "type" {
            types.insert(x.key.clone(), x);
        }
    }
    // What each definition names, now or at the start.
    let deps_of = |i: usize| -> BTreeSet<&Dep> {
        let mut s: BTreeSet<&Dep> = cur[i].deps.iter().collect();
        if let Some(o) = old_of.get(cur[i].key.as_str()) {
            s.extend(o.deps.iter());
        }
        s
    };
    let mut named_by: BTreeMap<&Dep, BTreeSet<usize>> = BTreeMap::new();
    for i in 0..cur.len() {
        for x in deps_of(i) {
            named_by.entry(x).or_default().insert(i);
        }
    }
    let mut owner: BTreeMap<Dep, BTreeSet<Src>> = BTreeMap::new();
    for (r, root) in roots.iter().enumerate() {
        let mut ts = targets_of(root.def, &types);
        if let Some(o) = root.old
            && o.key != root.def.key
        {
            ts.extend(targets_of(o, &types));
        }
        for t in ts {
            owner.entry(t).or_default().insert(Src::Root(r));
        }
    }
    for (i, (d, _)) in deps.reached.iter().enumerate() {
        for t in targets_of(d, &types) {
            owner.entry(t).or_default().insert(Src::Dep(i));
        }
    }
    // Everything that names a change, then what names those, and so on.
    let mut found: BTreeSet<usize> = BTreeSet::new();
    let mut work: Vec<usize> = Vec::new();
    for t in owner.keys() {
        work.extend(named_by.get(t).into_iter().flatten());
    }
    while let Some(i) = work.pop() {
        if is_test(&cur[i].kind) || !found.insert(i) {
            continue;
        }
        for t in targets_of(&cur[i], &types) {
            work.extend(named_by.get(&t).into_iter().flatten());
        }
    }
    for &i in &found {
        for t in targets_of(&cur[i], &types) {
            owner.entry(t).or_default().insert(Src::Item(i));
        }
    }
    // Why each is on the list, leaving out itself (a recursive function
    // names itself).
    let root_keys: BTreeMap<&str, usize> = roots
        .iter()
        .enumerate()
        .filter(|(_, r)| r.change != "removed")
        .map(|(i, r)| (r.def.key.as_str(), i))
        .collect();
    let mut items: Vec<Item> = Vec::new();
    for &i in &found {
        let mut via: BTreeSet<Src> = BTreeSet::new();
        for x in deps_of(i) {
            for s in owner.get(x).into_iter().flatten() {
                let own = match s {
                    Src::Item(j) => *j == i,
                    Src::Root(r) => roots[*r].def.key == cur[i].key,
                    Src::Dep(_) => false,
                };
                if !own {
                    via.insert(s.clone());
                }
            }
        }
        if via.is_empty() {
            continue;
        }
        let signature = via.iter().any(|s| {
            matches!(s, Src::Root(r) if roots[*r].change.starts_with("signature") || roots[*r].change == "removed")
        });
        // Its rules changed but not how it's called: a caller may now
        // break an `expects`, or rely on an `ensures` that's gone.
        let contract = via
            .iter()
            .any(|s| matches!(s, Src::Root(r) if roots[*r].change.contains("contract")));
        let reason = if signature {
            "signature"
        } else if contract {
            "contract"
        } else if via.iter().any(|s| matches!(s, Src::Root(_) | Src::Item(_))) {
            "review"
        } else {
            "dependency"
        };
        items.push(Item {
            def: i,
            via,
            reason,
            depth: 1,
            item_hash: index::hash(&[
                "item",
                &cur[i].kind,
                &cur[i].body_hash,
                &cur[i].signature_hash,
            ]),
            under_hash: String::new(),
            tests: Vec::new(),
            edited: root_keys.contains_key(cur[i].key.as_str()),
        });
    }
    let local: BTreeMap<usize, usize> = items
        .iter()
        .enumerate()
        .map(|(n, it)| (it.def, n))
        .collect();
    for it in &mut items {
        it.via
            .retain(|s| !matches!(s, Src::Item(j) if !local.contains_key(j)));
    }
    // Innermost first: an item after every item it names (items that name
    // each other share a depth).
    let edges: Vec<Vec<usize>> = items
        .iter()
        .map(|it| {
            it.via
                .iter()
                .filter_map(|s| match s {
                    Src::Item(j) => local.get(j).copied(),
                    _ => None,
                })
                .collect()
        })
        .collect();
    for group in index::components(&edges) {
        let depth = group
            .iter()
            .flat_map(|&n| edges[n].iter())
            .filter(|m| !group.contains(m))
            .map(|&m| items[m].depth + 1)
            .max()
            .unwrap_or(1);
        for &n in &group {
            items[n].depth = depth;
        }
    }
    // What's under each item: the changes it's on the list for, directly
    // or through other items. Its mark holds while they stay the same.
    let identity = |s: &Src| -> Vec<String> {
        match s {
            Src::Root(r) => {
                let d = roots[*r].def;
                vec![format!(
                    "{} {} {} {}",
                    d.key, roots[*r].change, d.body_hash, d.signature_hash
                )]
            }
            Src::Dep(i) => deps.reached[*i]
                .1
                .iter()
                .map(|&c| {
                    let ch = &deps.changes[c];
                    format!(
                        "dep {} {} {} {}",
                        ch.def.key, ch.change, ch.def.body_hash, ch.def.signature_hash
                    )
                })
                .collect(),
            Src::Item(_) => Vec::new(),
        }
    };
    for n in 0..items.len() {
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut under: BTreeSet<String> = BTreeSet::new();
        let mut work = vec![n];
        while let Some(m) = work.pop() {
            if !seen.insert(m) {
                continue;
            }
            for s in &items[m].via {
                match s {
                    Src::Item(j) => work.extend(local.get(j).copied()),
                    _ => {
                        under.extend(identity(s));
                    }
                }
            }
        }
        let parts: Vec<&str> = std::iter::once("under")
            .chain(under.iter().map(String::as_str))
            .collect();
        items[n].under_hash = index::hash(&parts);
    }
    items.sort_by(|a, b| {
        let (x, y) = (&cur[a.def], &cur[b.def]);
        (a.depth, &x.file, x.bytes.0, x.span, &x.key)
            .cmp(&(b.depth, &y.file, y.bytes.0, y.span, &y.key))
    });

    // The tests that reach each item: those whose code names it, directly
    // or not (a call through a parent's method reaching its overrides), and
    // those `rain test --cached` recorded it among the inputs of.
    let mut by_dep: BTreeMap<Dep, Vec<usize>> = BTreeMap::new();
    for (i, x) in cur.iter().enumerate() {
        for t in targets_of(x, &types) {
            by_dep.entry(t).or_default().push(i);
        }
    }
    let wanted: BTreeMap<usize, Vec<usize>> = {
        let mut m: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (n, it) in items.iter().enumerate() {
            m.entry(it.def).or_default().push(n);
        }
        m
    };
    let root_at: BTreeSet<usize> = cur
        .iter()
        .enumerate()
        .filter(|(_, x)| root_keys.contains_key(x.key.as_str()))
        .map(|(i, _)| i)
        .collect();
    let key_at: BTreeMap<&str, usize> = cur
        .iter()
        .enumerate()
        .map(|(i, x)| (x.key.as_str(), i))
        .collect();
    // Tests by key: the drop's own (in the index), and those of its
    // `test/` folder's drop, known only from `rain test --cached`'s records.
    let mut item_tests: Vec<BTreeSet<&str>> = vec![BTreeSet::new(); items.len()];
    let mut all_tests: BTreeSet<&str> = BTreeSet::new();
    for (t, test) in cur.iter().enumerate().filter(|(_, x)| is_test(&x.kind)) {
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut work = vec![t];
        while let Some(i) = work.pop() {
            if !seen.insert(i) {
                continue;
            }
            for x in &cur[i].deps {
                work.extend(by_dep.get(x).into_iter().flatten());
            }
        }
        for i in seen {
            if let Some(ns) = wanted.get(&i) {
                for &n in ns {
                    item_tests[n].insert(&test.key);
                }
                all_tests.insert(&test.key);
            }
            if root_at.contains(&i) && i != t {
                all_tests.insert(&test.key);
            }
        }
    }
    for (test, input) in test_inputs {
        let key = input
            .strip_prefix("type ")
            .or_else(|| input.strip_prefix("const "))
            .unwrap_or(input);
        let Some(&i) = key_at.get(key) else {
            continue;
        };
        if let Some(ns) = wanted.get(&i) {
            for &n in ns {
                item_tests[n].insert(test);
            }
            all_tests.insert(test);
        }
        if root_at.contains(&i) {
            all_tests.insert(test);
        }
    }
    // The drop's own tests in file order, then others by key.
    let in_order = |set: &BTreeSet<&str>| -> Vec<String> {
        let mut v: Vec<&str> = set.iter().copied().collect();
        let place = |k: &str| match key_at.get(k) {
            Some(&i) => (0, cur[i].file.clone(), cur[i].bytes.0),
            None => (1, String::new(), 0),
        };
        v.sort_by(|a, b| (place(a), *a).cmp(&(place(b), *b)));
        v.into_iter().map(str::to_string).collect()
    };
    for (it, ts) in items.iter_mut().zip(&item_tests) {
        it.tests = in_order(ts);
    }
    List {
        roots,
        deps,
        items,
        tests: in_order(&all_tests),
    }
}

fn span_json(d: &Def) -> Value {
    json!({"line": d.span.0, "col": d.span.1, "end_line": d.span.2, "end_col": d.span.3})
}

fn at(d: &Def) -> String {
    format!("{}:{}:{}", d.file, d.span.0, d.span.1)
}

/// Where the list starts, as stored.
struct Since {
    from: String,
    snapshot: Option<String>,
    started: bool,
}

/// `rain ripple [PATH]`.
pub fn run(path: &Path, opts: &Options) -> Result<Outcome, String> {
    if !index::enabled() {
        return Err(
            "`rain ripple` works from the definition index, which RAIN_INDEX=0 turns off; run it without RAIN_INDEX=0".into(),
        );
    }
    // An export to import is read (and refused if it's bad) before
    // anything is written.
    let import = opts.import.as_deref().map(read_export).transpose()?;
    // `--since` given an export: read (and refused if it's bad) now too.
    let since_export = opts
        .since
        .as_deref()
        .and_then(export_in)
        .transpose()
        .map_err(|why| format!("{why}; nothing was changed"))?;
    let idx_file = index::db_path(path);
    let had_index = idx_file.exists();
    if let Err(errors) = crate::check_quietly(path) {
        return Err(format!(
            "{errors}error: `rain ripple` lists what to review once the drop checks cleanly; fix these first (a changed signature shows up here, as errors where it's used), then run it again\n"
        ));
    }
    let idx = index::open_write(&idx_file).map_err(|e| {
        format!("the definition index couldn't be opened ({e}); run `rain ripple` again")
    })?;
    let cur = index::read_defs(&idx).map_err(|e| e.to_string())?;
    if index::meta(&idx, "inputs").is_none() {
        return Err(
            "the definition index couldn't be written (another `rain` held it); run `rain ripple` again".into(),
        );
    }
    let drop_name = index::meta(&idx, "drop").unwrap_or_default();
    let cur_drops_text = index::meta(&idx, "drops").unwrap_or_default();
    let cur_drops = parse_drops(&cur_drops_text);
    let cur_versions = index::read_dep_versions(&idx, "");
    let test_inputs: Vec<(String, String)> = {
        let mut q = idx
            .prepare("SELECT DISTINCT test, input FROM test_inputs ORDER BY test, input")
            .map_err(|e| e.to_string())?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
            .map_err(|e| e.to_string())?
    };

    let store_file = store_path(&idx_file);
    let mut store =
        open_store(&store_file).map_err(|e| format!("{}: {e}", crate::display(&store_file)))?;
    let tx = store
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let e = |e: rusqlite::Error| e.to_string();
    let mut notes: Vec<String> = Vec::new();
    let mut took_previous = false;
    let mut imported_start = false;
    if let Some(ex) = &import {
        if ex.drop != drop_name {
            return Err(format!(
                "that's an export of drop `{}`; this is drop `{drop_name}`",
                ex.drop
            ));
        }
        // No list yet, or nothing on it: it starts where the exported one
        // did.
        let empty = meta(&tx, "since").is_none()
            || start_is(&tx, &cur, &cur_versions, &cur_drops_text).map_err(e)?;
        if empty && opts.since.is_none() {
            take_export_start(&tx, &idx, &cur, &cur_versions, ex, true).map_err(e)?;
            took_previous = true;
            imported_start = true;
        }
        let added = merge_marks(&tx, ex).map_err(e)?;
        notes.push(format!(
            "imported {} marks ({added} new){}",
            ex.marks.len(),
            if imported_start {
                "; the list starts where the exported one did"
            } else {
                "; the list's start was kept (it had one already)"
            }
        ));
    }
    // A dependency drop with no start says so in a note, unless the start
    // is an export's put onto this code (`--since EXPORT`): a drop it has
    // no rows for was the same as the code then, so from now is right.
    let mut quiet_fresh = false;
    let (base, base_drops, mut since) = if let Some(ex) = &since_export {
        // The list starts where the exported one did, put onto the code
        // as it is now: what had changed then is still listed, everything
        // else starts as it is (a list is carried across a
        // sync this way: docs/ripple.md, "Across a sync").
        if ex.drop != drop_name {
            return Err(format!(
                "that's an export of drop `{}`; this is drop `{drop_name}`",
                ex.drop
            ));
        }
        take_export_start(&tx, &idx, &cur, &cur_versions, ex, false).map_err(e)?;
        let added = merge_marks(&tx, ex).map_err(e)?;
        if added > 0 {
            notes.push(format!("{added} marks from the export were new"));
        }
        // `since` stays the exported list's (where it started is where
        // this one starts), not the file's, which may be temporary.
        took_previous = true;
        quiet_fresh = true;
        let defs = read_start(&tx).map_err(e)?;
        let since = Since {
            from: ex.since_from.clone(),
            snapshot: ex.snapshot.clone(),
            started: true,
        };
        (defs, ex.drops.clone(), since)
    } else if let Some(file) = &opts.since {
        let (_, defs) = index::read_listing(file)?;
        let snap = index::open_read(file);
        let drops = snap.as_ref().and_then(|db| index::meta(db, "drops"));
        // Its dependency drops' definitions, if it has them.
        let snap_versions = snap
            .as_ref()
            .map(|db| index::read_dep_versions(db, ""))
            .unwrap_or_default();
        tx.execute("DELETE FROM start_dep_drops", []).map_err(e)?;
        if let Some(db) = &snap {
            sync_start_deps(&tx, &snap_versions, &|n| dep_defs_of(db, "", n)).map_err(e)?;
        }
        if drops.is_none() {
            notes.push(format!(
                "{} doesn't record the dependency drops' hashes, so changes inside them aren't listed",
                file.to_string_lossy()
            ));
        }
        write_start(&tx, &defs).map_err(e)?;
        set_meta(&tx, "since", "snapshot").map_err(e)?;
        set_meta(&tx, "snapshot", &file.to_string_lossy()).map_err(e)?;
        set_meta(&tx, "drops", drops.as_deref().unwrap_or("?")).map_err(e)?;
        let since = Since {
            from: "snapshot".into(),
            snapshot: Some(file.to_string_lossy().into_owned()),
            started: true,
        };
        (defs, drops, since)
    } else if let Some(from) = meta(&tx, "since") {
        let defs = read_start(&tx).map_err(e)?;
        let drops = meta(&tx, "drops").filter(|d| d != "?");
        let since = Since {
            snapshot: meta(&tx, "snapshot").filter(|_| from == "snapshot"),
            from,
            started: false,
        };
        (defs, drops, since)
    } else {
        // The first list of this drop: from the versions the index kept
        // from before the changes since it was made.
        let defs = from_previous(&idx, &cur).map_err(e)?;
        let drops = index::meta(&idx, "previous_drops").or_else(|| Some(cur_drops_text.clone()));
        // The dependency drops' definitions as the index kept them from
        // before they changed.
        let kept = index::read_dep_versions(&idx, "previous_");
        let mut versions = cur_versions.clone();
        versions.extend(kept.clone());
        tx.execute("DELETE FROM start_dep_drops", []).map_err(e)?;
        sync_start_deps(&tx, &versions, &|n| {
            dep_defs_of(
                &idx,
                if kept.contains_key(n) {
                    "previous_"
                } else {
                    ""
                },
                n,
            )
        })
        .map_err(e)?;
        if !had_index {
            notes.push(
                "there was no definition index before this check (deleted, trimmed or never built), so nothing earlier is known: the list starts here; `rain ripple --since SNAPSHOT` starts from a snapshot".into(),
            );
        }
        write_start(&tx, &defs).map_err(e)?;
        set_meta(&tx, "since", "index").map_err(e)?;
        tx.execute("DELETE FROM meta WHERE key = 'snapshot'", [])
            .map_err(e)?;
        set_meta(&tx, "drops", drops.as_deref().unwrap_or("?")).map_err(e)?;
        took_previous = true;
        let since = Since {
            from: "index".into(),
            snapshot: None,
            started: true,
        };
        (defs, drops, since)
    };
    since.started |= imported_start;
    set_meta(&tx, "drop", &drop_name).map_err(e)?;
    let base_drops = base_drops.map(|t| parse_drops(&t));
    // A dependency drop the list has no start for (a list from before
    // Rain kept dependency drops' definitions, or an export without its
    // rows) starts from now: nothing is listed for it this time. A note
    // says so when its source changed since the list's start (a drop
    // added since then needs none: the code that uses it changed).
    let mut base_versions = index::read_dep_versions(&tx, "start_");
    let mut fresh: Vec<&str> = Vec::new();
    for (n, v) in &cur_versions {
        if base_versions.contains_key(n) {
            continue;
        }
        index::write_dep_drop(&tx, "start_", n, v, &dep_defs_of(&idx, "", n).map_err(e)?)
            .map_err(e)?;
        base_versions.insert(n.clone(), v.clone());
        let was = base_drops.as_ref().and_then(|b| b.get(n));
        if was.is_some_and(|h| cur_drops.get(n) != Some(h)) {
            fresh.push(n);
        }
    }
    if !fresh.is_empty() && !quiet_fresh {
        notes.push(format!(
            "the list didn't know {}'s definitions at its start (it began before Rain kept them), so changes there until now aren't listed; they're followed from now",
            fresh
                .iter()
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    // Dependency drops, definition by definition.
    let changed_drops: BTreeSet<String> = cur_versions
        .iter()
        .filter(|(n, v)| base_versions.get(*n).is_some_and(|b| b != *v))
        .map(|(n, _)| n.clone())
        .collect();
    let deps = if changed_drops.is_empty() {
        Deps::default()
    } else {
        let base_defs = index::read_dep_defs(&tx, "start_", &changed_drops).map_err(e)?;
        let all: BTreeSet<String> = cur_versions.keys().cloned().collect();
        let cur_defs = index::read_dep_defs(&idx, "", &all).map_err(e)?;
        dep_changes(&base_defs, cur_defs, &changed_drops)
    };
    let list = compute(&base, &cur, &deps, &test_inputs);

    // Marks.
    let marks: BTreeSet<(String, String, String)> = {
        let mut q = tx
            .prepare("SELECT key, item_hash, under_hash FROM marks")
            .map_err(e)?;
        q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .and_then(|rows| rows.collect::<rusqlite::Result<BTreeSet<_>>>())
            .map_err(e)?
    };
    let mark_of = |it: &Item| {
        (
            cur[it.def].key.clone(),
            it.item_hash.clone(),
            it.under_hash.clone(),
        )
    };
    let mut done: Vec<bool> = list
        .items
        .iter()
        .map(|it| marks.contains(&mark_of(it)))
        .collect();
    let mut checked: Vec<usize> = Vec::new();
    let matches = |it: &Item, name: &str| {
        let d = &cur[it.def];
        d.name == name || d.key == name || d.key == format!("{}|{name}", d.drop)
    };
    for name in &opts.done {
        let hits: Vec<usize> = (0..list.items.len())
            .filter(|&n| matches(&list.items[n], name))
            .collect();
        let open: Vec<usize> = hits.iter().copied().filter(|&n| !done[n]).collect();
        match (hits.len(), open.len()) {
            (0, _) => {
                return Err(format!(
                    "`{name}` isn't on the list; `rain ripple` shows what's on it (names as `rain query definitions` gives them, or keys)"
                ));
            }
            (_, 0) => notes.push(format!("`{name}` was checked off already")),
            (_, 1) => checked.push(open[0]),
            _ => {
                let keys: Vec<&str> = open
                    .iter()
                    .map(|&n| cur[list.items[n].def].key.as_str())
                    .collect();
                return Err(format!(
                    "`{name}` is {} items: {}; give a key",
                    keys.len(),
                    keys.join(", ")
                ));
            }
        }
    }
    if opts.done_all {
        checked.extend((0..list.items.len()).filter(|&n| !done[n]));
    }
    checked.sort_unstable();
    checked.dedup();
    for &n in &checked {
        let (k, i, u) = mark_of(&list.items[n]);
        tx.execute(
            "INSERT OR IGNORE INTO marks (key, item_hash, under_hash) VALUES (?1, ?2, ?3)",
            params![k, i, u],
        )
        .map_err(e)?;
        done[n] = true;
    }
    // Nothing left to review: the list starts again from here.
    let caught_up = done.iter().all(|d| *d);
    if caught_up {
        write_start(&tx, &cur).map_err(e)?;
        set_meta(&tx, "since", "review").map_err(e)?;
        tx.execute("DELETE FROM meta WHERE key = 'snapshot'", [])
            .map_err(e)?;
        set_meta(&tx, "drops", &cur_drops_text).map_err(e)?;
        sync_start_deps(&tx, &cur_versions, &|n| dep_defs_of(&idx, "", n)).map_err(e)?;
        // The marks of the last list that caught up with items on it are
        // kept (older ones go): an export still says what was reviewed,
        // and another folder whose list has the same items checks them
        // off on import.
        if !list.items.is_empty() {
            tx.execute("DELETE FROM marks", []).map_err(e)?;
        }
        for it in &list.items {
            let (k, i, u) = mark_of(it);
            tx.execute(
                "INSERT OR IGNORE INTO marks (key, item_hash, under_hash) VALUES (?1, ?2, ?3)",
                params![k, i, u],
            )
            .map_err(e)?;
        }
    }
    tx.commit().map_err(e)?;
    if took_previous || caught_up {
        clear_previous(&idx);
    }
    let open = done.iter().filter(|d| !**d).count();
    if opts.export {
        let text = export_json(&store, &drop_name, &cur, &cur_versions, &list, &done).map_err(e)?;
        return Ok(Outcome { text, open });
    }

    let out = Out {
        drop: &drop_name,
        cur: &cur,
        list: &list,
        done: &done,
        checked: &checked,
        since: &since,
        notes: &notes,
        caught_up,
        asked_done: !opts.done.is_empty() || opts.done_all,
    };
    Ok(Outcome {
        text: if opts.json { out.json() } else { out.text() },
        open,
    })
}

/// The export's format version (docs/ripple.md, "Export and import").
const EXPORT_VERSION: u64 = 1;

/// The largest export `--import` reads.
const EXPORT_LIMIT: u64 = 32 << 20;

/// An export as read: where the list started (only what differs from the
/// code at the time of the export) and its marks.
#[derive(Debug, PartialEq)]
pub(crate) struct Export {
    drop: String,
    /// `index`, `snapshot` or `review`.
    since_from: String,
    snapshot: Option<String>,
    /// The dependency drops' source hashes at the start (`name hash`
    /// lines), if known.
    drops: Option<String>,
    /// The start's rows that differ from the code then (or that it had and
    /// the code didn't).
    start_changed: Vec<Def>,
    /// Keys the code had then and the start didn't.
    start_absent: Vec<String>,
    /// Each dependency drop's version at the start.
    dep_versions: BTreeMap<String, String>,
    /// The start's rows of the dependency drops whose version differed
    /// from the code's then.
    dep_defs: Vec<Def>,
    /// Marks: key, item hash, under hash.
    marks: Vec<(String, String, String)>,
}

/// The export of the list as it is after this run: its start, as what
/// differs from `cur` (and `cur_versions`), its marks, and its items.
fn export_json(
    store: &Connection,
    drop: &str,
    cur: &[Def],
    cur_versions: &BTreeMap<String, String>,
    list: &List,
    done: &[bool],
) -> rusqlite::Result<String> {
    let start = read_start(store)?;
    let cur_by: BTreeMap<&str, &Def> = cur.iter().map(|d| (d.key.as_str(), d)).collect();
    let start_keys: BTreeSet<&str> = start.iter().map(|d| d.key.as_str()).collect();
    // What the list reads of a row. Not its definition hash: that changes
    // in every definition above a change, which the list works out again,
    // and a row put back on import with an old one would make a sync's
    // incoming change to such a definition look like this list's own
    // (except for the list's own items, below).
    let same = |a: &Def, b: &Def| {
        (
            &a.name,
            &a.kind,
            &a.body_hash,
            &a.signature_hash,
            &a.contract_hash,
            &a.deps,
        ) == (
            &b.name,
            &b.kind,
            &b.body_hash,
            &b.signature_hash,
            &b.contract_hash,
            &b.deps,
        )
    };
    // The list's own items keep their start rows whatever changed (so one
    // edited since still says so where the export is imported).
    let item_keys: BTreeSet<&str> = list
        .items
        .iter()
        .map(|it| cur[it.def].key.as_str())
        .collect();
    let changed: Vec<Value> = start
        .iter()
        .filter(|d| {
            cur_by.get(d.key.as_str()).is_none_or(|c| {
                !same(d, c)
                    || (item_keys.contains(d.key.as_str())
                        && d.definition_hash != c.definition_hash)
            })
        })
        .map(index::def_json)
        .collect();
    let absent: Vec<&str> = cur
        .iter()
        .map(|d| d.key.as_str())
        .filter(|k| !start_keys.contains(k))
        .collect();
    let dep_versions = index::read_dep_versions(store, "start_");
    let differ: BTreeSet<String> = dep_versions
        .iter()
        .filter(|(n, v)| cur_versions.get(*n) != Some(*v))
        .map(|(n, _)| n.clone())
        .collect();
    let dep_defs: Vec<Value> = index::read_dep_defs(store, "start_", &differ)?
        .iter()
        .map(index::def_json)
        .collect();
    let marks: Vec<Value> = {
        let mut q = store.prepare(
            "SELECT key, item_hash, under_hash FROM marks ORDER BY key, item_hash, under_hash",
        )?;
        q.query_map([], |r| {
            Ok(json!({"key": r.get::<_, String>(0)?, "item_hash": r.get::<_, String>(1)?, "under_hash": r.get::<_, String>(2)?}))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let from = meta(store, "since").unwrap_or_else(|| "index".into());
    let items: Vec<Value> = list
        .items
        .iter()
        .zip(done)
        .map(|(it, d)| json!({"key": cur[it.def].key, "name": cur[it.def].name, "done": d}))
        .collect();
    let v = json!({
        "format": "rain-ripple-export",
        "version": EXPORT_VERSION,
        "drop": drop,
        "since": {
            "from": from,
            "snapshot": meta(store, "snapshot").filter(|_| from == "snapshot"),
        },
        "drops": meta(store, "drops").filter(|d| d != "?"),
        "start": {"changed": changed, "absent": absent},
        "dep_drops": dep_versions,
        "dep_definitions": dep_defs,
        "marks": marks,
        "items": items,
        "summary": {"items": done.len(), "done": done.iter().filter(|d| **d).count()},
    });
    Ok(format!("{v}\n"))
}

/// Reads an export from `path` (`-`: standard input), at most
/// [`EXPORT_LIMIT`] bytes.
fn read_export(path: &Path) -> Result<Export, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    let name = crate::display(path);
    let read = if path.as_os_str() == "-" {
        std::io::stdin()
            .take(EXPORT_LIMIT + 1)
            .read_to_end(&mut bytes)
    } else {
        std::fs::File::open(path).and_then(|f| f.take(EXPORT_LIMIT + 1).read_to_end(&mut bytes))
    };
    read.map_err(|e| format!("{name}: {e}"))?;
    if bytes.len() as u64 > EXPORT_LIMIT {
        return Err(format!(
            "{name} is larger than an export can be ({} MiB)",
            EXPORT_LIMIT >> 20
        ));
    }
    parse_export(&bytes).map_err(|why| format!("{name}: {why}; nothing was imported"))
}

/// A string field of an export: present, of at most 4096 bytes, without
/// tabs, newlines or NULs (keys and names never have them).
fn field(v: &Value, what: &str) -> Result<String, String> {
    let s = v
        .as_str()
        .ok_or_else(|| format!("`{what}` isn't a string"))?;
    if s.len() > 4096 || s.contains(['\t', '\n', '\0']) {
        return Err(format!("`{what}` isn't a key, name or hash"));
    }
    Ok(s.to_string())
}

/// Definition rows of an export, each checked as [`field`] checks one.
fn rows(v: &Value, what: &str) -> Result<Vec<Def>, String> {
    let arr = v
        .as_array()
        .ok_or_else(|| format!("`{what}` isn't a list"))?;
    let mut out = Vec::with_capacity(arr.len().min(1 << 16));
    for x in arr {
        let d = index::def_from_json(x)
            .ok_or_else(|| format!("a row of `{what}` isn't a definition"))?;
        for (s, w) in [
            (&d.key, "key"),
            (&d.name, "name"),
            (&d.kind, "kind"),
            (&d.drop, "drop"),
            (&d.file, "file"),
            (&d.body_hash, "body_hash"),
            (&d.signature_hash, "signature_hash"),
            (&d.definition_hash, "definition_hash"),
        ] {
            field(&Value::String(s.clone()), w)?;
        }
        for dep in &d.deps {
            for s in [&dep.drop, &dep.kind, &dep.name] {
                field(&Value::String(s.clone()), "dependencies")?;
            }
        }
        out.push(d);
    }
    Ok(out)
}

/// Parses an export (docs/ripple.md, "Export and import"), refusing
/// anything that isn't one of this version. Never panics.
pub(crate) fn parse_export(bytes: &[u8]) -> Result<Export, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| format!("not JSON ({e})"))?;
    if v["format"] != "rain-ripple-export" {
        return Err("not a `rain ripple --export`".into());
    }
    if v["version"].as_u64() != Some(EXPORT_VERSION) {
        return Err(format!(
            "an export of version {}; this compiler reads version {EXPORT_VERSION}",
            v["version"]
        ));
    }
    let since_from = field(&v["since"]["from"], "since.from")?;
    if !matches!(since_from.as_str(), "index" | "snapshot" | "review") {
        return Err(format!("`since.from` is `{since_from}`"));
    }
    let snapshot = match &v["since"]["snapshot"] {
        Value::Null => None,
        x => Some(
            x.as_str()
                .filter(|s| s.len() <= 4096)
                .ok_or("`since.snapshot` isn't a path")?
                .to_string(),
        ),
    };
    let drops = match &v["drops"] {
        Value::Null => None,
        x => {
            let s = x.as_str().ok_or("`drops` isn't text")?;
            if s.len() > 1 << 20 || s.contains(['\t', '\0']) {
                return Err("`drops` isn't drops' names and hashes".into());
            }
            Some(s.to_string())
        }
    };
    let start_absent = v["start"]["absent"]
        .as_array()
        .ok_or("`start.absent` isn't a list")?
        .iter()
        .map(|k| field(k, "start.absent"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut dep_versions = BTreeMap::new();
    for (n, ver) in v["dep_drops"]
        .as_object()
        .ok_or("`dep_drops` isn't an object")?
    {
        dep_versions.insert(
            field(&Value::String(n.clone()), "dep_drops")?,
            field(ver, "dep_drops")?,
        );
    }
    let mut marks = Vec::new();
    for m in v["marks"].as_array().ok_or("`marks` isn't a list")? {
        marks.push((
            field(&m["key"], "marks.key")?,
            field(&m["item_hash"], "marks.item_hash")?,
            field(&m["under_hash"], "marks.under_hash")?,
        ));
    }
    Ok(Export {
        drop: field(&v["drop"], "drop")?,
        since_from,
        snapshot,
        drops,
        start_changed: rows(&v["start"]["changed"], "start.changed")?,
        start_absent,
        dep_versions,
        dep_defs: rows(&v["dep_definitions"], "dep_definitions")?,
        marks,
    })
}

/// How the text names a dependency drop's definition: its key without the
/// drop (`Geo.dist/1`, as `--done` would take it in that drop).
fn dep_label(d: &Def) -> String {
    d.key
        .strip_prefix(&format!("{}|", d.drop))
        .unwrap_or(&d.key)
        .to_string()
}

/// What `run` found, to print.
struct Out<'a> {
    drop: &'a str,
    cur: &'a [Def],
    list: &'a List<'a>,
    done: &'a [bool],
    checked: &'a [usize],
    since: &'a Since,
    notes: &'a [String],
    caught_up: bool,
    asked_done: bool,
}

impl Out<'_> {
    /// How the text names `d`: its name, or for one of several of that
    /// name (overloads), its key without the drop (`Fs.join/3`), which
    /// `--done` takes too.
    fn label(&self, d: &Def) -> String {
        if self.cur.iter().filter(|x| x.name == d.name).count() > 1 {
            d.key
                .strip_prefix(&format!("{}|", d.drop))
                .unwrap_or(&d.key)
                .to_string()
        } else {
            d.name.clone()
        }
    }

    fn src_name(&self, s: &Src) -> String {
        match s {
            Src::Root(r) => self.label(self.list.roots[*r].def),
            Src::Item(i) => self.label(&self.cur[*i]),
            Src::Dep(i) => {
                let d = &self.list.deps.reached[*i].0;
                format!("{} ({})", dep_label(d), d.drop)
            }
        }
    }

    /// An item's `via`, each name once (an edited item is a change and an
    /// item), sorted.
    fn via(&self, it: &Item) -> Vec<Value> {
        let mut seen: BTreeMap<String, Value> = BTreeMap::new();
        for s in &it.via {
            let (k, v) = match s {
                Src::Root(r) => {
                    let d = self.list.roots[*r].def;
                    (d.key.clone(), json!({"key": d.key, "name": d.name}))
                }
                Src::Item(i) => {
                    let d = &self.cur[*i];
                    (d.key.clone(), json!({"key": d.key, "name": d.name}))
                }
                Src::Dep(i) => {
                    let d = &self.list.deps.reached[*i].0;
                    (
                        d.key.clone(),
                        json!({"key": d.key, "name": d.name, "drop": d.drop}),
                    )
                }
            };
            seen.entry(k).or_insert(v);
        }
        seen.into_values().collect()
    }

    /// A test by key: its name and place if it's one of the drop's own,
    /// else the name from its key (`reflect_test|test "x"`).
    fn test_name<'k>(&'k self, key: &'k str) -> &'k str {
        match self.cur.iter().find(|d| d.key == key) {
            Some(d) => &d.name,
            None => key.split_once('|').map_or(key, |(_, n)| n),
        }
    }

    /// The first `most` tests' names, and how many more (all of them are
    /// in the JSON).
    fn some_tests(&self, keys: &[String], most: usize) -> String {
        let mut names: Vec<&str> = keys.iter().take(most).map(|k| self.test_name(k)).collect();
        let more = keys.len().saturating_sub(most);
        let tail = format!("and {more} more");
        if more > 0 {
            names.push(&tail);
        }
        names.join(", ")
    }

    fn test_json(&self, key: &str) -> Value {
        match self.cur.iter().find(|d| d.key == key) {
            Some(d) => json!({"key": d.key, "name": d.name, "file": d.file, "line": d.span.0}),
            None => json!({"key": key, "name": self.test_name(key), "file": null, "line": null}),
        }
    }

    fn item_json(&self, it: &Item) -> Value {
        let d = &self.cur[it.def];
        json!({
            "key": d.key, "name": d.name, "kind": d.kind, "file": d.file,
            "span": span_json(d),
            "reason": it.reason,
            "depth": it.depth,
            "via": self.via(it),
            "edited": it.edited,
            "tests": it.tests.iter().map(|t| self.test_json(t)).collect::<Vec<_>>(),
        })
    }

    /// `drops_changed`: each dependency drop with a changed definition.
    fn drops_json(&self) -> Vec<Value> {
        let mut out: BTreeMap<String, Value> = BTreeMap::new();
        for c in &self.list.deps.changes {
            let d = &c.def;
            let v = out
                .entry(d.drop.clone())
                .or_insert_with(|| json!({"drop": d.drop, "changed": []}));
            if let Some(a) = v["changed"].as_array_mut() {
                a.push(json!({
                    "key": d.key, "name": d.name, "kind": d.kind, "file": d.file,
                    "span": span_json(d), "change": c.change,
                }));
            }
        }
        out.into_values().collect()
    }

    fn json(&self) -> String {
        let pick = |want: bool| -> Vec<Value> {
            self.list
                .items
                .iter()
                .zip(self.done)
                .filter(|(_, d)| **d == want)
                .map(|(it, _)| self.item_json(it))
                .collect()
        };
        let mut v = json!({
            "version": 1,
            "format": "rain-ripple",
            "drop": self.drop,
            "since": {"from": self.since.from, "snapshot": self.since.snapshot, "started": self.since.started},
            "notes": self.notes,
            "changed": self.list.roots.iter().map(|r| json!({
                "key": r.def.key, "name": r.def.name, "kind": r.def.kind, "file": r.def.file,
                "span": span_json(r.def), "change": r.change,
            })).collect::<Vec<_>>(),
            "drops_changed": self.drops_json(),
            "items": pick(false),
            "done": pick(true),
            "tests": self.list.tests.iter().map(|t| self.test_json(t)).collect::<Vec<_>>(),
            "caught_up": self.caught_up,
        });
        if self.asked_done {
            v["checked_off"] = self
                .checked
                .iter()
                .map(|&n| {
                    let d = &self.cur[self.list.items[n].def];
                    json!({"key": d.key, "name": d.name})
                })
                .collect();
        }
        format!("{v}\n")
    }

    fn text(&self) -> String {
        let mut out = String::new();
        for n in self.notes {
            out.push_str(&format!("note: {n}\n"));
        }
        for &n in self.checked {
            out.push_str(&format!(
                "checked off {}\n",
                self.label(&self.cur[self.list.items[n].def])
            ));
        }
        let since = match self.since.from.as_str() {
            "snapshot" => format!(
                "since snapshot {}",
                self.since.snapshot.as_deref().unwrap_or("?")
            ),
            "index" => "since the index was made or a list last caught up".into(),
            _ => "since everything was last reviewed".into(),
        };
        let open: Vec<&Item> = self
            .list
            .items
            .iter()
            .zip(self.done)
            .filter(|(_, d)| !**d)
            .map(|(it, _)| it)
            .collect();
        let closed: Vec<&Item> = self
            .list
            .items
            .iter()
            .zip(self.done)
            .filter(|(_, d)| **d)
            .map(|(it, _)| it)
            .collect();
        let changes = self.list.roots.len() + self.list.deps.changes.len();
        if changes == 0 && self.list.items.is_empty() {
            out.push_str(&format!("nothing changed {since}; nothing to review\n"));
            return out;
        }
        out.push_str(&format!(
            "{since}: {changes} changed, {} to review, {} done\n",
            open.len(),
            closed.len()
        ));
        out.push_str("changed:\n");
        let width = self
            .list
            .roots
            .iter()
            .map(|r| self.label(r.def).len())
            .chain(
                self.list
                    .deps
                    .changes
                    .iter()
                    .map(|c| dep_label(&c.def).len()),
            )
            .max()
            .unwrap_or(0);
        for r in &self.list.roots {
            out.push_str(&format!(
                "  {:width$}  {}  {}\n",
                self.label(r.def),
                r.change,
                at(r.def)
            ));
        }
        let mut in_drop = "";
        for c in &self.list.deps.changes {
            if c.def.drop != in_drop {
                in_drop = &c.def.drop;
                out.push_str(&format!("  in drop `{in_drop}`:\n"));
            }
            out.push_str(&format!(
                "    {:width$}  {}  {}\n",
                dep_label(&c.def),
                c.change,
                at(&c.def)
            ));
        }
        if open.is_empty() {
            out.push_str(if self.list.items.is_empty() {
                "nothing to review: nothing depends on what changed\n"
            } else {
                "nothing left to review\n"
            });
        } else {
            let direct = open.iter().filter(|it| it.depth == 1).count();
            out.push_str(&format!(
                "to review, innermost first ({direct} next to a change, {} further out):\n",
                open.len() - direct
            ));
            let width = open
                .iter()
                .map(|it| self.label(&self.cur[it.def]).len())
                .max()
                .unwrap_or(0);
            for it in &open {
                let d = &self.cur[it.def];
                let mut via: Vec<String> = Vec::new();
                for s in &it.via {
                    let n = self.src_name(s);
                    if !via.contains(&n) {
                        via.push(n);
                    }
                }
                let name = self.label(d);
                let edited = if it.edited { " (edited too)" } else { "" };
                out.push_str(&format!(
                    "  {:width$}  {:10}  {}  uses {}{edited}\n",
                    name,
                    it.reason,
                    at(d),
                    via.join(", ")
                ));
                if !it.tests.is_empty() {
                    out.push_str(&format!(
                        "  {:width$}  tests: {}\n",
                        "",
                        self.some_tests(&it.tests, 4)
                    ));
                }
            }
        }
        if !closed.is_empty() {
            let names: Vec<String> = closed
                .iter()
                .map(|it| self.label(&self.cur[it.def]))
                .collect();
            out.push_str(&format!("{} done: {}\n", closed.len(), names.join(", ")));
        }
        if !self.list.tests.is_empty() {
            out.push_str(&format!(
                "tests to run first: {}\n",
                self.some_tests(&self.list.tests, 12)
            ));
        }
        let reasons: BTreeSet<&str> = open.iter().map(|it| it.reason).collect();
        for r in reasons {
            out.push_str(match r {
                "signature" => "signature: something it uses changed its signature; the checker flags uses that no longer fit, so look for ones that still check but mean something else\n",
                "review" => "review: something under it changed its body; it still checks, so look at what it relies on (units, edge cases, panics)\n",
                "contract" => "contract: something it uses changed its `expects`, `ensures` or `invariant`; check its calls still meet what's expected now, and that it doesn't rely on a promise that's gone\n",
                _ => "dependency: it uses something in a dependency drop that changed, or that uses what changed there\n",
            });
        }
        if self.caught_up {
            out.push_str("everything is reviewed: the list starts again from here\n");
        } else {
            out.push_str(
                "check an item off with `rain ripple --done NAME` once you've looked at it\n",
            );
        }
        // An imported export's snapshot path and names may hold control
        // characters; shown, not sent to the terminal.
        rain_diagnostics::render::visible(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small export with every part filled in.
    fn sample() -> String {
        let def = |key: &str, drop: &str| {
            json!({
                "key": key, "name": "f", "kind": "def", "drop": drop, "file": "src/f.rn",
                "span": {"line": 1, "col": 1, "end_line": 2, "end_col": 4}, "doc": null,
                "text_hash": "", "body_hash": "aa", "signature_hash": "bb", "definition_hash": "cc",
                "dependencies": [{"drop": "core", "kind": "type", "name": "Int64"}],
            })
        };
        json!({
            "format": "rain-ripple-export", "version": 1, "drop": "shop",
            "since": {"from": "snapshot", "snapshot": "before.db"},
            "drops": "geo 0123",
            "start": {"changed": [def("shop|f/0", "shop")], "absent": ["shop|g/0"]},
            "dep_drops": {"geo": "0123", "core": "4567"},
            "dep_definitions": [def("geo|h/0", "geo")],
            "marks": [{"key": "shop|f/0", "item_hash": "11", "under_hash": "22"}],
            "items": [], "summary": {"items": 0, "done": 0},
        })
        .to_string()
    }

    /// xorshift64*: deterministic, so a failure can be run again.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
    }

    #[test]
    fn the_sample_parses_and_round_trips() {
        let ex = parse_export(sample().as_bytes()).unwrap();
        assert_eq!(ex.drop, "shop");
        assert_eq!(ex.snapshot.as_deref(), Some("before.db"));
        assert_eq!(ex.start_changed.len(), 1);
        assert_eq!(ex.start_absent, ["shop|g/0"]);
        assert_eq!(ex.dep_defs[0].deps[0].name, "Int64");
        assert_eq!(ex.marks, [("shop|f/0".into(), "11".into(), "22".into())]);
        // The same export written again (as `--export` writes rows) reads
        // the same.
        let again = json!({
            "format": "rain-ripple-export", "version": 1, "drop": ex.drop,
            "since": {"from": ex.since_from, "snapshot": ex.snapshot},
            "drops": ex.drops,
            "start": {"changed": ex.start_changed.iter().map(index::def_json).collect::<Vec<_>>(), "absent": ex.start_absent},
            "dep_drops": ex.dep_versions,
            "dep_definitions": ex.dep_defs.iter().map(index::def_json).collect::<Vec<_>>(),
            "marks": ex.marks.iter().map(|(k, i, u)| json!({"key": k, "item_hash": i, "under_hash": u})).collect::<Vec<_>>(),
        });
        assert_eq!(parse_export(again.to_string().as_bytes()).unwrap(), ex);
    }

    #[test]
    fn imports_never_panic_on_damaged_or_random_input() {
        // Property: whatever the bytes, parsing returns (an export or a
        // reason) without panicking; and an export it accepts has only
        // keys, names and hashes without tabs, newlines or NULs.
        let good = sample().into_bytes();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let interesting: &[&[u8]] = &[
            b"\"",
            b"{",
            b"}",
            b"[",
            b"]",
            b"null",
            b"1e999",
            b"-1",
            b"\\t",
            b"\\u0000",
            b"\"version\": 2",
            b"18446744073709551616",
            b"true",
            b",",
            b":",
        ];
        for round in 0..4000 {
            let mut bytes = if round % 4 == 0 {
                (0..rng.below(64)).map(|_| rng.next() as u8).collect()
            } else {
                good.clone()
            };
            for _ in 0..1 + rng.below(4) {
                if bytes.is_empty() {
                    break;
                }
                let at = rng.below(bytes.len());
                match rng.below(4) {
                    0 => bytes[at] = rng.next() as u8,
                    1 => {
                        bytes.truncate(at);
                    }
                    2 => {
                        let s = interesting[rng.below(interesting.len())];
                        bytes.splice(at..at, s.iter().copied());
                    }
                    _ => {
                        let end = (at + rng.below(16)).min(bytes.len());
                        bytes.drain(at..end);
                    }
                }
            }
            if let Ok(ex) = parse_export(&bytes) {
                let ok = |s: &str| !s.contains(['\t', '\n', '\0']);
                assert!(ok(&ex.drop));
                for (k, i, u) in &ex.marks {
                    assert!(ok(k) && ok(i) && ok(u));
                }
                for d in ex.start_changed.iter().chain(&ex.dep_defs) {
                    assert!(ok(&d.key) && ok(&d.name));
                    assert!(d.deps.iter().all(|x| ok(&x.drop) && ok(&x.name)));
                }
            }
        }
    }
}
