//! `rain check`'s cache (SPEC §16, decided for M10): the function bodies
//! an earlier check found clean, so the next check can leave them out.
//!
//! A body is left out when all of these hold:
//!
//! - the program's declarations are the same: every type, signature,
//!   field and constant, each file's requires and each drop's manifest
//!   (the *fingerprint*, positions left out);
//! - its own text is the same;
//! - the bodies of the generic and yielding functions it calls are the
//!   same, and were clean too (they become part of it when lowered);
//! - it had no diagnostics, not even warnings, last time;
//! - if the clone lint (L0010) covers its drop now, it covered it then too
//!   (it leaves out dependencies, and drops that turn it off).
//!
//! Everything else is checked as usual, so a check with the cache reports
//! exactly what a full check would. Return types and block types inferred
//! from bodies are compared after checking; if one changed, the check runs
//! again without the cache.
//!
//! The records and each clean function's checked body
//! (//! `rain check` itself leaves those bodies out)
//!
//! are in the content store
//! ([`crate::store`]), keyed by the drop's fingerprint, the function's key
//! and its text hash: every folder with the same code finds them (phase 2
//! of the plan for Rain and agents). They're written after a check whose
//! program could be lowered. What stays per project is what the last check
//! there saw (`check/ID/<hash of the project's path>.json`: the whole
//! program's fingerprint and each function's text hash), for `rain query
//! affected`.

use crate::caps::{self, Summary, Use};
use crate::drop::Project;
use crate::manifest::Capability;
use rain_diagnostics::{Diagnostic, FileId, SourceMap, Span};
use rain_hir::{FuncBody, FuncId};
use rain_syntax::ast::{self, ExprKind as AK};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Bump when what the cache records, or what makes a body clean, changes.
/// 3: records keep the generic code compiled for the function
/// (`insts`), a function is dirty when lowering or the ownership checker
/// found a problem in its code wherever that problem points, and field
/// defaults count in the fingerprint.
/// 4: records grouped by drop, each group with a fingerprint of its
/// drop's declarations and its dependencies' (interface hashes), so an
/// edit in one drop keeps every other drop's records (docs/interfaces.md);
/// saved bodies name what they refer to; drops read from interface files
/// keep their records there.
/// 5: records keep what each function names (`refs`), so the definition
/// index knows a left-out body's dependencies (docs/index.md).
/// 6: records and bodies in the content store; the project's file keeps
/// only what the last check there saw.
const VERSION: u64 = 6;

/// What the cache remembers about one clean function.
#[derive(Clone)]
pub struct Record {
    /// Hash of its text.
    hash: String,
    /// Generic and yielding functions it calls, by key.
    deps: Vec<String>,
    /// Generic functions whose instances its lowered code reaches, through
    /// calls, interface values, fibers and drops (following instances to
    /// what they reach), by key: lowering it compiles them for its types,
    /// which can find problems their own check doesn't
    /// ([`instance_closures`]).
    insts: Vec<String>,
    /// Capabilities it uses, counting standard library code it calls.
    caps: Vec<Capability>,
    /// Its first use of each capability: the capability, the use's start
    /// and end relative to the function's start, and what it calls.
    uses: Vec<(Capability, u32, u32, String)>,
    /// What it names after name resolution ([`crate::index::func_refs`]):
    /// the definition index's dependencies of a body a check leaves out.
    refs: Refs,
    /// Whether the clone lint (L0010) looked at it: "clean" says nothing
    /// about its clones otherwise. Kept in the store, not in interface
    /// files: only dependencies are read from those, and the lint leaves
    /// dependencies out.
    linted: bool,
}

/// What a function names: shared, cheap to copy.
pub type Refs = rain_hir::interface_file::Refs;

/// [`Refs`] from a list.
pub fn refs_from(list: Vec<String>) -> Refs {
    list.into_iter()
        .map(std::rc::Rc::from)
        .collect::<Vec<std::rc::Rc<str>>>()
        .into()
}

/// The cache for one check.
#[derive(Clone)]
pub struct CheckCache {
    file: PathBuf,
    /// The project's part of the fingerprint: manifests and requires.
    project_print: String,
    saved_print: String,
    saved: BTreeMap<String, Record>,
    /// Records from the store, each key's under every text hash and
    /// context it was saved with ([`context_of`]): `start` picks the one
    /// for today's text and context into `saved`.
    candidates: BTreeMap<String, Vec<Candidate>>,
    /// The hash of every drop's declared names ([`names_print`]): a record
    /// made under another fingerprint of its drop is a candidate when it
    /// was made under the same names (phase 3).
    names_print: String,
    /// The fingerprint each record `start` picked was saved under, when it
    /// isn't today's: its body is there, and its drop must infer there
    /// what it does today.
    source_print: BTreeMap<String, String>,
    /// The [`Uses::of`] of each record `start` picked, with its text hash:
    /// a save keeps it rather than working it out again (the
    /// declarations it was made from are today's).
    known_uses: BTreeMap<String, (String, String)>,
    /// Set by `start`: the full fingerprint, and whether the saved records
    /// apply to it.
    print: String,
    usable: bool,
    /// Keys whose saved record can be used: same fingerprint, and every
    /// dependency's body unchanged and clean.
    reusable: BTreeSet<String>,
    /// Set by `start`: today's body hash of each function with a
    /// definition, by key.
    today: BTreeMap<String, String>,
    /// For a build: bodies are loaded from the saved ones, or checked;
    /// none is left out.
    for_build: bool,
    /// The saved bodies (read by `start` for a build, else when saving),
    /// by key: the text hash they were saved with, and the body.
    bodies: Option<BTreeMap<String, (String, Vec<u8>)>>,
    /// For `rain test`: a file whose declarations [`CheckCache::tests_print`]
    /// leaves out (the doc tests'), and that fingerprint, set by `start`.
    tests_skip: Option<FileId>,
    tests_print: String,
    /// Names for loading bodies into the program being checked.
    names: std::rc::Rc<std::cell::RefCell<rain_hir::NameIndex>>,
    /// Each drop's fingerprint today ([`crate::iface::fingerprint`]): its
    /// records are used only under the same one. Empty when the project
    /// wasn't loaded for checking (`rain query`), which uses no records.
    prints: BTreeMap<String, String>,
    /// Drops whose records came from their interface file, and the file:
    /// their saved bodies are there.
    interfaces: BTreeMap<String, std::rc::Rc<crate::iface::Loaded>>,
    /// Drops read from their interface files: their records stay there.
    from_interface: BTreeSet<String>,
    /// Drops the clone lint covers today ([`crate::clone_lint::covers`]):
    /// their records count only if it looked at the function then.
    linted: BTreeSet<String>,
    /// The inferred types' print each drop's records were made with.
    inferred: BTreeMap<(String, String), String>,
    /// The same, as text ([`inferred_text_of`]), for fingerprints the store
    /// had: records from another fingerprint compare it line by line.
    inferred_text: BTreeMap<(String, String), String>,
    /// For `rain query refs` and `affected`: once declarations are known,
    /// the keys of bodies to check even though their records would let
    /// them be left out ([`CheckCache::check_also`]).
    also: Option<std::rc::Rc<AlsoFn>>,
    also_keys: BTreeSet<String>,
    /// From the last save, under today's fingerprint: what each function
    /// without a record named, with its text hash (`refs_only`), so the
    /// index needn't work it out again for a body checked every time.
    saved_refs_only: BTreeMap<String, Vec<(String, Refs)>>,
}

/// Picks bodies to check from the program's declarations, today's text
/// hash of each function (by key) and the saved records' text hashes and
/// references (by key, [`crate::index::func_refs`]).
pub type AlsoFn = dyn Fn(
    &rain_hir::Program,
    &BTreeMap<String, String>,
    &BTreeMap<String, (&str, &[std::rc::Rc<str>])>,
) -> BTreeSet<String>;

/// The drop a key names (`json|Json::Any#to_s/0`).
fn drop_of(key: &str) -> &str {
    key.split('|').next().unwrap_or("")
}

impl Record {
    /// As an interface file keeps it.
    pub fn to_file(&self) -> rain_hir::interface_file::Record {
        rain_hir::interface_file::Record {
            hash: self.hash.clone(),
            deps: self.deps.clone(),
            insts: self.insts.clone(),
            caps: self.caps.iter().map(|c| c.name().to_string()).collect(),
            uses: self
                .uses
                .iter()
                .map(|(c, a, b, x)| (c.name().to_string(), *a, *b, x.clone()))
                .collect(),
            refs: self.refs.clone(),
        }
    }

    /// From an interface file: `None` if it names an unknown capability.
    fn from_file(r: &rain_hir::interface_file::Record) -> Option<Record> {
        Some(Record {
            hash: r.hash.clone(),
            deps: r.deps.clone(),
            insts: r.insts.clone(),
            caps: r
                .caps
                .iter()
                .map(|c| Capability::from_name(c))
                .collect::<Option<_>>()?,
            uses: r
                .uses
                .iter()
                .map(|(c, a, b, x)| Some((Capability::from_name(c)?, *a, *b, x.clone())))
                .collect::<Option<_>>()?,
            refs: r.refs.clone(),
            linted: false,
        })
    }
}

/// What a save worked out, for interface files ([`crate::iface::write_all`]):
/// each clean function's record and saved body, by key.
#[derive(Default)]
pub struct Saved {
    /// Records.
    pub records: BTreeMap<String, rain_hir::interface_file::Record>,
    /// What each function with no record (it had a diagnostic, or shares
    /// its key) names, with its text hash: for the definition index.
    pub refs_only: BTreeMap<String, (String, Refs)>,
    /// Bodies: the text hash each was saved with, and the body.
    pub bodies: BTreeMap<String, (String, Vec<u8>)>,
    /// Every function's capabilities as a record keeps them (its own
    /// code's and the standard library code's it calls), and its first use
    /// of each, relative to its definition's start: this check's, or its
    /// record's for a body left out. With or without a record (one with a
    /// warning has none), so what each function touches
    /// ([`crate::touches`]) is worked out from the same facts however
    /// much the cache left out.
    pub caps: BTreeMap<String, FnCaps>,
}

