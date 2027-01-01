//! `rain test --cached` (docs/testing.md, "Cached tests"):
//! a test whose inputs haven't changed
//! since it last passed, with the same compiler build and flags, is
//! skipped and reported as cached. Results live in the content store
//! (`test_results`, [`crate::store`]), so a test that passed in any folder
//! on the machine with the same inputs counts in every other; what each
//! test reached last in this folder stays in the drop's definition index
//! (`test_inputs`, docs/index.md), for `rain ripple`.
//!
//! A test's inputs are the definitions it can reach, and the hash of each:
//! following what each function names after name resolution (calls, types,
//! constants, its parameters' defaults), a call to an abstract method or a
//! method of an abstract class to every method of that name and arity (as
//! `--affected`'s reach does), and from each type reached to the methods
//! the compiler calls without their being written (`to_s`, `==`, `hash`,
//! `finalize`, ...). The project's own definitions count by their text and
//! signature; another drop by its source hash; the standard library by the
//! compiler build. The drops' manifests, templates and embedded files
//! count too.
//!
//! A test that can reach the world outside the program never counts as
//! cached unless its drop says so (`test: cache_outside` in rain.yml): a
//! file, the network, the real environment, a process, C code, the real
//! or monotonic clock, real randomness, or the process's surroundings (its
//! id, arguments, host name, standard input). A test sees an environment,
//! wall clock, random source and files of its own unless it asks for the
//! real ones (runtime/rain_rt.c, "the world a test sees"); its files count
//! only for a test on the real ones, which one that can run programs, call
//! its project's C code or use Unix sockets has from its start, and the
//! real paths it read from its drop's folder are hashed with its result
//! ([`file_inputs`]). That's known from the standard library's
//! primitives the test reaches ([`outside_kind`]), and C functions of the
//! project's own `lib` blocks but those marked `@[NoOutside]`. Fuzz tests are never cached (they run for a
//! time and keep a corpus); property tests are, with their seed among the
//! flags.

use crate::drop::Project;
use crate::index::{self};
use rain_hir::{ExprKind, FuncBody, FuncId, Owner, Program};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Instance methods the compiler (or the standard library, through an
/// interface) calls without their being written: reaching a type reaches
/// its methods of these names (most of `rain_hir::public`'s list).
const IMPLICIT: &[&str] = &[
    "to_s", "inspect", "clone", "hash", "==", "!=", "===", "<=>", "=~", "size", "[]", "[]?", "[]=",
    "each", "finalize", "to_json", "to_yaml", "next!",
];

fn hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())[..10]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The kind of outside-world use (rain.yml's names, `manifest::OUTSIDE_KINDS`)
/// of a standard primitive, `owner.name`; `None` for one that only computes
/// or writes the program's own output.
pub fn outside_kind(owner: &str, name: &str) -> Option<&'static str> {
    match owner {
        "Os" => Some(match name {
            "write_out" | "flush_out" | "write_err" | "embed_read" | "test_choices" | "exit"
            | "error" | "error_message" | "error_kind" | "stack_low" => return None,
            // On a file or pipe something else opened, which is where the
            // outside world was reached.
            "fd_read" | "fd_write" | "fd_seek" | "fd_close" | "fd_info" | "fd_chmod"
            | "fd_truncate" | "fd_sync" | "fd_flock" | "fd_ready" | "fd_room" => return None,
            "read_file" | "read_bytes" | "file_info" | "list_dir" | "real_path" | "read_link"
            | "access" | "open_read" | "cwd" => "fs.read",
            "write_file" | "write_bytes" | "delete" | "rmdir" | "remove_tree" | "mkdir"
            | "rename" | "symlink" | "chmod" | "set_mtime" | "set_times" | "link"
            | "open_write" | "chdir" => "fs.write",
            // A test sees an environment of its own, a fixed clock, seeded
            // random bytes and UTC as the local zone (runtime/rain_rt.c,
            // "the world a test sees"), unless it asks for the real ones.
            // Named zones' files are the system's time zone database, read
            // like the standard library.
            "env_has" | "env_get" | "env_set" | "env_unset" | "env_keys" | "clock_real"
            | "random_bytes" | "zone_data" | "zone_name" => return None,
            "real_env" => "env",
            "real_clock" => "time",
            // The real files count by what the test reaches of them
            // ([`files_only`]).
            "real_files" => return None,
            // The monotonic clock and process id, only on real files.
            "temp_salt" => "time",
            "real_random" => "random",
            // Moves only a test's own clock.
            "clock_advance" => return None,
            // The same for every run of a build.
            "is_windows" => return None,
            n if n.starts_with("process_") || n.starts_with("pipe_") => "exec",
            // Real: the scheduler's deadlines are on it.
            "clock_mono" => "time",
            // pid, ppid, args, hostname, cpu_count, executable_path,
            // read_line (standard input), and any primitive added later.
            _ => "process",
        }),
        "Net" => match name {
            // Making or finding a connection.
            "connect"
            | "connect_ip"
            | "connect_result"
            | "connect_unix"
            | "listen"
            | "listen_reuse_port"
            | "listen_unix"
            | "accept"
            | "resolve"
            | "remove_socket_file"
            | "bind_udp"
            | "bind_udp_reuse_port"
            | "send_to" => Some("net"),
            "wait_until" => Some("time"),
            // On a socket or pipe something else opened (a pair of
            // connected sockets is the program's own).
            _ => None,
        },
        // Sleeping (`Scheduler.sleep`) only waits: in a test it moves the
        // test's own clock by its time, so what the test sees is the same on
        // every run.
        _ => None,
    }
}

