//! Interface files (docs/interfaces.md): one per drop and compiler build,
//! in `$RAIN_CACHE_DIR/interfaces/ID/NAME-KEY.json` (what people, agents
//! and tools read) and `NAME-KEY.bin` (what a program requiring the drop
//! loads instead of its source: [`rain_hir::interface_file`]). KEY hashes
//! where the drop is (its folder, or `std` for a drop built into the
//! compiler), so each drop has one pair, replaced when it changes.
//!
//! A program loading a drop uses the file when it's up to date: the same
//! format and compiler, every file the drop's loading reaches with the
//! text it was written from, the same `rain.yml`, and every drop it depends
//! on (transitively) with the interface hash it was checked against. Then
//! the drop's files aren't parsed: their declarations come from the file,
//! and their bodies are loaded from it. Anything else is read from source,
//! as before; a drop read from source whose check was clean gets a new
//! file afterwards ([`write_all`]).

use crate::drop::{Drop, Project};
use rain_diagnostics::{FileId, SourceMap};
use rain_hir::interface_file::{self as ifile, FileMeta, Header};
use rain_hir::{FuncBody, FuncId, Owner, TypeKind};
use rain_syntax::ast;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The JSON half's format version.
pub const JSON_FORMAT: u64 = 2;

/// A short hex hash of `bytes`.
pub fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .take(10)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Whether programs use interface files: `RAIN_INTERFACES=0` (or `off`,
/// `false`, `no`) turns them off, for comparing with full builds.
pub fn enabled() -> bool {
    !matches!(
        std::env::var("RAIN_INTERFACES").as_deref(),
        Ok("0" | "off" | "false" | "no")
    )
}

/// Where a drop's interface files go: `(json, bin)`. `place` says where
/// the drop is: its folder, or `std` for one built into the compiler.
pub fn paths(name: &str, place: &str) -> (PathBuf, PathBuf) {
    let key = &hash(format!("{name}\0{place}").as_bytes())[..16];
    let dir = crate::native::cache_dir()
        .join("interfaces")
        .join(crate::cache::identity());
    (
        dir.join(format!("{name}-{key}.json")),
        dir.join(format!("{name}-{key}.bin")),
    )
}

/// Where a drop at `root` (its folder) is, for [`paths`]: its canonical
/// path.
pub fn place_of(root: &Path) -> String {
    std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// A drop's interface file, read and checked against this compiler.
pub struct Loaded {
    /// The file.
    pub file: ifile::File,
    /// Each file's saved tree, still encoded.
    trees: Vec<Vec<u8>>,
    /// Each function's record, by key.
    pub records: BTreeMap<String, ifile::Record>,
    /// The saved bodies by key (text hash, bytes), read when first needed.
    bodies: OnceCell<BTreeMap<String, (String, Vec<u8>)>>,
}

impl Loaded {
    /// The header.
    pub fn header(&self) -> &Header {
        &self.file.header
    }

    /// The saved bodies, by key: the text hash each was saved with, and the
    /// body. Empty if the section is damaged.
    pub fn bodies(&self) -> &BTreeMap<String, (String, Vec<u8>)> {
        self.bodies.get_or_init(|| {
            self.file
                .bodies()
                .map(|v| v.into_iter().map(|(k, h, b)| (k, (h, b))).collect())
                .unwrap_or_default()
        })
    }

    /// File `i`'s saved tree, placed in `id`, whose text is `text`.
    pub fn tree(&self, i: usize, id: FileId, text: &str) -> Option<ast::File> {
        let started = std::time::Instant::now();
        let t = ifile::decode_tree(self.trees.get(i)?, id, text);
        READS
            .3
            .fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
        t
    }
}

impl rain_hir::StrippedBodies for Loaded {
    fn body(&self, key: &str) -> Option<&[u8]> {
        self.bodies().get(key).map(|(_, b)| b.as_slice())
    }
}

/// Reads drop `name`'s interface file at `place` ([`paths`]), if there is
/// one this compiler wrote for that drop, undamaged.
pub fn read(name: &str, place: &str) -> Option<Rc<Loaded>> {
    let (_, bin) = paths(name, place);
    if crate::cache::vanish("interfaces") {
        let _ = std::fs::remove_file(&bin);
    }
    let started = std::time::Instant::now();
    let bytes = std::fs::read(&bin).ok()?;
    READS.0.fetch_add(1, Relaxed);
    READS.1.fetch_add(bytes.len() as u64, Relaxed);
    let file = ifile::File::read(bytes);
    READS
        .2
        .fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    let started = std::time::Instant::now();
    let file = file?;
    if file.header.compiler != crate::cache::compiler_id() || file.header.drop != name {
        return None;
    }
    let trees = file.trees()?;
    if trees.len() != file.header.files.len() {
        return None;
    }
    let records = file.records()?.into_iter().collect();
    READS
        .2
        .fetch_add(started.elapsed().as_nanos() as u64, Relaxed);
    crate::cache::used(&bin);
    crate::cache::used(&paths(name, place).0);
    Some(Rc::new(Loaded {
        file,
        trees,
        records,
        bodies: OnceCell::new(),
    }))
}

/// A file's path inside its drop: relative to `root` when it's in it.
pub fn rel_path(path: &Path, root: Option<&Path>) -> String {
    let p = crate::drop::normalize(path);
    let r = root.map(crate::drop::normalize);
    let rel = match &r {
        Some(r) if r.as_os_str() != "." => p.strip_prefix(r).unwrap_or(&p).to_path_buf(),
        _ => p,
    };
    rel.to_string_lossy().replace('\\', "/")
}

/// A drop's two declaration hashes (docs/interfaces.md, "Hashes").
pub struct Hashes {
    /// What other drops see: the declarations [`rain_hir::public_view`]
    /// keeps. Dependents are checked against it.
    pub public: String,
    /// Every declaration, private ones included: the drop's own records
    /// are keyed by it.
    pub decl: String,
}

/// Drop `d`'s hashes (docs/interfaces.md, "Hashes"): its name, namespace
/// and manifest, and for each file its path in the drop, its requires and
/// embedded files, and its declarations without positions: all of them
/// ([`rain_hir::strip_file`]) for [`Hashes::decl`], what other drops can
/// reach ([`rain_hir::public_view`]) for [`Hashes::public`]. Two loads of
/// the same drop give the same hashes wherever they run from. `d` must be
/// read from source: an interface file's trees lack the bodies the public
/// view reads names from (its hashes are in its header).
pub fn hashes(map: &SourceMap, d: &Drop) -> Hashes {
    let views: Vec<rain_hir::ViewFile<'_>> = d
        .files
        .iter()
        .map(|f| rain_hir::ViewFile {
            tree: &f.ast,
            id: f.id,
            text: &map.file(f.id).text,
        })
        .collect();
    let public = rain_hir::public_view(&views);
    let all: Vec<ast::File> = d
        .files
        .iter()
        .map(|f| rain_hir::strip_file(&f.ast))
        .collect();
    Hashes {
        public: hash_trees(map, d, &public),
        decl: hash_trees(map, d, &all),
    }
}

/// The hash of drop `d` with `trees` as its files' declarations.
fn hash_trees(map: &SourceMap, d: &Drop, trees: &[ast::File]) -> String {
    let mut h = Sha256::new();
    let root = d.root.as_deref();
    h.update(format!("drop {} {} std={}\n", d.name, d.namespace, d.std));
    if let Some(m) = d.manifest_file {
        h.update(b"manifest ");
        h.update(map.file(m).text.as_bytes());
        h.update(b"\n");
    }
    for (f, tree) in d.files.iter().zip(trees) {
        h.update(format!(
            "file {} requires {:?} drops {:?}\n",
            rel_path(&f.path, root),
            f.requires
                .iter()
                .map(|p| rel_path(p, root))
                .collect::<Vec<_>>(),
            f.drop_requires
        ));
        for call in &f.embeds {
            h.update(format!(
                "embed {:?} text={} {:?}\n",
                call.pattern,
                call.text,
                call.files.iter().map(|x| &x.id).collect::<Vec<_>>()
            ));
        }
        let bytes = rain_diagnostics::span_codec::hashing(|| postcard::to_allocvec(tree).ok());
        h.update(bytes.unwrap_or_default());
    }
    h.finalize()
        .iter()
        .take(10)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The hash of a drop's files' paths and texts: what it was made from.
pub fn source_hash(map: &SourceMap, d: &Drop) -> String {
    let mut h = Sha256::new();
    if let Some(m) = d.manifest_file {
        h.update(map.file(m).text.as_bytes());
    }
    for f in &d.files {
        let text = &map.file(f.id).text;
        h.update(format!(
            "{}\0{}\0",
            rel_path(&f.path, d.root.as_deref()),
            text.len()
        ));
        h.update(text.as_bytes());
    }
    h.finalize()
        .iter()
        .take(10)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The drops `d` depends on, by name, transitively, the core library
/// included: what its interface file records the interface hash of.
pub fn deps_closure(drops: &[&Drop], d: usize) -> Vec<usize> {
    let by_name: BTreeMap<&str, usize> = drops
        .iter()
        .enumerate()
        .map(|(i, x)| (x.name.as_str(), i))
        .collect();
    let mut seen = BTreeSet::new();
    let mut stack = vec![d];
    while let Some(x) = stack.pop() {
        for f in &drops[x].files {
            for n in &f.drop_requires {
                if let Some(&i) = by_name.get(n.as_str())
                    && i != d
                    && seen.insert(i)
                {
                    stack.push(i);
                }
            }
        }
    }
    // Every drop sees the core library.
    if let Some(c) = drops.iter().position(|x| x.name == "core")
        && c != d
    {
        seen.insert(c);
    }
    seen.into_iter().collect()
}

/// Whether drop `d` requires itself through other drops.
pub fn in_cycle(drops: &[&Drop], d: usize) -> bool {
    deps_closure(drops, d)
        .into_iter()
        .any(|e| drops[e].name != "core" && deps_closure(drops, e).contains(&d))
}

/// The fingerprint a drop's records are made under: the hash of all its
/// declarations and the interface hashes of the drops it depends on, by
/// name (a dependency's private declarations can't change its records).
pub fn fingerprint(drops: &[&Drop], d: usize) -> String {
    let mut deps: Vec<(String, String)> = deps_closure(drops, d)
        .into_iter()
        .map(|e| (drops[e].name.clone(), drops[e].iface_hash.clone()))
        .collect();
    deps.sort();
    hash(format!("{}\n{deps:?}", drops[d].decl_hash).as_bytes())
}

/// After loading: each drop's interface hash, and whether each drop read
/// from its interface file can stay so (every drop it depends on has the
/// interface hash it was checked against). A drop that can't is parsed
/// from source after all.
pub fn settle(project: &mut Project) {
    let map = &project.map;
    for d in project.drops.iter_mut().chain(project.core.iter_mut()) {
        (d.iface_hash, d.decl_hash) = match (&d.interface, d.from_interface) {
            (Some(i), true) => (
                i.header().interface_hash.clone(),
                i.header().decl_hash.clone(),
            ),
            _ => {
                let h = hashes(map, d);
                (h.public, h.decl)
            }
        };
    }
    let all: Vec<&Drop> = project.drops.iter().chain(project.core.iter()).collect();
    let mut stale = Vec::new();
    for (i, d) in all.iter().enumerate() {
        let Some(loaded) = d.interface.as_ref().filter(|_| d.from_interface) else {
            continue;
        };
        // Drops that require each other in a cycle are read from source
        // together. Loading refuses
        // them since 2026-11-04 (E0810); this stays as a safety net.
        if in_cycle(&all, i) {
            stale.push(i);
            continue;
        }
        let mut now: Vec<(String, String)> = deps_closure(&all, i)
            .into_iter()
            .map(|e| (all[e].name.clone(), all[e].iface_hash.clone()))
            .collect();
        now.sort();
        let mut then = loaded.header().deps.clone();
        then.sort();
        if now != then {
            stale.push(i);
        }
    }
    let n = project.drops.len();
    for i in stale {
        let d = if i < n {
            &mut project.drops[i]
        } else {
            project.core.as_mut().expect("the core library")
        };
        crate::timing_note(&format!(
            "interface of `{}`: a dependency's interface changed, or it requires itself; reading its source",
            d.name
        ));
        for f in &mut d.files {
            let parsed = rain_syntax::parse(f.id, &project.map.file(f.id).text);
            project.diagnostics.extend(parsed.errors);
            project
                .diagnostics
                .extend(rain_syntax::naming::check(&parsed.file));
            f.ast = Rc::new(parsed.file);
        }
        d.from_interface = false;
    }
}

/// With `RAIN_TIMINGS`, which drops came from interface files.
pub fn report(project: &Project) {
    if std::env::var_os("RAIN_TIMINGS").is_none() {
        return;
    }
    let (mut from, mut source) = (Vec::new(), Vec::new());
    for d in project.drops.iter().chain(project.core.iter()) {
        if d.from_interface {
            from.push(d.name.as_str());
        } else {
            source.push(d.name.as_str());
        }
    }
    eprintln!(
        "timing: interfaces: {} drops from interface files ({}), {} from source ({})",
        from.len(),
        from.join(" "),
        source.len(),
        source.join(" ")
    );
    let (n, bytes, nanos) = (
        READS.0.load(Relaxed),
        READS.1.load(Relaxed),
        READS.2.load(Relaxed),
    );
    eprintln!(
        "timing: interface files read: {n}, {} KB, {:.1}ms reading and checking them, {:.1}ms decoding trees",
        bytes / 1024,
        nanos as f64 / 1e6,
        READS.3.load(Relaxed) as f64 / 1e6
    );
}

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Interface files read, their bytes, the time reading and checking them
/// took, and the time decoding trees took (`RAIN_TIMINGS`).
static READS: (AtomicU64, AtomicU64, AtomicU64, AtomicU64) = (
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
    AtomicU64::new(0),
);

// ---------------------------------------------------------------------------
// Writing.

/// What [`write_all`] needs of a check: the program, and each function's
/// record and saved body, by key.
pub struct Saved<'a> {
    /// The checked program.
    pub program: &'a rain_hir::Program,
    /// Each clean function's record.
    pub records: &'a BTreeMap<String, ifile::Record>,
    /// Each clean function's saved body: text hash and bytes.
    pub bodies: &'a BTreeMap<String, (String, Vec<u8>)>,
    /// Every diagnostic the check reported.
    pub diagnostics: &'a [rain_diagnostics::Diagnostic],
}

/// Whether drop `d` of `drops` (the project's, then the core library) may
/// have an interface file: a drop another requires (not the one being
/// checked or its tests).
pub fn eligible(drops: &[&Drop], d: usize) -> bool {
    d != 0
        && !drops[d].tests
        && !in_cycle(drops, d)
        && (drops[d].name == "core" || {
            let reached = deps_closure(drops, 0);
            reached.contains(&d)
        })
}

/// Writes an interface file for each drop read from source that may have
/// one and whose check was clean: no diagnostic points into it, and every
/// function defined in it has a record and a saved body.
pub fn write_all(project: &Project, saved: &Saved) {
    let drops: Vec<&Drop> = project.drops.iter().chain(project.core.iter()).collect();
    let prog = saved.program;
    // Program drop index of each loaded drop, by name.
    let pidx: BTreeMap<&str, usize> = prog
        .drops
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let keys = prog.func_keys();
    for (i, d) in drops.iter().enumerate() {
        if d.from_interface || !eligible(&drops, i) {
            continue;
        }
        let Some(&pd) = pidx.get(d.name.as_str()) else {
            continue;
        };
        let files: BTreeSet<FileId> = d.files.iter().map(|f| f.id).collect();
        let dirty = saved
            .diagnostics
            .iter()
            .any(|x| x.span.is_some_and(|s| files.contains(&s.file)));
        if dirty {
            crate::timing_note(&format!(
                "interface of `{}`: not written (diagnostics)",
                d.name
            ));
            continue;
        }
        match contents(project, d, &drops, i, pd, prog, &keys, saved) {
            Some((bin, json)) => {
                let place = d.place.clone().unwrap_or_default();
                let (jp, bp) = paths(&d.name, &place);
                // The JSON goes second: a reader of both sees a matching
                // pair or the older JSON with a newer binary file, which
                // it compares by source hash.
                let ok = crate::cache::write_atomic(&bp, &bin).is_ok()
                    && crate::cache::write_atomic(
                        &jp,
                        serde_json::to_string_pretty(&json)
                            .expect("json")
                            .as_bytes(),
                    )
                    .is_ok();
                if ok {
                    crate::timing_note(&format!("interface of `{}`: written", d.name));
                }
            }
            None => crate::timing_note(&format!(
                "interface of `{}`: not written (a function without a saved body)",
                d.name
            )),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn contents(
    project: &Project,
    d: &Drop,
    drops: &[&Drop],
    i: usize,
    pd: usize,
    prog: &rain_hir::Program,
    keys: &[String],
    saved: &Saved,
) -> Option<(Vec<u8>, Value)> {
    let map = &project.map;
    d.place.as_ref()?;
    let root = d.root.as_deref();
    // Every function defined in the drop: a record and a body, one each.
    let mut records = Vec::new();
    let mut bodies = Vec::new();
    let mut seen = BTreeSet::new();
    for (f, def) in prog.def_spans.iter().enumerate() {
        // Only code: interfaces' abstract methods, intrinsics and C
        // functions have no body to save.
        if def.is_none()
            || prog.funcs[f].drop != pd
            || !matches!(prog.funcs[f].body, FuncBody::Code(_) | FuncBody::Missing)
        {
            continue;
        }
        let key = &keys[f];
        let missing = |why: &str| {
            crate::timing_note(&format!("interface of `{}`: {key}: {why}", d.name));
        };
        if !seen.insert(key.clone()) {
            missing("two functions share its key");
            return None;
        }
        let Some(r) = saved.records.get(key) else {
            missing("no record");
            return None;
        };
        let Some((h, b)) = saved.bodies.get(key) else {
            missing("no saved body");
            return None;
        };
        if *h != r.hash {
            missing("its saved body is for other text");
            return None;
        }
        records.push((key.clone(), r.clone()));
        bodies.push((key.clone(), h.clone(), b.clone()));
    }
    let mut trees = Vec::new();
    let mut metas = Vec::new();
    for f in &d.files {
        let tree = rain_hir::strip_file(&f.ast);
        trees.push(ifile::encode_tree(&tree, f.id)?);
        metas.push(FileMeta {
            path: rel_path(&f.path, root),
            text_hash: hash(map.file(f.id).text.as_bytes()),
        });
    }
    let mut deps: Vec<(String, String)> = deps_closure(drops, i)
        .into_iter()
        .map(|e| (drops[e].name.clone(), drops[e].iface_hash.clone()))
        .collect();
    deps.sort();
    let body_hash = {
        let mut h = Sha256::new();
        for (k, th, _) in &bodies {
            h.update(format!("{k} {th}\n"));
        }
        h.finalize()
            .iter()
            .take(10)
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let header = Header {
        compiler: crate::cache::compiler_id().to_string(),
        drop: d.name.clone(),
        namespace: d.namespace.clone(),
        std: d.std,
        source_hash: source_hash(map, d),
        interface_hash: d.iface_hash.clone(),
        decl_hash: d.decl_hash.clone(),
        body_hash,
        manifest_hash: d.manifest_file.map(|m| hash(map.file(m).text.as_bytes())),
        files: metas,
        deps,
        fingerprint: fingerprint(drops, i),
        inferred: crate::check_cache::inferred_print_of(prog, pd),
    };
    let json = json_of(map, d, prog, pd, &header, &records);
    let c = ifile::Contents {
        header: Some(header),
        trees,
        records,
        bodies,
    };
    Some((ifile::encode(&c)?, json))
}

/// A section's checksum, as the JSON keeps it.
fn section_sum(v: &Value) -> String {
    format!("{:016x}", ifile::checksum(v.to_string().as_bytes()))
}

/// The JSON half: what the drop offers, for people, agents and tools.
fn json_of(
    map: &SourceMap,
    d: &Drop,
    prog: &rain_hir::Program,
    pd: usize,
    header: &Header,
    records: &[(String, ifile::Record)],
) -> Value {
    let caps: BTreeMap<&str, &Vec<String>> =
        records.iter().map(|(k, r)| (k.as_str(), &r.caps)).collect();
    // Doc comments, from each file's comments.
    let comments: BTreeMap<FileId, crate::doc_comments::Comments> = d
        .files
        .iter()
        .map(|f| {
            (
                f.id,
                crate::doc_comments::Comments::new(&map.file(f.id).text, &f.ast),
            )
        })
        .collect();
    let doc = |span: rain_diagnostics::Span| -> Option<String> {
        let c = comments.get(&span.file)?;
        let lines = c.above(c.line_of(span.start));
        let text: Vec<&str> = lines
            .iter()
            .map(|l| l.strip_prefix("# ").unwrap_or(l.trim_start_matches('#')))
            .collect();
        (!text.is_empty()).then(|| text.join("\n"))
    };
    let text_of = |s: rain_diagnostics::Span| -> String {
        map.file(s.file)
            .text
            .get(s.start as usize..s.end as usize)
            .unwrap_or("")
            .to_string()
    };
    let ty = |t| prog.ty_name(t);
    let mut types = Vec::new();
    for (ti, t) in prog.types.iter().enumerate() {
        if t.drop != pd || t.kind == TypeKind::Unsupported || t.variant_of.is_some() || t.private {
            continue;
        }
        let kind = match t.kind {
            TypeKind::Primitive(_) => "primitive",
            TypeKind::Struct if t.class && t.is_abstract => "abstract class",
            TypeKind::Struct if t.class => "class",
            TypeKind::Struct if t.c_struct => "c struct",
            TypeKind::Struct => "struct",
            TypeKind::Module => "module",
            TypeKind::Lib => "lib",
            TypeKind::Enum => "enum",
            TypeKind::Unsupported => continue,
        };
        let fields: Vec<Value> = t
            .fields
            .iter()
            .map(|f| {
                json!({
                    "name": f.name,
                    "type": ty(f.ty),
                    // Accessors other drops can't call are left out.
                    "accessor": f.accessor.filter(|_| !f.accessor_drop).map(|a| format!("{a:?}").to_lowercase()),
                    "default": f.default_span.map(text_of),
                })
            })
            .collect();
        let new = t
            .class_methods
            .get("new")
            .and_then(|v| v.first())
            .filter(|f| matches!(prog.func(**f).body, FuncBody::Constructor(_)))
            .map(|f| {
                let f = prog.func(*f);
                json!({
                    "private": t.private_new,
                    "params": f.params.iter().map(|p| json!({
                        "name": p.name, "type": ty(p.ty), "mode": format!("{:?}", p.mode).to_lowercase(),
                        "default": p.default.is_some(),
                    })).collect::<Vec<_>>(),
                })
            });
        types.push(json!({
            "name": t.name,
            "kind": kind,
            // An integer parameter as declared: `N : Int64` (SPEC §5).
            "params": t.params.iter().map(|p| {
                let g = &prog.params[p.0 as usize];
                if g.int { format!("{} : Int64", g.name) } else { g.name.clone() }
            }).collect::<Vec<_>>(),
            "copy": t.is_copy,
            "finalize": t.methods.contains_key("finalize"),
            "parent": t.parent.map(|p| prog.ty(p).name.clone()),
            "includes": t.includes.iter().map(|i| ty(*i)).collect::<Vec<_>>(),
            "variants": t.variants.iter().map(|v| prog.ty(*v).name.clone()).collect::<Vec<_>>(),
            "fields": fields,
            "new": new,
            "doc": doc(t.span),
        }));
        let _ = ti;
    }
    let keys = prog.func_keys();
    let mut functions = Vec::new();
    for (fi, f) in prog.funcs.iter().enumerate() {
        if f.drop != pd || f.private || f.name.starts_with('<') {
            continue;
        }
        let (owner, full) = match f.owner {
            Owner::Free => (None, f.name.clone()),
            Owner::Instance(t) => (
                Some(prog.ty(t).name.clone()),
                format!("{}#{}", prog.ty(t).name, f.name),
            ),
            Owner::Class(t) => (
                Some(prog.ty(t).name.clone()),
                format!("{}.{}", prog.ty(t).name, f.name),
            ),
        };
        let arity = f.params.len() + usize::from(matches!(f.owner, Owner::Instance(_)));
        let kind = match &f.body {
            FuncBody::Code(_) | FuncBody::Missing => "code",
            FuncBody::Intrinsic => "intrinsic",
            FuncBody::Abstract => "abstract",
            FuncBody::Constructor(_) => "constructor",
            FuncBody::Getter(_) => "getter",
            FuncBody::Setter(_) => "setter",
            FuncBody::Extern(_) => "c",
        };
        let symbol = match &f.body {
            FuncBody::Extern(e) => Some(prog.externs[*e].c_name.clone()),
            FuncBody::Code(_) | FuncBody::Missing => {
                Some(rain_mir::lower::symbol(&prog.drops[pd], &full, arity))
            }
            _ => None,
        };
        let id = FuncId(fi as u32);
        let forall: Vec<Value> = f
            .type_params
            .iter()
            .chain(prog.requires.get(&id).into_iter().flatten().map(|(_, r)| r))
            .map(|p| {
                let g = &prog.params[p.0 as usize];
                json!({
                    "name": g.name,
                    // An integer parameter is written `N : Int64` (SPEC §5).
                    "constraints": if g.int {
                        vec!["Int64".to_string()]
                    } else {
                        g.constraints.iter().map(|c| ty(*c)).collect::<Vec<_>>()
                    },
                })
            })
            .collect();
        let def = prog.def_spans.get(fi).copied().flatten();
        functions.push(json!({
            "name": full,
            "owner": owner,
            "kind": kind,
            "params": f.params.iter().map(|p| json!({
                "name": p.name,
                "type": ty(p.ty),
                "mode": format!("{:?}", p.mode).to_lowercase(),
                "default": p.default.as_ref().map(|e| text_of(e.span)),
            })).collect::<Vec<_>>(),
            "block": f.block.as_ref().map(|b| json!({
                "params": b.params.iter().map(|t| ty(*t)).collect::<Vec<_>>(),
                "muts": b.muts,
                "returns": ty(b.ret),
            })),
            "returns": ty(f.ret),
            "forall": forall,
            "symbol": symbol,
            "capabilities": caps.get(keys[fi].as_str()).copied().cloned().unwrap_or_default(),
            "doc": def.and_then(doc),
        }));
    }
    let constants: Vec<Value> = prog
        .consts
        .iter()
        .filter(|c| !c.hidden && !c.private && c.drop == pd)
        .map(|c| {
            json!({
                "name": c.name,
                "type": ty(c.ty),
                "symbol": rain_mir::lower::symbol(&prog.drops[pd], &format!("const {}", c.name), 0),
                "doc": doc(c.span),
            })
        })
        .collect();
    let deps: Vec<Value> = header
        .deps
        .iter()
        .map(|(n, h)| json!({"name": n, "interface_hash": h}))
        .collect();
    let files: Vec<Value> = header
        .files
        .iter()
        .map(|f| json!({"path": f.path, "text_hash": f.text_hash}))
        .collect();
    let (types, functions, constants, deps, files) = (
        Value::from(types),
        Value::from(functions),
        Value::from(constants),
        Value::from(deps),
        Value::from(files),
    );
    json!({
        "format": JSON_FORMAT,
        "compiler": header.compiler,
        "drop": header.drop,
        "namespace": header.namespace,
        "version": Value::Null,
        "std": header.std,
        "source_hash": header.source_hash,
        "interface_hash": header.interface_hash,
        "decl_hash": header.decl_hash,
        "body_hash": header.body_hash,
        "checksums": {
            "files": section_sum(&files),
            "dependencies": section_sum(&deps),
            "types": section_sum(&types),
            "functions": section_sum(&functions),
            "constants": section_sum(&constants),
        },
        "files": files,
        "dependencies": deps,
        "types": types,
        "functions": functions,
        "constants": constants,
    })
}

// ---------------------------------------------------------------------------
// `rain interface`.

/// `rain interface [DROP|FILE] [--format=json]`: prints a drop's interface
/// file as text (or the JSON file itself), or without a drop lists the
/// project's drops and their interface files.
pub fn command(what: Option<&str>, path: Option<&Path>, json_out: bool) -> std::process::ExitCode {
    use std::process::ExitCode;
    // A file named directly.
    if let Some(w) = what
        && (w.ends_with(".json") || w.ends_with(".bin"))
        && Path::new(w).is_file()
    {
        let json_path = Path::new(w).with_extension("json");
        return match dump_file(&json_path, json_out) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::from(1)
            }
        };
    }
    let path = path.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let project = crate::drop::load_with_interfaces(&path);
    let drops: Vec<&Drop> = project.drops.iter().chain(project.core.iter()).collect();
    let Some(w) = what else {
        // The list.
        let mut rows = Vec::new();
        for (i, d) in drops.iter().enumerate() {
            let state = if !eligible(&drops, i) {
                "no interface file (the drop being checked, or its tests)"
            } else if d.from_interface {
                "up to date"
            } else if d.interface.is_some() {
                "out of date (written for other source; the next check writes it again)"
            } else {
                "none yet (the next clean check writes it)"
            };
            let file = d
                .place
                .as_deref()
                .filter(|_| eligible(&drops, i))
                .map(|p| paths(&d.name, p).0.display().to_string());
            rows.push((d.name.clone(), state, file));
        }
        if json_out {
            let v: Vec<Value> = rows
                .iter()
                .map(|(n, s, f)| json!({"drop": n, "state": s, "file": f}))
                .collect();
            println!("{}", json!({"version": 1, "drops": v}));
        } else {
            for (n, s, f) in rows {
                println!("{n}: {s}");
                if let Some(f) = f {
                    println!("  {f}");
                }
            }
        }
        return ExitCode::SUCCESS;
    };
    let Some(d) = drops.iter().find(|d| d.name == w) else {
        let names: Vec<&str> = drops.iter().map(|d| d.name.as_str()).collect();
        eprintln!(
            "error: the project has no drop `{w}` (its drops: {})",
            names.join(", ")
        );
        return ExitCode::from(1);
    };
    let Some(place) = &d.place else {
        eprintln!("error: `{w}` has no interface file: it's the drop being checked");
        return ExitCode::from(1);
    };
    let (json_path, _) = paths(&d.name, place);
    match dump_file(&json_path, json_out) {
        Ok(text) => {
            if !d.from_interface && !json_out {
                println!(
                    "# note: written for other source than `{w}`'s today; the next clean check writes it again"
                );
            }
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(_) => {
            eprintln!(
                "error: `{w}` has no interface file yet: `rain check` writes one once the drop checks cleanly"
            );
            ExitCode::from(1)
        }
    }
}

/// The JSON file at `path`, as text: itself with `json`, else rendered.
fn dump_file(path: &Path, json_out: bool) -> Result<String, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    let v: Value =
        serde_json::from_str(&text).map_err(|e| format!("{} isn't JSON: {e}", path.display()))?;
    if json_out {
        return Ok(format!(
            "{}\n",
            serde_json::to_string_pretty(&v).expect("json")
        ));
    }
    Ok(render(&v))
}

/// Whether each section of an interface file's JSON matches its checksum.
pub fn sections_ok(v: &Value) -> Vec<(String, bool)> {
    ["files", "dependencies", "types", "functions", "constants"]
        .iter()
        .map(|s| {
            let ok = v["checksums"][*s].as_str() == Some(section_sum(&v[*s]).as_str());
            (s.to_string(), ok)
        })
        .collect()
}

/// An interface file's JSON as text: header, hashes, then each type,
/// function and constant as a signature, with its doc's first line.
pub fn render(v: &Value) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let s = |x: &Value| x.as_str().unwrap_or("").to_string();
    let _ = writeln!(out, "drop {} ({})", s(&v["drop"]), s(&v["namespace"]));
    let _ = writeln!(out, "format {} compiler {}", v["format"], s(&v["compiler"]));
    let _ = writeln!(out, "source hash    {}", s(&v["source_hash"]));
    let _ = writeln!(out, "interface hash {}", s(&v["interface_hash"]));
    let _ = writeln!(out, "decl hash      {}", s(&v["decl_hash"]));
    let _ = writeln!(out, "body hash      {}", s(&v["body_hash"]));
    let bad: Vec<String> = sections_ok(v)
        .into_iter()
        .filter(|(_, ok)| !ok)
        .map(|(n, _)| n)
        .collect();
    if bad.is_empty() {
        let _ = writeln!(out, "checksums ok");
    } else {
        let _ = writeln!(out, "checksums WRONG for: {}", bad.join(", "));
    }
    let _ = writeln!(out, "\nfiles:");
    for f in v["files"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "  {} {}", s(&f["path"]), s(&f["text_hash"]));
    }
    let _ = writeln!(out, "\nchecked against:");
    for d in v["dependencies"].as_array().into_iter().flatten() {
        let _ = writeln!(out, "  {} {}", s(&d["name"]), s(&d["interface_hash"]));
    }
    let doc = |out: &mut String, d: &Value, indent: &str| {
        if let Some(t) = d.as_str()
            && let Some(first) = t.lines().next()
        {
            let _ = writeln!(out, "{indent}# {first}");
        }
    };
    let params = |ps: &Value| -> String {
        ps.as_array()
            .into_iter()
            .flatten()
            .map(|p| {
                let mode = match p["mode"].as_str() {
                    Some("own") => "own ",
                    Some("mut") => "mut ",
                    _ => "",
                };
                let default = match &p["default"] {
                    Value::String(t) => format!(" = {t}"),
                    Value::Bool(true) => " = ...".to_string(),
                    _ => String::new(),
                };
                format!("{mode}{} : {}{default}", s(&p["name"]), s(&p["type"]))
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let _ = writeln!(out, "\ntypes:");
    for t in v["types"].as_array().into_iter().flatten() {
        doc(&mut out, &t["doc"], "  ");
        let ps: Vec<String> = t["params"]
            .as_array()
            .into_iter()
            .flatten()
            .map(s)
            .collect();
        let generic = if ps.is_empty() {
            String::new()
        } else {
            format!("({})", ps.join(", "))
        };
        let mut notes = Vec::new();
        if t["copy"] == true {
            notes.push("copied".to_string());
        }
        if t["finalize"] == true {
            notes.push("finalize".to_string());
        }
        if let Some(p) = t["parent"].as_str() {
            notes.push(format!("< {p}"));
        }
        for i in t["includes"].as_array().into_iter().flatten() {
            notes.push(format!("include {}", s(i)));
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("  [{}]", notes.join(", "))
        };
        let _ = writeln!(out, "  {} {}{generic}{notes}", s(&t["kind"]), s(&t["name"]));
        for f in t["fields"].as_array().into_iter().flatten() {
            let acc = f["accessor"].as_str().unwrap_or("private");
            let default = f["default"]
                .as_str()
                .map(|d| format!(" = {d}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "    {acc} {} : {}{default}",
                s(&f["name"]),
                s(&f["type"])
            );
        }
        if let Some(n) = t["new"].as_object() {
            let private = if n["private"] == true { "private " } else { "" };
            let _ = writeln!(out, "    {private}new({})", params(&n["params"]));
        }
        for vn in t["variants"].as_array().into_iter().flatten() {
            let _ = writeln!(out, "    variant {}", s(vn));
        }
    }
    let _ = writeln!(out, "\nfunctions:");
    for f in v["functions"].as_array().into_iter().flatten() {
        if matches!(
            f["kind"].as_str(),
            Some("getter" | "setter" | "constructor")
        ) {
            continue;
        }
        doc(&mut out, &f["doc"], "  ");
        let block = f["block"].as_object().map(|b| {
            let ps: Vec<String> = b["params"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, p)| {
                    let m = if b["muts"][i] == true { "mut " } else { "" };
                    format!("{m}{}", s(p))
                })
                .collect();
            format!(", & : {} -> {}", ps.join(", "), s(&b["returns"]))
        });
        let forall: Vec<String> = f["forall"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|g| {
                let cs: Vec<String> = g["constraints"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(s)
                    .collect();
                if cs.is_empty() {
                    s(&g["name"])
                } else {
                    format!("{} : {}", s(&g["name"]), cs.join(" & "))
                }
            })
            .collect();
        let forall = if forall.is_empty() {
            String::new()
        } else {
            format!(" forall {}", forall.join(", "))
        };
        let mut ps = params(&f["params"]);
        if let Some(b) = block {
            if ps.is_empty() {
                ps = b.trim_start_matches(", ").to_string();
            } else {
                ps.push_str(&b);
            }
        }
        let caps: Vec<String> = f["capabilities"]
            .as_array()
            .into_iter()
            .flatten()
            .map(s)
            .collect();
        let caps = if caps.is_empty() {
            String::new()
        } else {
            format!("  [uses {}]", caps.join(", "))
        };
        let kind = match f["kind"].as_str() {
            Some("code") | None => String::new(),
            Some(k) => format!("  ({k})"),
        };
        let ps = if ps.is_empty() {
            String::new()
        } else {
            format!("({ps})")
        };
        let _ = writeln!(
            out,
            "  def {}{ps} : {}{forall}{caps}{kind}",
            s(&f["name"]),
            s(&f["returns"])
        );
    }
    let _ = writeln!(out, "\nconstants:");
    for c in v["constants"].as_array().into_iter().flatten() {
        doc(&mut out, &c["doc"], "  ");
        let _ = writeln!(out, "  {} : {}", s(&c["name"]), s(&c["type"]));
    }
    out
}