/// A function's capabilities and first uses, as [`Saved::caps`] keeps them.
#[derive(Clone, Default)]
pub struct FnCaps {
    /// Its capabilities.
    pub caps: Vec<Capability>,
    /// Its first use of each: start and end relative to its definition's
    /// start, and what it calls there.
    pub uses: Vec<(Capability, u32, u32, String)>,
}

impl CheckCache {
    /// The cache for the project at `path` (as given to `rain check`).
    pub fn open(path: &Path, project: &Project) -> CheckCache {
        Self::open_named(path, project, "")
    }

    /// The cache for `rain test`'s build of the project at `path`: its own
    /// file (its project has the `test/` drop and the doc tests, which
    /// `rain check`'s and `rain run`'s don't, so sharing one would make
    /// each throw away the other's records), loading bodies as a build
    /// does, and with [`CheckCache::tests_print`] leaving out the
    /// declarations of `docs`, the doc tests' generated file.
    pub fn open_for_tests(path: &Path, project: &Project, docs: Option<FileId>) -> CheckCache {
        let mut c = Self::open_named(path, project, "-test").for_build();
        c.tests_skip = docs;
        c
    }

    fn open_named(path: &Path, project: &Project, suffix: &str) -> CheckCache {
        // One cache per project: the drop's root, or a file on its own.
        let root = crate::drop::project_root(path);
        let root = match crate::drop::find_manifest(&root) {
            Some(m) if root.is_dir() => m.parent().map_or(root, Path::to_path_buf),
            _ => root,
        };
        let abs = std::fs::canonicalize(&root).unwrap_or(root);
        // Records only this compiler build trusts: in its own folder, so
        // they go once it's gone (docs/cache.md).
        let file = crate::native::cache_dir()
            .join("check")
            .join(crate::cache::identity())
            .join(format!("{}{suffix}.json", hash(&abs.to_string_lossy())));
        let mut c = CheckCache {
            file,
            project_print: project_print(project),
            saved_print: String::new(),
            saved: BTreeMap::new(),
            candidates: BTreeMap::new(),
            names_print: String::new(),
            source_print: BTreeMap::new(),
            inferred_text: BTreeMap::new(),
            known_uses: BTreeMap::new(),
            print: String::new(),
            usable: false,
            reusable: BTreeSet::new(),
            today: BTreeMap::new(),
            for_build: false,
            bodies: None,
            tests_skip: None,
            tests_print: String::new(),
            names: Default::default(),
            prints: BTreeMap::new(),
            interfaces: BTreeMap::new(),
            from_interface: BTreeSet::new(),
            linted: BTreeSet::new(),
            inferred: BTreeMap::new(),
            also: None,
            also_keys: BTreeSet::new(),
            saved_refs_only: BTreeMap::new(),
        };
        c.load_records(project);
        c
    }

    /// Makes the check also check the bodies `pick` names (from the
    /// declarations, today's text hashes and the records' references),
    /// leaving out only the rest: how `rain query refs` and `affected` see
    /// every body that may matter to them without checking all of them.
    pub fn check_also(&mut self, pick: std::rc::Rc<AlsoFn>) {
        self.also = Some(pick);
    }

    /// The same cache for `project`, loaded again (from source, after an
    /// interface file's body didn't load): its records read again.
    pub fn reopen(&mut self, project: &Project) {
        self.saved.clear();
        self.saved_print.clear();
        self.candidates.clear();
        self.source_print.clear();
        self.inferred_text.clear();
        self.prints.clear();
        self.interfaces.clear();
        self.from_interface.clear();
        self.linted.clear();
        self.inferred.clear();
        self.bodies = None;
        self.reusable.clear();
        self.today.clear();
        self.saved_refs_only.clear();
        self.load_records(project);
    }

    fn load_records(&mut self, project: &Project) {
        let c = self;
        c.linted = (0..project.drops.len())
            .filter(|&d| crate::clone_lint::covers(project, d))
            .map(|d| project.drops[d].name.clone())
            .collect();
        // Each drop's fingerprint today, when the project was loaded with
        // its interface hashes (and the core library).
        let all: Vec<&crate::drop::Drop> =
            project.drops.iter().chain(project.core.iter()).collect();
        if project.core.is_some() {
            for (i, d) in all.iter().enumerate() {
                c.prints
                    .insert(d.name.clone(), crate::iface::fingerprint(&all, i));
                if d.from_interface {
                    c.from_interface.insert(d.name.clone());
                }
            }
        }
        // A drop's interface file holds its records, whether the drop came
        // from it or from source (an edit since): used when its fingerprint
        // is today's.
        for d in &all {
            let Some(i) = &d.interface else { continue };
            let h = i.header();
            if c.prints.get(&d.name) != Some(&h.fingerprint) {
                continue;
            }
            let records: Option<BTreeMap<String, Record>> = i
                .records
                .iter()
                .map(|(k, r)| Some((k.clone(), Record::from_file(r)?)))
                .collect();
            let Some(records) = records else { continue };
            if records.keys().any(|k| drop_of(k) != d.name) {
                continue;
            }
            c.saved.extend(records);
            c.inferred
                .insert((d.name.clone(), h.fingerprint.clone()), h.inferred.clone());
            c.interfaces.insert(d.name.clone(), std::rc::Rc::clone(i));
        }
        // What the last check here saw.
        if let Some(v) = std::fs::read_to_string(&c.file)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .filter(|v| v["version"] == VERSION && v["compiler"] == compiler_id())
        {
            crate::cache::used(&c.file);
            c.saved_print = v["fingerprint"].as_str().unwrap_or("").to_string();
        }
        c.names_print = names_print(project);
        // Each drop's records under today's fingerprint, from the store
        // (not for a drop whose interface file gave its records, nor
        // without fingerprints: `rain query` reuses none).
        if let Some(db) = crate::store::open_read() {
            let prints: Vec<(String, String)> = c
                .prints
                .iter()
                .filter(|(name, _)| !c.interfaces.contains_key(*name))
                .map(|(n, p)| (n.clone(), p.clone()))
                .collect();
            for (name, print) in prints {
                c.load_drop(&db, &name, &print);
            }
        }
        // Without today's fingerprints, nothing can be reused.
        c.usable = !c.prints.is_empty();
    }