/// Whether a standard primitive's outside-world use counts only for a test
/// on the real files: on its in-memory ones (runtime/rain_rt.c, "the files
/// a test sees"), the files' calls and `Os.temp_salt` reach nothing
/// outside the test.
pub fn files_only(owner: &str, name: &str) -> bool {
    owner == "Os"
        && (name == "temp_salt"
            || matches!(outside_kind(owner, name), Some("fs.read" | "fs.write")))
}

/// Why a test has the real files from its start instead of in-memory ones:
/// it can run programs (`exec`), call its project's C code (`ffi`) or use
/// Unix sockets, none of which see the test's own files, so they would mix
/// with the real ones unseen. `outside` is the primitive's or C function's
/// outside-world use.
fn needs_real_files(
    owner: &str,
    name: &str,
    outside: Option<&'static str>,
) -> Option<&'static str> {
    match outside {
        Some(k @ ("exec" | "ffi")) => Some(k),
        _ if owner == "Net"
            && matches!(name, "connect_unix" | "listen_unix" | "remove_socket_file") =>
        {
            Some("unix sockets")
        }
        _ => None,
    }
}

/// What a test reaches: its inputs' hash and list, and the kinds of
/// outside-world use among them.
pub struct TestInputs {
    pub hash: String,
    /// Each input (`drop|key`, `type drop|Name`, `drop drop`) and its hash.
    pub inputs: Vec<(String, String)>,
    pub outside: BTreeSet<&'static str>,
    /// For each kind of outside-world use, how the test reaches the first
    /// one found (function keys, the test's first).
    pub via: BTreeMap<&'static str, Vec<String>>,
    /// What of the real world it asks for instead of the test's own
    /// (`Time.use_real_clock`, `Random.use_real_source`, `ENV.use_real`):
    /// `clock`, `random`, `environment`, `files`. `rain audit` lists such
    /// tests.
    pub real: BTreeSet<&'static str>,
    /// Why it has the real files from its start (`exec`, `ffi`, `unix
    /// sockets`), if it does; `rain test` tells the test binary.
    pub real_files_from_start: Option<&'static str>,
}

/// What a standard primitive asks for of the real world instead of a
/// test's own (runtime/rain_rt.c, "the world a test sees").
pub fn real_world(owner: &str, name: &str) -> Option<&'static str> {
    match (owner, name) {
        ("Os", "real_clock") => Some("clock"),
        ("Os", "real_random") => Some("random"),
        ("Os", "real_env") => Some("environment"),
        ("Os", "real_files") => Some("files"),
        _ => None,
    }
}

