//! Codegen units known without their IR (docs/native.md, "Units known
//! without their IR").
//!
//! An object is keyed by its unit's IR, so a build used to generate the IR
//! of every unit just to learn that most hadn't changed. Here each unit
//! gets a *pre-key* from what its IR is made from, and the cache remembers,
//! per pre-key, the IR key the unit's IR had (and, for the program's own
//! units in a release build, the symbols its IR mentions, which decide the
//! other units' internal linkage): a unit whose pre-key is known, and
//! whose object is still in the cache, needs no IR at all.
//!
//! The pre-key is conservative: it hashes everything the IR generator
//! reads for the unit, by value.
//!
//! - the compiler build, the code generation options and the unit itself
//!   (its functions, flavor, tests);
//! - the program-wide tables: struct layouts, interfaces and vtables,
//!   constants, C functions, exports, `main`, tests, drops and embedded
//!   files;
//! - each of its functions' whole MIR (`Debug`, spans included), and the
//!   name and text of every file those spans are in (panic sites print
//!   their file, line and column);
//! - for each function they refer to (calls, fibers, vtable methods,
//!   `finalize` methods, any `FnId` in their MIR): its whole MIR when the
//!   unit might copy it in for inlining (another drop's, or generic code's
//!   instance, outside dev builds), followed in turn; else its signature,
//!   which is all a declaration needs.
//!
//! In debug builds of the compiler (which the tests use), and with
//! `RAIN_VERIFY_UNIT_KEYS=1`, every unit known this way has its IR
//! generated anyway, and a different IR key panics: a missing input is a
//! bug that would link stale code.

use rain_codegen_llvm as codegen;
use rain_diagnostics::{FileId, SourceMap};
use rain_mir::FnId;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::OnceLock;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What one function contributes: the hash of its whole MIR, the
/// functions it refers to, and the files its spans are in.
struct Full {
    hash: String,
    refs: Vec<u32>,
    files: Vec<u32>,
}

/// Pre-keys for a program's units.
pub struct Keyer<'a> {
    mir: &'a rain_mir::Program,
    map: &'a SourceMap,
    refs: rain_mir::FnRefs<'a>,
    full: Vec<OnceLock<Full>>,
    sig: Vec<OnceLock<String>>,
    files: Vec<OnceLock<String>>,
    program: String,
}