    /// One drop's rows: its records under its fingerprint `print`, and
    /// under any other fingerprint with today's declared names (each key's
    /// under every text hash and context it was saved with); what
    /// functions without one name; and the types its bodies inferred.
    fn load_drop(&mut self, db: &rusqlite::Connection, name: &str, print: &str) {
        let names = self.names_print.clone();
        let rows = db
            .prepare_cached(
                "SELECT key, context, record, fingerprint, uses, linted FROM records WHERE drop_name = ?1 AND (fingerprint = ?2 OR names = ?3) ORDER BY used DESC",
            )
            .and_then(|mut q| {
                q.query_map(rusqlite::params![name, print, names], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, bool>(5)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        for (k, context, bytes, from, uses, linted) in rows {
            if drop_of(&k) != name || (self.linted.contains(name) && !linted) {
                continue;
            }
            let rec = postcard::from_bytes::<rain_hir::interface_file::Record>(&bytes)
                .ok()
                .and_then(|r| Record::from_file(&r));
            if let Some(mut rec) = rec {
                rec.linted = linted;
                self.candidates.entry(k).or_default().push(Candidate {
                    rec,
                    context,
                    print: from,
                    uses,
                });
            }
        }
        let rows = db
            .prepare_cached(
                "SELECT key, text_hash, refs FROM refs_only WHERE drop_name = ?1 AND fingerprint = ?2",
            )
            .and_then(|mut q| {
                q.query_map(rusqlite::params![name, print], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        for (k, h, bytes) in rows {
            if let (Ok(refs), true) = (
                postcard::from_bytes::<Vec<String>>(&bytes),
                drop_of(&k) == name,
            ) {
                self.saved_refs_only
                    .entry(k)
                    .or_default()
                    .push((h, refs_from(refs)));
            }
        }
        let rows = db
            .prepare_cached(
                "SELECT fingerprint, inferred FROM inferred WHERE drop_name = ?1 AND (fingerprint = ?2 OR names = ?3)",
            )
            .and_then(|mut q| {
                q.query_map(rusqlite::params![name, print, names], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap_or_default();
        for (from, text) in rows {
            self.inferred
                .insert((name.to_string(), from.clone()), hash(&text));
            self.inferred_text.insert((name.to_string(), from), text);
        }
    }

    /// The same cache, for a build: clean functions' bodies are loaded
    /// from the saved ones instead of left out.
    pub fn for_build(mut self) -> CheckCache {
        self.for_build = true;
        self
    }

    /// The declarations' fingerprint as [`Fingerprint`] makes it, leaving
    /// out the file [`CheckCache::open_for_tests`] named: what `rain test`'s
    /// reach hashes include. Set once the check has started.
    pub fn tests_print(&self) -> &str {
        &self.tests_print
    }

    /// The saved bodies of today's records, from the store: each under
    /// its drop's fingerprint and the text hash of the record `start`
    /// picked, so a body only ever goes with its own record.
    fn read_bodies(&self) -> BTreeMap<String, (String, Vec<u8>)> {
        let mut out = BTreeMap::new();
        let Some(db) = crate::store::open_read() else {
            return out;
        };
        let Ok(mut q) = db.prepare(
            "SELECT body FROM bodies WHERE fingerprint = ?1 AND key = ?2 AND text_hash = ?3",
        ) else {
            return out;
        };
        for (k, r) in &self.saved {
            if self.interfaces.contains_key(drop_of(k)) {
                continue;
            }
            let Some(print) = self
                .source_print
                .get(k)
                .or_else(|| self.prints.get(drop_of(k)))
            else {
                continue;
            };
            if let Ok(body) = q.query_row(rusqlite::params![print, k, r.hash], |row| {
                row.get::<_, Vec<u8>>(0)
            }) {
                out.insert(k.clone(), (r.hash.clone(), body));
            }
        }
        out
    }

    /// The declarations' fingerprint, as [`Fingerprint`] makes it (set
    /// once the check has started).
    pub fn print(&self) -> &str {
        &self.print
    }

    /// The text hash of every function the last check saved a record of,
    /// in any drop and under any fingerprint (for `rain query affected`,
    /// which compares text whether declarations changed or not).
    pub fn all_saved_hashes(&self) -> BTreeMap<String, String> {
        std::fs::read_to_string(&self.file)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .filter(|v| v["version"] == VERSION && v["compiler"] == compiler_id())
            .and_then(|v| v["hashes"].as_object().cloned())
            .into_iter()
            .flatten()
            .filter_map(|(k, h)| Some((k, h.as_str()?.to_string())))
            .collect()
    }

    /// Whether the declarations are what they were at the last check
    /// (`print` from a [`Fingerprint`]).
    pub fn same_fingerprint(&self, print: &str) -> bool {
        self.saved_print == print
    }

    /// A cache that remembers nothing, for checking again without it.
    pub fn forget(&mut self) {
        self.saved.clear();
        self.candidates.clear();
        self.saved_print.clear();
        self.saved_refs_only.clear();
    }

    /// How many bodies `program`'s check left out, or loaded (a build).
    pub fn reused(program: &rain_hir::Program) -> usize {
        program.skipped.len() + program.loaded.len()
    }

    /// Whether return and block types inferred from bodies are what they
    /// were when the saved records were made (if any record was used: a
    /// body left out or loaded, or an ownership result reused).
    pub fn inferred_unchanged(&self, program: &rain_hir::Program) -> bool {
        // Per drop: one whose records were used (a body of it left out or
        // loaded, or an ownership result reused) must infer what it did.
        // A record taken from another fingerprint of its drop (phase 3)
        // was checked against what it uses as declared today, inferred
        // return and block types included (`Uses::of`), so only records of
        // today's fingerprint count here.
        let mut used: BTreeSet<(usize, String)> = BTreeSet::new();
        for f in program
            .skipped
            .iter()
            .chain(&program.loaded)
            .chain(&program.unchanged)
        {
            if self.source_print.contains_key(&program.func_key(*f)) {
                continue;
            }
            let d = program.func(*f).drop;
            let name = &program.drops[d];
            let print = self.prints.get(name).cloned().unwrap_or_default();
            used.insert((d, print));
        }
        let mut today: BTreeMap<usize, String> = BTreeMap::new();
        let same = used.into_iter().all(|(d, print)| {
            let name = program.drops[d].clone();
            let now = today
                .entry(d)
                .or_insert_with(|| inferred_print_of(program, d));
            self.inferred.get(&(name, print)).is_some_and(|i| i == now)
        });
        if !same {
            return false;
        }
        // Records from another fingerprint (phase 3): every function and
        // constant both versions have must infer what it did then (a
        // function whose key changed counts as another one; what called it
        // named the old key, and was checked).
        let mut other: BTreeSet<(usize, String)> = BTreeSet::new();
        for f in program
            .skipped
            .iter()
            .chain(&program.loaded)
            .chain(&program.unchanged)
        {
            if let Some(p) = self.source_print.get(&program.func_key(*f)) {
                other.insert((program.func(*f).drop, p.clone()));
            }
        }
        let lines = |text: &str| -> BTreeMap<String, String> {
            text.lines()
                .filter_map(|l| {
                    let (k, rest) = match l.strip_prefix("const ") {
                        Some(c) => c
                            .split_once(" : ")
                            .map(|(k, r)| (format!("const {k}"), r))?,
                        None => l.split_once(' ').map(|(k, r)| (k.to_string(), r))?,
                    };
                    Some((k, rest.to_string()))
                })
                .collect()
        };
        let mut today_text: BTreeMap<usize, String> = BTreeMap::new();
        other.into_iter().all(|(d, print)| {
            let name = program.drops[d].clone();
            let Some(then) = self.inferred_text.get(&(name, print)) else {
                return false;
            };
            let now = lines(
                today_text
                    .entry(d)
                    .or_insert_with(|| inferred_text_of(program, d)),
            );
            lines(then)
                .iter()
                .all(|(k, v)| now.get(k).is_none_or(|n| n == v))
        })
    }

    /// Writes the records for `program`'s clean functions. `mir` is its
    /// lowered form, `diagnostics` everything the check reported, and
    /// `found_in` the functions (by [`FuncId`] index) whose own lowered
    /// code had a problem, wherever it points ([`found_in`]): a default
    /// copied into a caller, or generic code compiled for its types.
    pub fn save(
        &self,
        map: &SourceMap,
        program: &rain_hir::Program,
        mir: &rain_mir::Program,
        per_fn: &caps::PerFunction,
        diagnostics: &[Diagnostic],
        found_in: &BTreeSet<usize>,
    ) -> Saved {
        let keys = program.func_keys();
        let spans = &program.def_spans;
        let owners = Owners::new(program);
        let owner_of = |span: Span| owners.find(span);
        let mut dirty: BTreeSet<usize> = diagnostics
            .iter()
            .filter_map(|d| d.span.and_then(owner_of))
            .collect();
        dirty.extend(found_in.iter().copied());
        // Unchanged generic code `lower_for_check` gave only a stub: its
        // record stays as it was, like a body left out.
        let stubbed: BTreeSet<usize> = mir
            .funcs
            .iter()
            .zip(&mir.origins)
            .filter(|(f, _)| f.skipped && f.check_only)
            .filter_map(|(_, o)| *o)
            .filter(|o| program.unchanged.contains(o))
            .map(|o| o.0 as usize)
            .collect();
        // An unchanged function's MIR, and the instances it reaches, are
        // what they were when its record was made (that's what makes its
        // ownership result reusable), so it keeps its record's list.
        let kept = |i: usize| {
            program.unchanged.contains(&FuncId(i as u32)) && self.saved.contains_key(&keys[i])
        };
        let mut closures = instance_closures(program, mir, |i| !kept(i));
        // Each function's capabilities and first uses, from the MIR
        // functions written inside it (its procs and spawned blocks too).
        let mut fn_caps: BTreeMap<usize, (BTreeSet<Capability>, BTreeMap<Capability, Use>)> =
            BTreeMap::new();
        for (mi, f) in mir.funcs.iter().enumerate() {
            if f.skipped || f.instance {
                continue;
            }
            let Some(i) = owner_of(f.span) else { continue };
            let e = fn_caps.entry(i).or_default();
            e.0.extend(per_fn.caps[mi].iter().copied());
            for (cap, u) in &per_fn.uses[mi] {
                let keep = e.1.get(cap).is_none_or(|old| {
                    (u.span.file, u.span.start) < (old.span.file, old.span.start)
                });
                if keep {
                    e.1.insert(*cap, u.clone());
                }
            }
        }
        // Every function's, for what each touches: today's, or its
        // record's when its body was left out.
        let mut all_caps: BTreeMap<String, FnCaps> = BTreeMap::new();
        for (i, f) in program.funcs.iter().enumerate() {
            let Some(span) = spans.get(i).copied().flatten() else {
                continue;
            };
            let key = &keys[i];
            let left_out = program.skipped.contains(&FuncId(i as u32)) || stubbed.contains(&i);
            let c = match (fn_caps.get(&i), self.saved.get(key)) {
                (Some((caps, uses)), _) if !left_out => FnCaps {
                    caps: caps.iter().copied().collect(),
                    uses: uses
                        .iter()
                        .map(|(c, u)| {
                            (
                                *c,
                                u.span.start.saturating_sub(span.start),
                                u.span.end.saturating_sub(span.start),
                                u.callee.clone(),
                            )
                        })
                        .collect(),
                },
                (_, Some(r)) if left_out || !matches!(f.body, FuncBody::Code(_)) => FnCaps {
                    caps: r.caps.clone(),
                    uses: r.uses.clone(),
                },
                _ => continue,
            };
            if !c.caps.is_empty() {
                all_caps.insert(key.clone(), c);
            }
        }
        let mut records: BTreeMap<String, Record> = BTreeMap::new();
        let mut refs_only: BTreeMap<String, (String, Refs)> = BTreeMap::new();
        // Each clean function's body: kept from the last save when it was
        // left out or loaded, else saved from today's check.
        let old_bodies = match &self.bodies {
            Some(b) => b.clone(),
            None => self.read_bodies(),
        };
        let mut bodies: BTreeMap<String, (String, Vec<u8>)> = BTreeMap::new();
        let mut names = rain_hir::NameIndex::default();
        // Keys more than one function has (methods of one name and arity
        // that both take a block, or neither): no record, so neither is
        // ever left out or loaded in the other's place.
        let mut uses_of_key: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, k) in keys.iter().enumerate() {
            if spans.get(i).copied().flatten().is_some() {
                *uses_of_key.entry(k.as_str()).or_default() += 1;
            }
        }
        for (i, f) in program.funcs.iter().enumerate() {
            let Some(span) = spans.get(i).copied().flatten() else {
                continue;
            };
            let key = &keys[i];
            if dirty.contains(&i) || uses_of_key[key.as_str()] > 1 {
                // No record; what it names is still kept for the index.
                if matches!(f.body, FuncBody::Code(_))
                    && !self.from_interface.contains(&program.drops[f.drop])
                {
                    let hash = text_hash(map, span);
                    let refs = match self
                        .saved_refs_only
                        .get(key)
                        .and_then(|v| v.iter().find(|(h, _)| *h == hash))
                    {
                        Some((_, r)) => r.clone(),
                        None => {
                            refs_from(crate::index::func_refs(program, &keys, FuncId(i as u32)))
                        }
                    };
                    refs_only.insert(key.clone(), (hash, refs));
                }
                continue;
            }
            // A drop read from its interface file keeps its records there.
            if self.from_interface.contains(&program.drops[f.drop]) {
                continue;
            }
            let rec = if program.skipped.contains(&FuncId(i as u32)) || stubbed.contains(&i) {
                match self.saved.get(key) {
                    Some(r) => r.clone(),
                    None => continue,
                }
            } else {
                let FuncBody::Code(body) = &f.body else {
                    continue;
                };
                let mut calls = Vec::new();
                body.expr.calls(&mut calls);
                let mut deps: Vec<String> = calls
                    .into_iter()
                    .filter(|g| {
                        let gf = program.func(*g);
                        (gf.block.is_some() || !program.generic_params(*g).is_empty())
                            && matches!(gf.body, FuncBody::Code(_))
                    })
                    .map(|g| keys[g.0 as usize].clone())
                    .collect();
                deps.sort();
                deps.dedup();
                let insts: Vec<String> = if kept(i) {
                    self.saved[key].insts.clone()
                } else {
                    closures
                        .remove(&i)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|g| keys[g as usize].clone())
                        .collect::<BTreeSet<String>>()
                        .into_iter()
                        .collect()
                };
                let (caps, uses) = fn_caps.remove(&i).unwrap_or_default();
                Record {
                    // An unchanged body names what it named.
                    refs: if kept(i) {
                        self.saved[key].refs.clone()
                    } else {
                        refs_from(crate::index::func_refs(program, &keys, FuncId(i as u32)))
                    },
                    // A record reused today keeps what it said.
                    linted: self.linted.contains(&program.drops[f.drop])
                        || kept(i) && self.saved[key].linted,
                    hash: text_hash(map, span),
                    deps,
                    insts,
                    caps: caps.into_iter().collect(),
                    uses: uses
                        .into_iter()
                        .map(|(c, u)| {
                            (
                                c,
                                u.span.start.saturating_sub(span.start),
                                u.span.end.saturating_sub(span.start),
                                u.callee,
                            )
                        })
                        .collect(),
                }
            };
            let id = FuncId(i as u32);
            let body = if program.skipped.contains(&id) || program.loaded.contains(&id) {
                let from_interface = self
                    .interfaces
                    .get(drop_of(key))
                    .and_then(|l| l.bodies().get(key));
                from_interface
                    .or_else(|| old_bodies.get(key))
                    .filter(|(h, _)| *h == rec.hash)
                    .map(|(_, b)| b.clone())
            } else {
                names.encode(program, id, span)
            };
            if let Some(b) = body {
                bodies.insert(key.clone(), (rec.hash.clone(), b));
            }
            records.insert(key.clone(), rec);
        }
        // A record holds only with what it inlines clean too: a function
        // whose generic or yielding code, or generic code compiled for it,
        // had a problem in this check (its own body was fine) gets none.
        // Before the store, every save replaced the last, so such a record
        // was simply missing; a store keeps records from other checks, and
        // must not let a clean one from then stand for now.
        let mut dirty_keys: BTreeSet<String> = refs_only.keys().cloned().collect();
        loop {
            let tainted: Vec<String> = records
                .iter()
                .filter(|(_, r)| {
                    r.deps
                        .iter()
                        .chain(&r.insts)
                        .any(|d| dirty_keys.contains(d))
                })
                .map(|(k, _)| k.clone())
                .collect();
            if tainted.is_empty() {
                break;
            }
            for k in tainted {
                records.remove(&k);
                bodies.remove(&k);
                dirty_keys.insert(k);
            }
        }
        let saved = Saved {
            refs_only: refs_only.clone(),
            records: records
                .iter()
                .map(|(k, r)| (k.clone(), r.to_file()))
                .collect(),
            bodies: bodies.clone(),
            caps: all_caps,
        };
        // Today's text hash of every function with a definition: what each
        // record's context names.
        let today: BTreeMap<String, String> = program
            .def_spans
            .iter()
            .enumerate()
            .filter_map(|(i, s)| Some((keys[i].clone(), text_hash(map, (*s)?))))
            .collect();
        self.write_store(
            map,
            program,
            &records,
            &refs_only,
            &bodies,
            &today,
            &dirty_keys,
        );
        // What this check saw, for `rain query affected` here.
        let v = json!({
            "version": VERSION,
            "compiler": compiler_id(),
            "fingerprint": self.print,
            "hashes": records
                .iter()
                .map(|(k, r)| (k.clone(), Value::from(r.hash.clone())))
                .collect::<serde_json::Map<String, Value>>(),
        });
        let file = &self.file;
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written to a temporary file first, so a reader never sees half.
        let tmp = file.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, file);
        }
        saved
    }

    /// Adds this check's records, bodies, what functions without a record
    /// name, and each drop's inferred types to the store, each drop's under
    /// its fingerprint (a drop read from its interface file keeps its own
    /// there). One transaction; a failure leaves the store as it was.
    #[allow(clippy::too_many_arguments)]
    fn write_store(
        &self,
        map: &SourceMap,
        program: &rain_hir::Program,
        records: &BTreeMap<String, Record>,
        refs_only: &BTreeMap<String, (String, Refs)>,
        bodies: &BTreeMap<String, (String, Vec<u8>)>,
        today: &BTreeMap<String, String>,
        dirty: &BTreeSet<String>,
    ) {
        let Ok(db) = crate::store::open_write() else {
            return;
        };
        let now = crate::store::now();
        let print_of = |k: &str| -> Option<&String> {
            let d = drop_of(k);
            (!self.from_interface.contains(d))
                .then(|| self.prints.get(d))
                .flatten()
        };
        // Built only if a record isn't one `start` picked (a body checked
        // this time).
        let mut uses: Option<Uses> = None;
        let known = &self.known_uses;
        let names = &self.names_print;
        let mut write = || -> rusqlite::Result<()> {
            let tx = db.unchecked_transaction()?;
            {
                let mut rec = tx.prepare_cached(
                    "INSERT OR REPLACE INTO records (fingerprint, key, text_hash, context, drop_name, names, uses, record, linted, used) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                )?;
                for (k, r) in records {
                    let Some(print) = print_of(k) else { continue };
                    let Ok(bytes) = postcard::to_allocvec(&r.to_file()) else {
                        continue;
                    };
                    let context = context_of(k, r, today, &self.prints);
                    let used = match known.get(k) {
                        Some((h, u)) if *h == r.hash => u.clone(),
                        _ => uses.get_or_insert_with(|| Uses::new(program, map)).of(k, r),
                    };
                    rec.execute(rusqlite::params![
                        print,
                        k,
                        r.hash,
                        context,
                        drop_of(k),
                        names,
                        used,
                        bytes,
                        r.linted,
                        now
                    ])?;
                }
                // Code that had a problem in this check: any record of it
                // under today's text (one made when it was clean, with other
                // code around it) goes.
                // (Under another fingerprint with the same names too: such a
                // record could be picked for it.)
                let mut gone = tx.prepare_cached(
                    "DELETE FROM records WHERE key = ?2 AND text_hash = ?3 AND (fingerprint = ?1 OR names = ?4)",
                )?;
                for k in dirty {
                    let (Some(print), Some(h)) = (print_of(k), today.get(k)) else {
                        continue;
                    };
                    gone.execute(rusqlite::params![print, k, h, names])?;
                }
                // A body already there for that code stays: only its use
                // is marked.
                let mut body = tx.prepare_cached(
                    "INSERT INTO bodies (fingerprint, key, text_hash, body, used) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO UPDATE SET used = excluded.used",
                )?;
                for (k, (h, b)) in bodies {
                    let Some(print) = print_of(k) else { continue };
                    body.execute(rusqlite::params![print, k, h, b, now])?;
                }
                let mut refs = tx.prepare_cached(
                    "INSERT OR REPLACE INTO refs_only (fingerprint, key, text_hash, drop_name, refs, used) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                for (k, (h, r)) in refs_only {
                    let Some(print) = print_of(k) else { continue };
                    let list: Vec<&str> = r.iter().map(|x| &**x).collect();
                    let Ok(bytes) = postcard::to_allocvec(&list) else {
                        continue;
                    };
                    refs.execute(rusqlite::params![print, k, h, drop_of(k), bytes, now])?;
                }
                let mut inf = tx.prepare_cached(
                    "INSERT OR REPLACE INTO inferred (drop_name, fingerprint, names, inferred, used) VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for (d, name) in program.drops.iter().enumerate() {
                    if self.from_interface.contains(name) {
                        continue;
                    }
                    let Some(print) = self.prints.get(name) else {
                        continue;
                    };
                    inf.execute(rusqlite::params![
                        name,
                        print,
                        names,
                        inferred_text_of(program, d),
                        now
                    ])?;
                }
            }
            tx.commit()
        };
        let _ = write();
        crate::store::prune(&db);
    }

    /// Summaries for the stubs of skipped functions in `mir`, for
    /// [`caps::per_function`].
    pub fn summaries(
        &self,
        program: &rain_hir::Program,
        mir: &rain_mir::Program,
    ) -> BTreeMap<usize, Summary> {
        let keys = program.func_keys();
        let owners = Owners::new(program);
        let mut out = BTreeMap::new();
        for (mi, f) in mir.funcs.iter().enumerate() {
            if !f.skipped {
                continue;
            }
            // The stub's span is its declaration's name, inside its
            // definition.
            let Some(i) = owners.find(f.span) else {
                continue;
            };
            let (Some(def), Some(r)) = (program.def_spans[i], self.saved.get(&keys[i])) else {
                continue;
            };
            let at = |off: u32| (def.start + off) as usize;
            out.insert(
                mi,
                Summary {
                    caps: r.caps.iter().copied().collect(),
                    uses: r
                        .uses
                        .iter()
                        .map(|(c, a, b, callee)| {
                            let span = Span::new(def.file, at(*a), at(*b));
                            (
                                *c,
                                Use {
                                    span,
                                    callee: callee.clone(),
                                },
                            )
                        })
                        .collect(),
                },
            );
        }
        out
    }
}

impl CheckCache {
    /// Where each skipped function's own code first uses each capability
    /// (from its record), with the function's drop name: these count for
    /// its drop like the uses of checked code.
    pub fn skipped_uses(&self, program: &rain_hir::Program) -> Vec<(String, Use, Capability)> {
        let keys = program.func_keys();
        let mut out = Vec::new();
        for id in &program.skipped {
            let i = id.0 as usize;
            let (Some(def), Some(r)) = (
                program.def_spans.get(i).copied().flatten(),
                self.saved.get(&keys[i]),
            ) else {
                continue;
            };
            let drop = program.drops[program.func(*id).drop].clone();
            for (c, a, b, callee) in &r.uses {
                let span = Span::new(def.file, (def.start + a) as usize, (def.start + b) as usize);
                out.push((
                    drop.clone(),
                    Use {
                        span,
                        callee: callee.clone(),
                    },
                    *c,
                ));
            }
        }
        out
    }
}

impl rain_hir::BodyCache for CheckCache {
    fn start(&mut self, prog: &rain_hir::Program, map: &SourceMap) {
        let text = format!("{}\n{}", self.project_print, declarations(prog, map, None));
        self.print = hash(&text);
        self.tests_print = match self.tests_skip {
            None => self.print.clone(),
            Some(f) => hash(&format!(
                "{}\n{}",
                self.project_print,
                declarations(prog, map, Some(f))
            )),
        };
        self.reusable.clear();
        if !self.usable || (self.saved.is_empty() && self.candidates.is_empty()) {
            return;
        }
        // Today's body hash of every function with a definition.
        let keys: Vec<String> = (0..prog.funcs.len())
            .map(|i| prog.func_key(FuncId(i as u32)))
            .collect();
        let mut now: BTreeMap<String, String> = BTreeMap::new();
        for (i, s) in prog.def_spans.iter().enumerate() {
            if let Some(s) = s {
                now.insert(keys[i].clone(), text_hash(map, *s));
            }
        }
        // Of the store's records, each key's for today's text and today's
        // text of what it inlines (else the most recently saved: `main`
        // and tests, hashed in `skip`, or one that changed and will be
        // checked). A record whose inlined code is another version than
        // today's isn't taken: that code may make it fail now.
        // A record made under another fingerprint of its drop (the same
        // names) holds when what it uses is declared as it was then
        // ([`Uses`], phase 3): a signature edit re-checks the code that
        // uses it, not its whole drop.
        let mut uses: Option<Uses> = None;
        for (k, mut cands) in std::mem::take(&mut self.candidates) {
            if self.saved.contains_key(&k) || cands.is_empty() {
                continue;
            }
            let today_print = self.prints.get(drop_of(&k)).cloned().unwrap_or_default();
            let at = match now.get(&k) {
                Some(h) => cands
                    .iter()
                    .position(|c| {
                        c.print == today_print
                            && c.rec.hash == *h
                            && c.context == context_of(&k, &c.rec, &now, &self.prints)
                    })
                    .or_else(|| {
                        let u = uses.get_or_insert_with(|| Uses::new(prog, map));
                        cands.iter().position(|c| {
                            c.print != today_print
                                && c.rec.hash == *h
                                && c.context == context_of(&k, &c.rec, &now, &self.prints)
                                && c.uses == u.of(&k, &c.rec)
                        })
                    }),
                // `main` and tests, hashed in `skip`: today's fingerprint
                // only.
                None => cands.iter().position(|c| c.print == today_print),
            };
            if let Some(at) = at {
                let c = cands.swap_remove(at);
                self.known_uses
                    .insert(k.clone(), (c.rec.hash.clone(), c.uses.clone()));
                if c.print != today_print {
                    self.source_print.insert(k.clone(), c.print);
                }
                self.saved.insert(k, c.rec);
            }
        }
        if self.saved.is_empty() {
            return;
        }
        // A record is reusable if every dependency and every function
        // whose instances it reaches, transitively, is unchanged and has a
        // record.
        let mut state: BTreeMap<&str, bool> = BTreeMap::new();
        fn ok<'k>(
            k: &'k str,
            saved: &'k BTreeMap<String, Record>,
            now: &BTreeMap<String, String>,
            state: &mut BTreeMap<&'k str, bool>,
        ) -> bool {
            if let Some(&v) = state.get(k) {
                return v;
            }
            state.insert(k, true); // a cycle of dependencies stays fine
            let v = saved.get(k).is_some_and(|r| {
                r.deps.iter().chain(&r.insts).all(|d| {
                    saved.get(d).is_some_and(|dr| now.get(d) == Some(&dr.hash))
                        && ok(d, saved, now, state)
                })
            });
            state.insert(k, v);
            v
        }
        for k in self.saved.keys() {
            if ok(k, &self.saved, &now, &mut state) {
                self.reusable.insert(k.clone());
            }
        }
        self.today = now;
        if let Some(pick) = &self.also {
            let refs: BTreeMap<String, (&str, &[std::rc::Rc<str>])> = self
                .saved
                .iter()
                .map(|(k, r)| (k.clone(), (r.hash.as_str(), &*r.refs)))
                .collect();
            self.also_keys = pick(prog, &self.today, &refs);
        }
        if self.for_build {
            self.bodies = Some(self.read_bodies());
        }
    }

    fn skip(&self, key: &str, span: Span, map: &SourceMap) -> bool {
        self.usable
            && !self.also_keys.contains(key)
            && self.reusable.contains(key)
            && self
                .saved
                .get(key)
                .is_some_and(|r| match self.today.get(key) {
                    Some(h) => r.hash == *h,
                    // `main` and tests: hashed here.
                    None => r.hash == text_hash(map, span),
                })
    }

    fn load(&self, key: &str, span: Span, prog: &mut rain_hir::Program) -> Option<rain_hir::Body> {
        if !self.for_build {
            return None;
        }
        let from_interface = self
            .interfaces
            .get(drop_of(key))
            .and_then(|l| l.bodies().get(key));
        let (hash, bytes) = match from_interface {
            Some(b) => b,
            None => self.bodies.as_ref()?.get(key)?,
        };
        // `skip` already compared the record's hash with today's text.
        if self.saved.get(key).is_none_or(|r| r.hash != *hash) {
            return None;
        }
        self.names.borrow_mut().decode(prog, bytes, span)
    }

    fn must_check(&self) -> bool {
        self.for_build
    }

    fn needs(&self, key: &str) -> Vec<String> {
        match self.saved.get(key) {
            Some(r) if self.usable => r.insts.clone(),
            _ => Vec::new(),
        }
    }
}

/// For each function (by [`FuncId`] index) that `wanted` accepts, the
/// generic functions whose instances its lowered code reaches: from the
/// MIR functions lowered from it ([`rain_mir::Program::origins`]) along
/// [`rain_mir::FnRefs::of`], through instances only (other functions are
/// lowered on their own). An instance can find problems the generic code's
/// own check can't (E0314 for a type that isn't copy, E0701, E0705), and a
/// check that leaves the function out doesn't lower it, so its record
/// depends on each of them.
fn instance_closures(
    program: &rain_hir::Program,
    mir: &rain_mir::Program,
    wanted: impl Fn(usize) -> bool,
) -> BTreeMap<usize, BTreeSet<u32>> {
    let n = mir.funcs.len();
    let fn_refs = mir.fn_refs();
    let mut refs: Vec<Option<Vec<u32>>> = vec![None; n];
    let refs_of = |i: usize, refs: &mut Vec<Option<Vec<u32>>>| {
        if refs[i].is_none() {
            refs[i] = Some(fn_refs.of(i).into_iter().map(|f| f.0).collect());
        }
    };
    let inst = |i: usize| mir.funcs[i].instance;
    let origin = |i: usize| mir.origins.get(i).copied().flatten();
    // Where to start: the functions lowered from wanted ones.
    let starts: Vec<(usize, usize)> = mir
        .funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| !f.instance && !f.skipped)
        .filter_map(|(s, _)| origin(s).map(|o| (s, o.0 as usize)))
        .filter(|(_, o)| wanted(*o))
        .collect();
    // What each instance reaches, by strongly connected component of
    // instances (recursive generic code), found with Tarjan's algorithm.
    const NONE: usize = usize::MAX;
    let mut index = vec![NONE; n];
    let mut low = vec![0usize; n];
    let mut on = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut scc = vec![NONE; n];
    let mut sets: Vec<BTreeSet<u32>> = Vec::new();
    let mut next = 0usize;
    let mut roots: Vec<usize> = Vec::new();
    for &(s, _) in &starts {
        refs_of(s, &mut refs);
        roots.extend(
            refs[s]
                .iter()
                .flatten()
                .map(|&w| w as usize)
                .filter(|&w| inst(w)),
        );
    }
    for root in roots {
        if index[root] != NONE {
            continue;
        }
        refs_of(root, &mut refs);
        let mut calls: Vec<(usize, usize)> = vec![(root, 0)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on[root] = true;
        while let Some(top) = calls.len().checked_sub(1) {
            let (v, pos) = calls[top];
            let rv = refs[v].as_ref().map_or(0, Vec::len);
            if pos < rv {
                calls[top].1 += 1;
                let w = refs[v].as_ref().map_or(0, |r| r[pos]) as usize;
                if !inst(w) {
                    continue;
                }
                if index[w] == NONE {
                    refs_of(w, &mut refs);
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w);
                    on[w] = true;
                    calls.push((w, 0));
                } else if on[w] {
                    low[v] = low[v].min(index[w]);
                }
                continue;
            }
            calls.pop();
            if let Some(&(u, _)) = calls.last() {
                low[u] = low[u].min(low[v]);
            }
            if low[v] != index[v] {
                continue;
            }
            let id = sets.len();
            let mut members = Vec::new();
            while let Some(w) = stack.pop() {
                on[w] = false;
                scc[w] = id;
                members.push(w);
                if w == v {
                    break;
                }
            }
            let mut set = BTreeSet::new();
            for &m in &members {
                set.extend(origin(m).map(|o| o.0));
                for &w in refs[m].iter().flatten() {
                    let c = scc[w as usize];
                    if inst(w as usize) && c != id && c != NONE {
                        set.extend(sets[c].iter().copied());
                    }
                }
            }
            sets.push(set);
        }
    }
    // Only code with a body can find anything; getters, constructors and
    // interface methods compiled for a union are generated.
    let has_code = |g: u32| {
        matches!(
            program.func(FuncId(g)).body,
            FuncBody::Code(_) | FuncBody::Missing
        )
    };
    let mut out: BTreeMap<usize, BTreeSet<u32>> = BTreeMap::new();
    for (s, o) in starts {
        let e = out.entry(o).or_default();
        for &w in refs[s].iter().flatten() {
            let w = w as usize;
            if inst(w) && scc[w] != NONE {
                e.extend(sets[scc[w]].iter().copied());
            }
        }
    }
    for (f, set) in out.iter_mut() {
        set.retain(|&g| g as usize != *f && has_code(g));
    }
    out
}

/// The functions (by [`FuncId`] index) whose own lowered code had a
/// problem: lowering found one in it (`mir.diag_fns`), or the ownership
/// checker did (`checked`, by MIR function). Wherever the problem points
/// (a field's default, generic code compiled for its types), the function
/// gets no record, so it's checked again next time.
pub fn found_in(mir: &rain_mir::Program, checked: &[(usize, Diagnostic)]) -> BTreeSet<usize> {
    mir.diag_fns
        .iter()
        .map(|f| f.0 as usize)
        .chain(checked.iter().map(|(i, _)| *i))
        .filter_map(|i| mir.origins.get(i).copied().flatten())
        .map(|o| o.0 as usize)
        .collect()
}

/// Finds the function whose definition a span starts in. Definitions
/// don't overlap, except `main` (the entry file's statements), which may
/// have definitions between its statements; those win.
struct Owners {
    by_file: BTreeMap<rain_diagnostics::FileId, Vec<(u32, u32, usize)>>,
    main: Option<(Span, usize)>,
}

impl Owners {
    fn new(program: &rain_hir::Program) -> Owners {
        let mut by_file: BTreeMap<_, Vec<(u32, u32, usize)>> = BTreeMap::new();
        let mut main = None;
        for (i, s) in program.def_spans.iter().enumerate() {
            let Some(s) = s else { continue };
            if program.main == Some(FuncId(i as u32)) {
                main = Some((*s, i));
            } else {
                by_file.entry(s.file).or_default().push((s.start, s.end, i));
            }
        }
        for v in by_file.values_mut() {
            v.sort();
        }
        Owners { by_file, main }
    }

    fn find(&self, span: Span) -> Option<usize> {
        let pos = span.start;
        if let Some(v) = self.by_file.get(&span.file) {
            let n = v.partition_point(|&(start, _, _)| start <= pos);
            if n > 0 {
                let (start, end, i) = v[n - 1];
                if start <= pos && pos < end.max(start + 1) {
                    return Some(i);
                }
            }
        }
        self.main
            .filter(|(s, _)| s.file == span.file && s.start <= pos && pos < s.end.max(s.start + 1))
            .map(|(_, i)| i)
    }
}

/// Records the declarations' fingerprint during a check, leaving out no
/// body: how `rain dev` tells whether new code can be swapped in.
pub struct Fingerprint {
    project: String,
    /// A file whose declarations don't count: an eval snippet's.
    pub skip: Option<FileId>,
    /// Set once the check has resolved every signature.
    pub print: String,
}

impl Fingerprint {
    /// A probe for `project` (before any eval file is added to it).
    pub fn new(project: &Project) -> Fingerprint {
        Fingerprint {
            project: project_print(project),
            skip: None,
            print: String::new(),
        }
    }
}

impl rain_hir::BodyCache for Fingerprint {
    fn start(&mut self, prog: &rain_hir::Program, map: &SourceMap) {
        self.print = hash(&format!(
            "{}\n{}",
            self.project,
            declarations(prog, map, self.skip)
        ));
    }

    fn skip(&self, _: &str, _: Span, _: &SourceMap) -> bool {
        false
    }
}

/// Which compiler wrote a cache ([`crate::cache::compiler_id`]).
pub fn compiler_id() -> String {
    crate::cache::compiler_id().to_string()
}

/// A record from the store, and what it was saved under.
#[derive(Clone)]
struct Candidate {
    rec: Record,
    /// [`context_of`] when it was saved.
    context: String,
    /// Its drop's fingerprint then.
    print: String,
    /// [`Uses::of`] then.
    uses: String,
}

/// What each declaration says, for [`Uses::of`]: every function's
/// signature, every type's declaration with its methods' names, and every
/// constant as written. Each is worked out the first time a record names
/// it.
struct Uses<'a> {
    prog: &'a rain_hir::Program,
    map: &'a SourceMap,
    /// Function keys to their index.
    fns: BTreeMap<String, usize>,
    /// Types by `drop|Name`.
    types: BTreeMap<String, usize>,
    /// Constants by `drop|NAME`.
    consts: BTreeMap<String, usize>,
    /// Texts worked out so far, by kind and key.
    memo: std::cell::RefCell<BTreeMap<(char, String), String>>,
}

impl<'a> Uses<'a> {
    fn new(prog: &'a rain_hir::Program, map: &'a SourceMap) -> Uses<'a> {
        let fns = prog
            .func_keys()
            .into_iter()
            .enumerate()
            .map(|(i, k)| (k, i))
            .collect();
        let types = prog
            .types
            .iter()
            .enumerate()
            .map(|(i, td)| (format!("{}|{}", prog.drops[td.drop], td.name), i))
            .collect();
        let consts = prog
            .consts
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.hidden)
            .map(|(i, c)| (format!("{}|{}", prog.drops[c.drop], c.name), i))
            .collect();
        Uses {
            prog,
            map,
            fns,
            types,
            consts,
            memo: Default::default(),
        }
    }

    /// The text of declaration `key` of `kind` (`f`, `t` or `c`), or `?`
    /// for one that doesn't exist today.
    fn text(&self, kind: char, key: &str) -> String {
        if let Some(t) = self.memo.borrow().get(&(kind, key.to_string())) {
            return t.clone();
        }
        let (prog, map) = (self.prog, self.map);
        let text = match kind {
            // As declared: what's inferred from bodies isn't known when a
            // check starts; `inferred_unchanged` compares it afterwards.
            'f' => self
                .fns
                .get(key)
                .map(|&i| fn_text_with(prog, map, i, false)),
            't' => self.types.get(key).map(|&i| {
                let td = &prog.types[i];
                let mut text = type_text(prog, map, td);
                // Its methods' names: a call on its values resolves among
                // them (the one a call resolved to is named on its own,
                // with its signature, in the record's references).
                let methods: BTreeSet<String> = td
                    .methods
                    .keys()
                    .map(|n| format!("#{n}"))
                    .chain(td.class_methods.keys().map(|n| format!(".{n}")))
                    .collect();
                for m in methods {
                    text.push_str(&m);
                    text.push('\n');
                }
                text
            }),
            // As written (its type is inferred from its value, which isn't
            // checked yet when a check starts).
            _ => self.consts.get(key).map(|&i| {
                let c = &prog.consts[i];
                format!("{} = {}", c.name, first_line(map, c.span))
            }),
        }
        .unwrap_or_else(|| "?".to_string());
        self.memo
            .borrow_mut()
            .insert((kind, key.to_string()), text.clone());
        text
    }

    /// A method's type (`drop|Name`), by its key.
    fn owner(&self, key: &str) -> Option<String> {
        let &i = self.fns.get(key)?;
        match self.prog.funcs[i].owner {
            rain_hir::Owner::Instance(t) | rain_hir::Owner::Class(t) => {
                let td = self.prog.ty(t);
                Some(format!("{}|{}", self.prog.drops[td.drop], td.name))
            }
            _ => None,
        }
    }

    /// The hash of what function `key`'s record `r` relied on, as declared
    /// today: its own signature and its type's declaration, and the
    /// declarations of everything it names (functions' signatures, types
    /// with their methods, constants' types) or inlines. A record made
    /// under another fingerprint of its drop holds when this is the same.
    fn of(&self, key: &str, r: &Record) -> String {
        let mut text = String::new();
        let mut add = |kind: char, k: &str| {
            text.push(kind);
            text.push(' ');
            text.push_str(k);
            text.push('\n');
            text.push_str(&self.text(kind, k));
            text.push('\n');
        };
        add('f', key);
        if let Some(t) = self.owner(key) {
            add('t', &t);
        }
        let inlined: BTreeSet<&String> = r.deps.iter().chain(&r.insts).collect();
        for k in inlined {
            add('f', k);
        }
        for x in r.refs.iter() {
            if let Some(k) = x.strip_prefix("f:") {
                add('f', k);
            } else if let Some(k) = x.strip_prefix("t:") {
                add('t', k);
            } else if let Some(k) = x.strip_prefix("c:") {
                add('c', k);
            } else {
                add('?', x);
            }
        }
        hash(&text)
    }
}

/// The hash of every drop's declared names, from their syntax trees: each
/// function's name, types, enum members, fields, constants,
/// aliases (with what they name), `include`s and C functions, with the
/// project's manifests and requires. Adding, removing or renaming a
/// declaration changes it (and with it, re-checks the drop); a signature
/// or a body doesn't.
fn names_print(project: &Project) -> String {
    fn walk(items: &[ast::Expr], owner: &str, out: &mut Vec<String>) {
        for e in items {
            match &e.kind {
                // By name only: a function that gains or loses a parameter
                // has another key, so what called it names a key that's
                // gone and is checked again (`Uses::of`); the rest of the
                // drop needn't be.
                AK::Def(d) => out.push(format!(
                    "def {owner}{}{}",
                    if d.class_method { "." } else { "#" },
                    d.name.text,
                )),
                AK::TypeDecl(t) => {
                    out.push(format!("type {owner}{} {}", t.name.text, t.keyword.text()));
                    walk(&t.body, &format!("{owner}{}::", t.name.text), out);
                }
                AK::Enum(en) => {
                    out.push(format!("enum {owner}{}", en.name.text));
                    walk(&en.body, &format!("{owner}{}::", en.name.text), out);
                }
                AK::EnumMember(m) => out.push(format!("member {owner}{}", m.name.text)),
                AK::FieldDecl(f) => {
                    out.push(format!("field {owner}{} {:?}", f.name.text, f.accessor))
                }
                AK::Alias { name, ty, .. } => out.push(format!(
                    "alias {owner}{} = {}",
                    name.text,
                    rain_syntax::print::ty(ty)
                )),
                AK::Include(t) => {
                    out.push(format!("include {owner} {}", rain_syntax::print::ty(t)))
                }
                AK::Assign { target, .. } => {
                    if let AK::Path(p) = &target.kind {
                        out.push(format!("const {owner}{}", p.text()));
                    }
                }
                AK::PrivateConst(inner) => walk(std::slice::from_ref(inner), owner, out),
                AK::Lib { name, funs, .. } => {
                    out.push(format!("lib {}", name.text));
                    for f in funs {
                        out.push(format!("fun {}.{}", name.text, f.name.text));
                    }
                }
                _ => {}
            }
        }
    }
    let mut text = project_print(project);
    for d in project.drops.iter().chain(project.core.iter()) {
        let mut names = Vec::new();
        for f in &d.files {
            walk(&f.ast.items, "", &mut names);
        }
        names.sort();
        text.push_str(&format!("drop {}\n", d.name));
        for n in names {
            text.push_str(&n);
            text.push('\n');
        }
    }
    hash(&text)
}

/// What a record's result depends on beyond its own text and its drop's
/// declarations: the text hash of each function it inlines (its generic
/// and yielding dependencies, and the generic code compiled for it), as
/// `today` (function key to text hash) has them, and the fingerprint of
/// that function's drop. The content store keeps
/// it with the record, which holds only while it's the same.
fn context_of(
    key: &str,
    r: &Record,
    today: &BTreeMap<String, String>,
    prints: &BTreeMap<String, String>,
) -> String {
    let mut text = String::new();
    let keys: BTreeSet<&String> = r.deps.iter().chain(&r.insts).collect();
    for k in keys {
        text.push_str(k);
        text.push(' ');
        text.push_str(today.get(k).map_or("", String::as_str));
        // And another drop's declarations: its inlined code is checked
        // again for each caller, so what it names counts (a private
        // function it calls may change signature without its text
        // changing). The record's own drop is in `uses`.
        if drop_of(k) != drop_of(key) {
            text.push(' ');
            text.push_str(prints.get(drop_of(k)).map_or("", String::as_str));
        }
        text.push('\n');
    }
    hash(&text)
}

/// The hash of the source text under `span`.
pub fn text_hash(map: &SourceMap, span: Span) -> String {
    let text = &map.file(span.file).text;
    hash(
        text.get(span.start as usize..span.end as usize)
            .unwrap_or(""),
    )
}

/// A short hex hash.
fn hash(text: &str) -> String {
    let d = Sha256::digest(text.as_bytes());
    d.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

/// The project's part of the fingerprint: each drop's manifest, files and
/// requires.
pub(crate) fn project_print(project: &Project) -> String {
    let mut out = String::new();
    for d in &project.drops {
        out.push_str(&format!("drop {} {} std={}\n", d.name, d.namespace, d.std));
        if let Some(m) = &d.manifest {
            out.push_str(&format!(
                "caps {:?}\n",
                m.capabilities.iter().map(|c| c.name()).collect::<Vec<_>>()
            ));
            for dep in &m.dependencies {
                out.push_str(&format!(
                    "dep {} {:?}\n",
                    dep.name,
                    dep.capabilities
                        .iter()
                        .map(|c| c.name())
                        .collect::<Vec<_>>()
                ));
            }
        }
        for f in &d.files {
            out.push_str(&format!(
                "file {} requires {:?} drops {:?}\n",
                crate::display(&f.path),
                f.requires
                    .iter()
                    .map(|p| crate::display(p))
                    .collect::<Vec<_>>(),
                f.drop_requires
            ));
            // What each `embed` matched (SPEC §11): files coming or going
            // change the program.
            for call in &f.embeds {
                out.push_str(&format!(
                    "embed {:?} text={} {:?}\n",
                    call.pattern,
                    call.text,
                    call.files.iter().map(|x| &x.id).collect::<Vec<_>>()
                ));
            }
        }
    }
    out
}

/// Every declaration in `prog` before bodies are checked, with positions
/// left out and types by name: types, signatures, fields, constants,
/// generic parameters. Declarations in `skip` (an eval snippet's file)
/// don't count.
fn declarations(prog: &rain_hir::Program, map: &SourceMap, skip: Option<FileId>) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let skipped = |sp: Span| Some(sp.file) == skip;
    for t in &prog.types {
        if skipped(t.span) {
            continue;
        }
        out.push_str(&type_text(prog, map, t));
    }
    for (i, f) in prog.funcs.iter().enumerate() {
        let def = prog.def_spans.get(i).copied().flatten();
        if skipped(f.span) || def.is_some_and(skipped) {
            continue;
        }
        out.push_str(&fn_text(prog, map, i));
    }
    for c in &prog.consts {
        if c.hidden || skipped(c.span) {
            continue;
        }
        let _ = writeln!(out, "const {} = {}", c.name, first_line(map, c.span));
    }
    for e in &prog.externs {
        let _ = writeln!(out, "extern {e:?}");
    }
    let _ = writeln!(out, "links {:?} {:?}", prog.links, prog.link_flags);
    out
}

/// The line of source `s` starts on, from `s`.
fn first_line(map: &SourceMap, s: Span) -> &str {
    let text = &map.file(s.file).text;
    let start = s.start as usize;
    let end = text[start..].find('\n').map_or(text.len(), |n| start + n);
    &text[start..end]
}

fn ty_names(prog: &rain_hir::Program, ts: &[rain_hir::Ty]) -> String {
    ts.iter()
        .map(|t| prog.ty_name(*t))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A type's declaration as the fingerprint reads it: kind, parent,
/// includes, variants, parameters, and each field with its default.
fn type_text(prog: &rain_hir::Program, map: &SourceMap, t: &rain_hir::TypeDef) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "type {} {:?} copy={} class={} abstract={} c={} private_new={} parent={:?} includes=[{}] variants={:?} params={:?}",
        t.name,
        t.kind,
        t.is_copy,
        t.class,
        t.is_abstract,
        t.c_struct,
        t.private_new,
        t.parent.map(|p| prog.ty(p).name.clone()),
        ty_names(prog, &t.includes),
        t.variants
            .iter()
            .map(|v| prog.ty(*v).name.clone())
            .collect::<Vec<_>>(),
        t.params
            .iter()
            .map(|p| prog.params[p.0 as usize].name.clone())
            .collect::<Vec<_>>(),
    );
    for f in &t.fields {
        let _ = writeln!(
            out,
            "  field {} : {} {:?} | {}",
            f.name,
            prog.ty_name(f.ty),
            f.accessor,
            first_line(map, f.span)
        );
        // All of its default, which may run over several lines: code
        // calling `new` without it gets a copy of it.
        if let Some(d) = f.default_span {
            let text = &map.file(d.file).text;
            let _ = writeln!(
                out,
                "  default {}",
                text.get(d.start as usize..d.end as usize).unwrap_or("")
            );
        }
    }
    out
}