/// Works out tests' inputs over one program; what's found about each
/// function is kept for the next test.
pub struct Inputs<'a> {
    p: &'a Program,
    project: &'a Project,
    keys: Vec<String>,
    /// Methods by name and arity, for calls through abstract methods.
    by_name: BTreeMap<(&'a str, usize), Vec<FuncId>>,
    /// Per program drop: a standard drop, and (for others) whether it was
    /// read from its interface file (counted by its source hash).
    std: Vec<bool>,
    whole: Vec<bool>,
    /// The flags, compiler build, manifests, templates and embedded files.
    base: String,
    /// Per function, once looked at: what it reaches next and its own
    /// input.
    funcs: BTreeMap<FuncId, Step>,
}

#[derive(Clone, Default)]
struct Step {
    funcs: Vec<FuncId>,
    /// Calls that dispatch at run time (an abstract method, or a method of
    /// an abstract class): by name and arity.
    dynamic: Vec<(String, usize)>,
    /// Types it can make values of (its owner and the types its code names;
    /// for the standard library, the owners of the class methods it calls).
    made: Vec<rain_hir::TypeId>,
    types: Vec<rain_hir::TypeId>,
    consts: Vec<usize>,
    input: Option<(String, String)>,
    outside: Option<&'static str>,
    /// `outside` counts only on the real files ([`files_only`]).
    files_only: bool,
    real: Option<&'static str>,
    /// It gives a test the real files from its start ([`needs_real_files`]).
    needs_real: Option<&'static str>,
}