/// The numbers after each `pat` in `text` (`FnId(12)` gives 12).
fn numbers_after(text: &str, pat: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(pat) {
        rest = &rest[i + pat.len()..];
        let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(v) = n.parse() {
            out.push(v);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

impl<'a> Keyer<'a> {
    /// A keyer for `mir`.
    pub fn new(mir: &'a rain_mir::Program, map: &'a SourceMap) -> Keyer<'a> {
        let mut h = Sha256::new();
        h.update(crate::cache::compiler_id());
        h.update(format!(
            "abi {}\nstructs {:?}\ndyns {:?}\nvtables {:?}\nglobals {:?}\nexterns {:?}\nexports {:?}\nmain {:?}\ntests {:?}\ndescribe {:?}\n",
            codegen::ABI_VERSION,
            mir.structs,
            mir.dyns,
            mir.vtables,
            mir.globals,
            mir.externs,
            mir.exports,
            mir.main,
            mir.tests,
            mir.test_describe,
        ));
        // The test-only switch that keeps proven checks changes the code.
        if codegen::keep_checks() {
            h.update("keep checks\n");
        }
        for d in &mir.drops {
            h.update(format!(
                "drop {} {:?} {:?} {}\n",
                d.name, d.files, d.deps, d.core
            ));
        }
        for e in &mir.embeds {
            h.update(format!("embed {} {} ", e.id, e.path.display()));
            h.update(Sha256::digest(&e.bytes));
        }
        Keyer {
            mir,
            map,
            refs: mir.fn_refs(),
            full: (0..mir.funcs.len()).map(|_| OnceLock::new()).collect(),
            sig: (0..mir.funcs.len()).map(|_| OnceLock::new()).collect(),
            files: (0..map.files().count()).map(|_| OnceLock::new()).collect(),
            program: hex(&h.finalize()),
        }
    }

    fn full(&self, f: u32) -> &Full {
        self.full[f as usize].get_or_init(|| {
            let text = format!("{:?}", self.mir.funcs[f as usize]);
            let mut refs = numbers_after(&text, "FnId(");
            refs.extend(self.refs.of(f as usize).into_iter().map(|x| x.0));
            refs.sort_unstable();
            refs.dedup();
            refs.retain(|&r| r != f && (r as usize) < self.mir.funcs.len());
            let files = numbers_after(&text, "FileId(");
            Full {
                hash: hex(&Sha256::digest(text.as_bytes())),
                refs,
                files,
            }
        })
    }

    /// What a declaration of `f` and a call of it read: its symbol,
    /// parameters, result and size, where it's from, and whether it's
    /// quiet ([`rain_mir::quiet`]).
    fn sig(&self, f: u32) -> &str {
        self.sig[f as usize].get_or_init(|| {
            let g = &self.mir.funcs[f as usize];
            let size: usize = g.blocks.iter().map(|b| b.stmts.len() + 1).sum();
            let params = &g.locals[..g.params.min(g.locals.len())];
            let text = format!(
                "{} {} {:?} {:?} {} {} {} {} {size} {:?} {}",
                g.symbol,
                g.params,
                g.ret,
                params,
                g.drop,
                g.check_only,
                g.instance,
                g.skipped,
                g.parent,
                rain_mir::quiet(self.mir, FnId(f))
            );
            hex(&Sha256::digest(text.as_bytes()))
        })
    }

    fn file(&self, id: u32) -> &str {
        self.files
            .get(id as usize)
            .map(|c| {
                c.get_or_init(|| {
                    let f = self.map.file(FileId(id));
                    let mut h = Sha256::new();
                    h.update(f.name.as_bytes());
                    h.update([0]);
                    h.update(f.text.as_bytes());
                    hex(&h.finalize())
                })
                .as_str()
            })
            .unwrap_or("")
    }

    /// The pre-key of `unit` (see the module's documentation).
    pub fn key(&self, unit: &codegen::Unit, opts: &codegen::Options) -> String {
        let mut h = Sha256::new();
        h.update(&self.program);
        h.update(format!("{unit:?}\n"));
        let mut done: BTreeSet<u32> = BTreeSet::new();
        let mut sigs: BTreeSet<u32> = BTreeSet::new();
        let mut files: BTreeSet<u32> = BTreeSet::new();
        let mut todo: Vec<u32> = unit.funcs.iter().map(|f| f.0).collect();
        todo.extend(unit.tests.iter().flatten().map(|f| f.0));
        if let Some(e) = &unit.eval_entry {
            todo.push(e.func.0);
        }
        let here: BTreeSet<u32> = todo.iter().copied().collect();
        while let Some(f) = todo.pop() {
            if !done.insert(f) {
                continue;
            }
            let full = self.full(f);
            files.extend(full.files.iter().copied());
            for &r in &full.refs {
                let g = &self.mir.funcs[r as usize];
                let copied = !unit.dev && !g.check_only && (g.drop != unit.drop || g.instance);
                if here.contains(&r) || copied {
                    todo.push(r);
                } else {
                    sigs.insert(r);
                }
            }
        }
        for f in &done {
            h.update(format!("full {f} {}\n", self.full(*f).hash));
        }
        for f in sigs.difference(&done) {
            h.update(format!("sig {f} {}\n", self.sig(*f)));
        }
        for f in &files {
            h.update(format!("file {f} {}\n", self.file(*f)));
        }
        crate::native::key("prekey", &hex(&h.finalize()), opts)
    }
}

/// What the cache remembers for a pre-key: the symbols the unit's IR
/// mentions, and its IR key for each set of its functions given internal
/// linkage (`""` when none are: dev builds and libraries).
#[derive(Default)]
pub struct Record {
    /// The symbols its IR mentions ([`codegen::mentions`]).
    pub mentions: Vec<String>,
    /// IR key by hash of the internal set.
    pub objects: BTreeMap<String, String>,
}

/// Where the record for `prekey` is: `units/ID/PREKEY.json`, this compiler
/// build's (its pre-keys hash its build).
pub fn record_path(prekey: &str) -> PathBuf {
    crate::native::cache_dir()
        .join("units")
        .join(crate::cache::identity())
        .join(format!("{prekey}.json"))
}

/// The record for `prekey`, if any (marking it used).
pub fn read(prekey: &str) -> Option<Record> {
    let p = record_path(prekey);
    let text = std::fs::read_to_string(&p).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let mentions = v["mentions"]
        .as_array()?
        .iter()
        .map(|m| m.as_str().map(String::from))
        .collect::<Option<_>>()?;
    let objects = v["objects"]
        .as_object()?
        .iter()
        .map(|(k, o)| Some((k.clone(), o.as_str()?.to_string())))
        .collect::<Option<_>>()?;
    crate::cache::used(&p);
    Some(Record { mentions, objects })
}

/// Saves the record for `prekey`.
pub fn write(prekey: &str, r: &Record) {
    let v = serde_json::json!({"mentions": r.mentions, "objects": r.objects});
    let _ = crate::cache::write_atomic(&record_path(prekey), v.to_string().as_bytes());
}

/// The hash of an internal set (`""` for none).
pub fn internal_hash(syms: &[String]) -> String {
    if syms.is_empty() {
        return String::new();
    }
    hex(&Sha256::digest(syms.join("\n").as_bytes())[..16])
}

/// Whether units known without IR are checked by generating it anyway.
pub fn verify() -> bool {
    cfg!(debug_assertions) || std::env::var_os("RAIN_VERIFY_UNIT_KEYS").is_some()
}