/// A function's signature as the fingerprint reads it: owner, name,
/// parameters, return and block types, generics, privacy, what kind of
/// body, and its header as written (a one-line body left out: an edit to
/// it is a body's).
fn fn_text(prog: &rain_hir::Program, map: &SourceMap, i: usize) -> String {
    fn_text_with(prog, map, i, true)
}

/// [`fn_text`], with the return and block types only as its header
/// writes them when `inferred` is false: before bodies are checked, a
/// private method's inferred ones aren't known yet.
fn fn_text_with(prog: &rain_hir::Program, map: &SourceMap, i: usize, inferred: bool) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let f = &prog.funcs[i];
    let def = prog.def_spans.get(i).copied().flatten();
    let owner = match f.owner {
        rain_hir::Owner::Free => format!("drop {}", prog.drops[f.drop]),
        rain_hir::Owner::Instance(t) => format!("{}#", prog.ty(t).name),
        rain_hir::Owner::Class(t) => format!("{}.", prog.ty(t).name),
    };
    let params: Vec<String> = f
        .params
        .iter()
        .map(|p| format!("{:?} {} : {}", p.mode, p.name, prog.ty_name(p.ty)))
        .collect();
    let generics: Vec<String> = f
        .type_params
        .iter()
        .map(|p| {
            let g = &prog.params[p.0 as usize];
            if g.int {
                return format!("{} : Int64 (integer)", g.name);
            }
            format!("{} : {}", g.name, ty_names(prog, &g.constraints))
        })
        .collect();
    let block = f
        .block
        .as_ref()
        .map(|b| format!("& {}", prog.proc_name(&b.params, &b.muts, b.ret, None)));
    let body = match &f.body {
        FuncBody::Code(_) | FuncBody::Missing => "code".to_string(),
        other => format!("{other:?}"),
    };
    let (ret, block) = if inferred {
        (prog.ty_name(f.ret), block)
    } else {
        (String::new(), None)
    };
    let _ = writeln!(
        out,
        "fn {owner}{}({}) : {} {:?} [{}] private={} {body}",
        f.name,
        params.join(", "),
        ret,
        block,
        generics.join(", "),
        f.private,
    );
    if let Some(s) = def {
        out.push_str(signature(&map.file(s.file).text, s.start as usize));
        out.push('\n');
    }
    out
}