impl<'a> Inputs<'a> {
    /// For the tests of `p` (loaded as `project`), run with `flags`.
    pub fn new(p: &'a Program, project: &'a Project, flags: &str) -> Inputs<'a> {
        let mut by_name: BTreeMap<(&str, usize), Vec<FuncId>> = BTreeMap::new();
        for (i, f) in p.funcs.iter().enumerate() {
            by_name
                .entry((f.name.as_str(), f.params.len()))
                .or_default()
                .push(FuncId(i as u32));
        }
        let find = |name: &str| {
            project
                .drops
                .iter()
                .chain(project.core.iter())
                .find(|d| d.name == name)
        };
        let std: Vec<bool> = p
            .drops
            .iter()
            .map(|n| find(n).is_none_or(|d| d.std))
            .collect();
        let whole: Vec<bool> = p
            .drops
            .iter()
            .map(|n| find(n).is_some_and(|d| !d.std && d.from_interface))
            .collect();
        let mut base = format!(
            "compiler {}\nflags {flags}\n",
            crate::check_cache::compiler_id()
        );
        for d in project.drops.iter().filter(|d| !d.std) {
            if let Some(m) = d.manifest_file {
                base.push_str(&format!(
                    "manifest {} {}\n",
                    d.name,
                    hash(&project.map.file(m).text)
                ));
            }
            for f in &d.files {
                for (name, id, _) in &f.templates {
                    base.push_str(&format!(
                        "template {name} {}\n",
                        hash(&project.map.file(*id).text)
                    ));
                }
                for call in &f.embeds {
                    for x in &call.files {
                        let mut h = Sha256::new();
                        h.update(&x.bytes);
                        let h: String = h.finalize()[..10]
                            .iter()
                            .map(|b| format!("{b:02x}"))
                            .collect();
                        base.push_str(&format!("embed {} {h}\n", x.id));
                    }
                }
            }
        }
        Inputs {
            p,
            project,
            keys: p.func_keys(),
            by_name,
            std,
            whole,
            base,
            funcs: BTreeMap::new(),
        }
    }

    /// What function `f` reaches next, its own input and its outside-world
    /// use.
    fn step(&mut self, f: FuncId) -> Step {
        if let Some(s) = self.funcs.get(&f) {
            return s.clone();
        }
        let p = self.p;
        let def = p.func(f);
        let std = self.std.get(def.drop).copied().unwrap_or(true);
        let mut s = Step::default();
        let mut calls: Vec<FuncId> = Vec::new();
        match &def.body {
            FuncBody::Code(b) if std => {
                // The standard library counts by the compiler build: only
                // its calls are followed (to what it calls back).
                fn walk(e: &rain_hir::Expr, out: &mut Vec<FuncId>) {
                    if let ExprKind::Call { func, .. } = &e.kind {
                        out.push(*func);
                    }
                    for c in e.children() {
                        walk(c, out);
                    }
                }
                walk(&b.expr, &mut calls);
            }
            FuncBody::Code(b) => {
                let mut refs = vec![rain_hir::refs_of(p, b)];
                for prm in &def.params {
                    if let Some(d) = &prm.default {
                        refs.push(rain_hir::refs_of(p, d));
                    }
                }
                for r in refs {
                    calls.extend(r.funcs);
                    s.types.extend(r.types);
                    s.consts.extend(r.consts.iter().map(|c| c.0 as usize));
                }
            }
            FuncBody::Intrinsic if std => {
                if let Owner::Class(t) | Owner::Instance(t) = def.owner {
                    let owner = &p.ty(t).name;
                    s.outside = outside_kind(owner, &def.name);
                    s.files_only = files_only(owner, &def.name);
                    s.real = real_world(owner, &def.name);
                    s.needs_real = needs_real_files(owner, &def.name, s.outside);
                }
            }
            FuncBody::Extern(_) if std => {
                let drop = &p.drops[def.drop];
                s.outside = match crate::caps::STD_C_DROPS.iter().find(|(n, _)| n == drop) {
                    Some((_, None)) => None,
                    Some((_, Some(c))) => Some(c.name()),
                    None => Some("ffi"),
                };
                s.needs_real = needs_real_files("", "", s.outside);
            }
            // Unless its drop marks it `@[NoOutside]` (decision 3a: SQLite
            // on `:memory:`).
            FuncBody::Extern(e) => {
                s.outside = (!p.externs[*e].no_outside).then_some("ffi");
                s.needs_real = needs_real_files("", "", s.outside);
            }
            FuncBody::Abstract => {
                s.dynamic.push((def.name.clone(), def.params.len()));
            }
            _ => {}
        }
        if !std && let Owner::Instance(t) | Owner::Class(t) = def.owner {
            s.types.push(t);
        }
        for c in calls {
            let cf = p.func(c);
            match cf.owner {
                // A method of an abstract class may be overridden.
                Owner::Instance(t) if p.ty(t).is_abstract => {
                    s.dynamic.push((cf.name.clone(), cf.params.len()));
                }
                // A class method (`new` included) can make a value of its
                // type.
                Owner::Class(t) => s.made.push(t),
                _ => {}
            }
            s.funcs.push(c);
        }
        s.made.extend(s.types.iter().copied());
        if !std && !self.whole.get(def.drop).copied().unwrap_or(false) {
            let text = p
                .def_spans
                .get(f.0 as usize)
                .copied()
                .flatten()
                .map(|sp| crate::check_cache::text_hash(&self.project.map, sp))
                .unwrap_or_else(|| format!("{:?}", std::mem::discriminant(&def.body)));
            let sig: Vec<String> = def
                .params
                .iter()
                .map(|x| format!("{:?} {} {}", x.mode, x.name, p.ty_name(x.ty)))
                .collect();
            s.input = Some((
                self.keys[f.0 as usize].clone(),
                hash(&format!(
                    "{text} ({}) {}",
                    sig.join(", "),
                    p.ty_name(def.ret)
                )),
            ));
        }
        self.funcs.insert(f, s.clone());
        s
    }

    /// Test function `test`'s inputs.
    pub fn of(&mut self, test: FuncId) -> TestInputs {
        self.walk(test, false)
    }

    /// Why test function `test` has the real files from its start, if it
    /// does ([`TestInputs::real_files_from_start`]): the same walk as
    /// [`Inputs::of`], which stops at the first reason, for a plain `rain
    /// test` that keeps no results.
    pub fn real_files_from_start(&mut self, test: FuncId) -> Option<&'static str> {
        self.walk(test, true).real_files_from_start
    }

    /// What `test` reaches; with `stop`, only until something gives it the
    /// real files from its start (the rest is then partial).
    fn walk(&mut self, test: FuncId, stop: bool) -> TestInputs {
        let p = self.p;
        let mut seen: BTreeSet<FuncId> = BTreeSet::new();
        let mut types: BTreeSet<rain_hir::TypeId> = BTreeSet::new();
        let mut consts: BTreeSet<usize> = BTreeSet::new();
        let mut inputs: BTreeMap<String, String> = BTreeMap::new();
        let mut outside = BTreeSet::new();
        let mut via: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
        let mut real = BTreeSet::new();
        let mut real_files_from_start = None;
        // Uses that count only on the real files, and how each is reached.
        let mut files_outside: BTreeSet<&'static str> = BTreeSet::new();
        let mut files_via: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
        // Who reached each function first, to say how an outside-world use
        // is reached.
        let mut from: BTreeMap<FuncId, FuncId> = BTreeMap::new();
        // Calls that dispatch at run time reach only the methods of types
        // whose values can exist: those the code reached names or makes
        // (with their parents), found as the walk goes.
        let mut made: BTreeSet<rain_hir::TypeId> = BTreeSet::new();
        let mut dynamic: BTreeSet<(String, usize)> = BTreeSet::new();
        let mut todo = vec![test];
        while let Some(f) = todo.pop() {
            if !seen.insert(f) {
                continue;
            }
            let s = self.step(f);
            for (name, n) in &s.dynamic {
                if dynamic.insert((name.clone(), *n)) {
                    // Only instance methods are dispatched to.
                    for g in self.by_name.get(&(name.as_str(), *n)).into_iter().flatten() {
                        if let Owner::Instance(t) = p.func(*g).owner
                            && made.contains(&t)
                        {
                            from.entry(*g).or_insert(f);
                            todo.push(*g);
                        }
                    }
                }
            }
            for t in &s.made {
                let mut at = Some(*t);
                while let Some(t) = at {
                    if !made.insert(t) {
                        break;
                    }
                    for (name, list) in &p.ty(t).methods {
                        for g in list {
                            if dynamic.contains(&(name.clone(), p.func(*g).params.len())) {
                                from.entry(*g).or_insert(f);
                                todo.push(*g);
                            }
                        }
                    }
                    at = p.ty(t).parent;
                }
            }
            if let Some((k, h)) = s.input {
                inputs.insert(k, h);
            }
            if let Some(kind) = s.outside {
                let (outside, via) = if s.files_only {
                    (&mut files_outside, &mut files_via)
                } else {
                    (&mut outside, &mut via)
                };
                if !via.contains_key(kind) {
                    let mut at = f;
                    let mut path = vec![self.keys[at.0 as usize].clone()];
                    while let Some(prev) = from.get(&at) {
                        at = *prev;
                        path.push(self.keys[at.0 as usize].clone());
                    }
                    path.reverse();
                    via.insert(kind, path);
                }
                outside.insert(kind);
            }
            real.extend(s.real);
            if real_files_from_start.is_none() {
                real_files_from_start = s.needs_real;
                if stop && real_files_from_start.is_some() {
                    break;
                }
            }
            for g in &s.funcs {
                from.entry(*g).or_insert(f);
            }
            todo.extend(s.funcs.iter().copied());
            for k in s.consts {
                if consts.insert(k) {
                    let c = &p.consts[k];
                    if !self.std.get(c.drop).copied().unwrap_or(true) {
                        let text = &self.project.map.file(c.span.file).text;
                        let start = c.span.start as usize;
                        let end = text[start..].find('\n').map_or(text.len(), |n| start + n);
                        inputs.insert(
                            format!("const {}|{}", p.drops[c.drop], c.name),
                            hash(&format!("{} : {}", &text[start..end], p.ty_name(c.ty))),
                        );
                    }
                    if let Some(v) = &c.value {
                        let r = rain_hir::refs_of(p, v);
                        todo.extend(r.funcs);
                        for t in r.types {
                            if types.insert(t) {
                                self.reach_type(t, &mut todo, &mut inputs);
                            }
                        }
                    }
                }
            }
            for t in s.types {
                if types.insert(t) {
                    self.reach_type(t, &mut todo, &mut inputs);
                }
            }
        }
        // Drops read from their interface files count as a whole.
        for f in &seen {
            let d = p.func(*f).drop;
            if self.whole.get(d).copied().unwrap_or(false) {
                let name = &p.drops[d];
                let version = self
                    .project
                    .drops
                    .iter()
                    .find(|x| &x.name == name)
                    .and_then(|x| x.interface.as_ref())
                    .map_or_else(String::new, |i| i.header().source_hash.clone());
                inputs.insert(format!("drop {name}"), version);
            }
        }
        // On its in-memory files a test reaches nothing outside through
        // them; on the real ones it does.
        if real_files_from_start.is_some() || real.contains("files") {
            outside.extend(files_outside);
            for (k, path) in files_via {
                via.entry(k).or_insert(path);
            }
        }
        let inputs: Vec<(String, String)> = inputs.into_iter().collect();
        let mut text = self.base.clone();
        text.push_str(&self.keys[test.0 as usize]);
        text.push('\n');
        for (k, h) in &inputs {
            text.push_str(&format!("{k} {h}\n"));
        }
        TestInputs {
            hash: hash(&text),
            inputs,
            outside,
            via,
            real,
            real_files_from_start,
        }
    }

    /// Type `t` reached: its declaration counts (for the project's own),
    /// and the methods the compiler calls on it are reached.
    fn reach_type(
        &self,
        t: rain_hir::TypeId,
        todo: &mut Vec<FuncId>,
        inputs: &mut BTreeMap<String, String>,
    ) {
        let p = self.p;
        let td = p.ty(t);
        // The standard library's types count by the compiler build, and
        // what their code does is followed through its calls.
        if self.std.get(td.drop).copied().unwrap_or(true) {
            return;
        }
        for name in IMPLICIT {
            todo.extend(td.methods.get(*name).into_iter().flatten());
        }
        let mut decl = format!(
            "{:?} copy={} class={} abstract={} parent={:?} includes={:?}\n",
            td.kind,
            td.is_copy,
            td.class,
            td.is_abstract,
            td.parent.map(|x| p.ty(x).name.clone()),
            td.includes
                .iter()
                .map(|x| p.ty_name(*x))
                .collect::<Vec<_>>()
        );
        for f in &td.fields {
            let default = f.default_span.map_or("", |d| {
                self.project
                    .map
                    .file(d.file)
                    .text
                    .get(d.start as usize..d.end as usize)
                    .unwrap_or("")
            });
            decl.push_str(&format!("{} : {} = {default}\n", f.name, p.ty_name(f.ty)));
            if let Some(e) = &f.default {
                todo.extend(rain_hir::refs_of(p, e).funcs);
            }
        }
        for v in &td.variants {
            for f in &p.ty(*v).fields {
                decl.push_str(&format!(
                    "{} {} : {}\n",
                    p.ty(*v).name,
                    f.name,
                    p.ty_name(f.ty)
                ));
            }
        }
        inputs.insert(
            format!("type {}|{}", p.drops[td.drop], td.name),
            hash(&decl),
        );
    }
}