/// Return and block types of drop `d`'s functions, by name, and its
/// constants' types: what checking bodies can add to the declarations
/// (private methods and constants infer them).
pub fn inferred_print_of(prog: &rain_hir::Program, d: usize) -> String {
    hash(&inferred_text_of(prog, d))
}

/// What [`inferred_print_of`] hashes: a line per function (its key, return
/// and block types) and per constant (`const NAME : Type`).
fn inferred_text_of(prog: &rain_hir::Program, d: usize) -> String {
    let keys = prog.func_keys();
    let name = |t: rain_hir::Ty| canonical_ty_name(prog, t);
    let mut out = String::new();
    for (i, f) in prog.funcs.iter().enumerate() {
        if f.drop != d {
            continue;
        }
        out.push_str(&keys[i]);
        out.push(' ');
        out.push_str(&name(f.ret));
        if let Some(b) = &f.block {
            let ps: Vec<String> = b
                .params
                .iter()
                .zip(&b.muts)
                .map(|(t, m)| format!("{}{}", if *m { "mut " } else { "" }, name(*t)))
                .collect();
            out.push_str(&format!(" & {} -> {}", ps.join(", "), name(b.ret)));
        }
        out.push('\n');
    }
    // Constants' types are inferred from their values: a value that now
    // has another type changes how every body reading it checks and
    // compiles (security review 2026-10-30: a reused body read a `String`
    // constant as an `Int64`).
    for c in prog.consts.iter().filter(|c| c.drop == d) {
        out.push_str(&format!("const {} : {}\n", c.name, name(c.ty)));
    }
    out
}