/// The real files a test read through its in-memory ones, as the test
/// binary reported them (`\x1erain-file KIND PATH` on stderr; runtime/rain_rt.c,
/// "the files a test sees"): one `KIND PATH\tHASH` line each, sorted, with
/// [`file_input_hash`]'s hash now. `None` if one can't be named (`u`): the
/// result isn't kept.
pub fn file_inputs(seen: &BTreeSet<String>) -> Option<String> {
    let mut out = String::new();
    for line in seen {
        let (kind, path) = line.split_once(' ')?;
        if kind == "u" {
            return None;
        }
        out.push_str(&format!("{line}\t{}\n", file_input_hash(kind, path)));
    }
    Some(out)
}

/// What a test saw of a real path: `f` its kind and, for a file, its
/// contents' hash (`none` when it's missing); `l` a folder's entries, with
/// their kinds.
pub fn file_input_hash(kind: &str, path: &str) -> String {
    let kind_of = |t: std::fs::FileType| {
        if t.is_symlink() {
            "link"
        } else if t.is_dir() {
            "dir"
        } else {
            "file"
        }
    };
    if kind == "l" {
        let Ok(entries) = std::fs::read_dir(path) else {
            return "none".into();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .map(|e| {
                let t = e.file_type().map_or("other", kind_of);
                format!("{} {t}", e.file_name().to_string_lossy())
            })
            .collect();
        names.sort();
        return hash(&names.join("\n"));
    }
    match std::fs::symlink_metadata(path) {
        Err(_) => "none".into(),
        Ok(m) if m.file_type().is_symlink() => format!(
            "link {}",
            hash(
                &std::fs::read_link(path)
                    .unwrap_or_default()
                    .to_string_lossy()
            )
        ),
        Ok(m) if m.is_dir() => "dir".into(),
        Ok(_) => match std::fs::read(path) {
            Ok(bytes) => Sha256::digest(&bytes)[..10]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            Err(_) => "unreadable".into(),
        },
    }
}

/// Whether the real files a result's test read (as [`file_inputs`] wrote
/// them) are still as they were.
fn files_unchanged(files: &str) -> bool {
    files.lines().all(|line| {
        let Some((what, h)) = line.rsplit_once('\t') else {
            return false;
        };
        let Some((kind, path)) = what.split_once(' ') else {
            return false;
        };
        file_input_hash(kind, path) == h
    })
}

/// How many results each test keeps per flags (the newest), across every
/// folder that runs it.
const KEPT_RESULTS: i64 = 16;

/// A test's result to save: its key, flags, inputs, whether it passed, its
/// output and the real files it read ([`file_inputs`]).
pub type SavedResult<'a> = (&'a str, &'a str, &'a TestInputs, bool, &'a str, &'a str);