/// A type's name that doesn't depend on how the program numbers types:
/// named types with their drop, a union's members sorted. Another program
/// requiring the same drops in another order prints the same.
fn canonical_ty_name(prog: &rain_hir::Program, t: rain_hir::Ty) -> String {
    use rain_hir::Ty;
    match t {
        Ty::Named(id) => {
            let td = prog.ty(id);
            format!(
                "{}|{}",
                prog.drops.get(td.drop).map_or("", String::as_str),
                td.name
            )
        }
        Ty::Union(u) => {
            let mut ms: Vec<String> = prog.unions[u.0 as usize]
                .iter()
                .map(|m| canonical_ty_name(prog, *m))
                .collect();
            ms.sort();
            ms.join(" | ")
        }
        Ty::App(a) => {
            let (h, args) = &prog.apps[a.0 as usize];
            let args: Vec<String> = args.iter().map(|x| canonical_ty_name(prog, *x)).collect();
            format!(
                "{}({})",
                canonical_ty_name(prog, Ty::Named(*h)),
                args.join(", ")
            )
        }
        Ty::Proc(p) => {
            let t = &prog.procs[p.0 as usize];
            let ps: Vec<String> = t
                .params
                .iter()
                .zip(&t.muts)
                .map(|(x, m)| {
                    let m = if *m { "mut " } else { "" };
                    format!("{m}{}", canonical_ty_name(prog, *x))
                })
                .collect();
            format!("({}) -> {}", ps.join(", "), canonical_ty_name(prog, t.ret))
        }
        Ty::Param(p) => format!("param {}", prog.params[p.0 as usize].name),
        Ty::Error => "{error}".into(),
        Ty::Never => "NoReturn".into(),
        Ty::Int(v) => v.to_string(),
    }
}