/// A cached result: the output it printed.
pub struct Cached {
    pub output: String,
}

/// Test results: in the content store, and what each test reached in the
/// definition index of the project at `path`.
pub struct Results {
    db: Option<rusqlite::Connection>,
    store: Option<rusqlite::Connection>,
}

impl Results {
    pub fn open(path: &Path) -> Results {
        let file = index::db_path(path);
        Results {
            db: index::open_write(&file).ok(),
            store: crate::store::open_write().ok(),
        }
    }

    /// The result to report for `test` instead of running it: it passed,
    /// in any folder, with these inputs and flags (the store is this
    /// compiler build's), and the real files it read through its in-memory
    /// ones are as they were.
    pub fn cached(&self, test: &str, flags: &str, inputs: &TestInputs) -> Option<Cached> {
        let db = self.store.as_ref()?;
        db.query_row(
            "SELECT output, files FROM test_results WHERE test = ?1 AND flags = ?2 AND inputs_hash = ?3 AND passed = 1",
            params![test, flags, inputs.hash],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .ok()
        .flatten()
        .filter(|(_, files)| files_unchanged(files))
        .map(|(output, _)| Cached { output })
    }

    /// Records the results of the tests that ran (one transaction): each
    /// test's key, flags, inputs, whether it passed, its output, and the
    /// real files it read ([`file_inputs`]).
    pub fn save(&mut self, results: &[SavedResult]) {
        if let Some(store) = self.store.as_mut() {
            Self::save_results(store, results);
        }
        let Some(db) = self.db.as_mut() else { return };
        let Ok(tx) = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) else {
            crate::timing_note("test inputs not saved: the index is busy");
            return;
        };
        for (test, flags, inputs, _, _, _) in results {
            let _ = tx.execute(
                "DELETE FROM test_inputs WHERE test = ?1 AND flags = ?2",
                params![test, flags],
            );
            for (k, h) in &inputs.inputs {
                let _ = tx.execute(
                    "INSERT OR REPLACE INTO test_inputs (test, flags, input, hash) VALUES (?1, ?2, ?3, ?4)",
                    params![test, flags, k, h],
                );
            }
        }
        if tx.commit().is_err() {
            crate::timing_note("test inputs not saved");
        }
    }

    /// The results themselves, in the store: kept by inputs, the last few
    /// of each test and flags, so undoing an edit finds the result from
    /// before it.
    fn save_results(store: &mut rusqlite::Connection, results: &[SavedResult]) {
        let Ok(tx) = store.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        else {
            crate::timing_note("test results not saved: the store is busy");
            return;
        };
        let now = crate::store::now();
        for (test, flags, inputs, passed, output, files) in results {
            let _ = tx.execute(
                "INSERT OR REPLACE INTO test_results (test, flags, inputs_hash, passed, output, used, files) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![test, flags, inputs.hash, passed, output, now, files],
            );
            let _ = tx.execute(
                "DELETE FROM test_results WHERE test = ?1 AND flags = ?2 AND inputs_hash NOT IN (SELECT inputs_hash FROM test_results WHERE test = ?1 AND flags = ?2 ORDER BY used DESC LIMIT ?3)",
                params![test, flags, KEPT_RESULTS],
            );
        }
        if tx.commit().is_err() {
            crate::timing_note("test results not saved");
        }
    }
}