/// Where the first line of a definition ends, and where a one-line body
/// starts ([`head_of`]).
pub(crate) struct Head {
    /// The end of its first line, continued while brackets are open.
    pub end: usize,
    /// The `=` of `def f(x) = x`, on that line.
    pub eq: Option<usize>,
}

/// Reads a definition's first line from `start` (its keyword or its name).
/// Brackets and `=` in strings, char literals and comments don't count: a
/// default of `")"` used to end the line early, and `rain dev` missed edits
/// to the defaults after it.
pub(crate) fn head_of(text: &str, start: usize) -> Head {
    let b = text.as_bytes();
    let (mut i, mut depth, mut eq) = (start, 0i32, None);
    while i < b.len() {
        match b[i] {
            b'"' => {
                i = after_string(b, i);
                continue;
            }
            b'\'' => {
                i = after_char(b, i);
                continue;
            }
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'\n' if depth <= 0 => return Head { end: i, eq },
            // A default that is a heredoc: its text follows the line, so
            // all of the rest counts as the header.
            b'<' if depth > 0 && eq.is_none() && b[i..].starts_with(b"<<-") => {
                return Head { end: b.len(), eq };
            }
            // `==`, `[]=` and `name=` have no space on both sides.
            b'=' if depth == 0
                && eq.is_none()
                && i > start
                && b[i - 1] == b' '
                && matches!(b.get(i + 1), Some(b' ' | b'\n')) =>
            {
                eq = Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    Head { end: b.len(), eq }
}

/// The offset after the string literal opening at `i`, interpolations
/// included.
fn after_string(b: &[u8], mut i: usize) -> usize {
    i += 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return i + 1,
            b'#' if b.get(i + 1) == Some(&b'{') => {
                let mut depth = 0i32;
                i += 1;
                while i < b.len() {
                    match b[i] {
                        b'"' => {
                            i = after_string(b, i);
                            continue;
                        }
                        b'\'' => {
                            i = after_char(b, i);
                            continue;
                        }
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            _ => i += 1,
        }
    }
    b.len()
}

/// The offset after the char literal opening at `i` (after the quote alone
/// if it isn't closed on its line).
fn after_char(b: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < b.len() && b[j] != b'\n' {
        match b[j] {
            b'\\' => j += 2,
            b'\'' if j > i + 1 => return j + 1,
            _ => j += 1,
        }
    }
    i + 1
}

/// A definition's first line, continued while brackets are open: its
/// signature, parameter defaults included.
pub(crate) fn header(text: &str, start: usize) -> &str {
    &text[start..head_of(text, start).end]
}

/// A definition's [`header`] without a one-line body: what other code can
/// depend on.
fn signature(text: &str, start: usize) -> &str {
    let h = head_of(text, start);
    match h.eq {
        Some(eq) => text[start..eq].trim_end(),
        None => &text[start..h.end],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_follows_parentheses() {
        let t = "def f(a : Int64,\n      b : Int64 = 2) : Int64\n  a + b\nend\n";
        assert_eq!(
            header(t, 0),
            "def f(a : Int64,\n      b : Int64 = 2) : Int64"
        );
    }

    #[test]
    fn signature_leaves_out_a_one_line_body() {
        for (text, want) in [
            (
                "def f(n : Int64) : Int64 = n * 2\n",
                "def f(n : Int64) : Int64",
            ),
            (
                "def f(n : Int64 = 1) : Int64 =\n  n\n",
                "def f(n : Int64 = 1) : Int64",
            ),
            ("def ==(o : P) : Bool = @x == o.x\n", "def ==(o : P) : Bool"),
            (
                "def []=(i : Int64, v : T) : Nil = @a[i] = v\n",
                "def []=(i : Int64, v : T) : Nil",
            ),
            (
                "def x=(v : Int64) : Nil\n  @x = v\nend\n",
                "def x=(v : Int64) : Nil",
            ),
            (
                "def pair : {Int64, Int64} = {1, 2}\n",
                "def pair : {Int64, Int64}",
            ),
            // Brackets and `=` in literals and comments.
            (
                "def f(a : String = \")\", n : Int64 = 1) : Int64 = n\n",
                "def f(a : String = \")\", n : Int64 = 1) : Int64",
            ),
            (
                "def f(a : String = \"\\\") = \", n : Int64 = 1) : Int64 = n\n",
                "def f(a : String = \"\\\") = \", n : Int64 = 1) : Int64",
            ),
            (
                "def f(a : Char = ')', n : Int64 = 1) : Int64 = n\n",
                "def f(a : Char = ')', n : Int64 = 1) : Int64",
            ),
            (
                "def f(a : Char = '\\'', n : Int64 = 1) : Int64 = n\n",
                "def f(a : Char = '\\'', n : Int64 = 1) : Int64",
            ),
            (
                "def f(a : String = \"#{g(\")\")}\", n : Int64 = 1) : Int64 = n\n",
                "def f(a : String = \"#{g(\")\")}\", n : Int64 = 1) : Int64",
            ),
            (
                "def f(a : Int64, # it's ) = here\n      n : Int64 = 1) : Int64 = n\n",
                "def f(a : Int64, # it's ) = here\n      n : Int64 = 1) : Int64",
            ),
            (
                "def f(a : String = \")\",\n      n : Int64 = 1) : Int64\n  n\nend\n",
                "def f(a : String = \")\",\n      n : Int64 = 1) : Int64",
            ),
        ] {
            assert_eq!(signature(text, 0), want);
        }
        // Unclosed literals end with the text.
        for t in [
            "def f(a = \"",
            "def f(a = '",
            "def f(a = \"#{",
            "def f(a = \"\\",
        ] {
            assert_eq!(signature(t, 0), t);
        }
    }
}
