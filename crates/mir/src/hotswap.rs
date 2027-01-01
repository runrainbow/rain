//! Hot swap for `rain dev` (SPEC §16): merges a newly lowered program into
//! the one a running interpreter holds.
//!
//! Functions, structs, interfaces, vtables, C functions and constants are
//! matched by names that survive edits: a function's linker symbol, or for
//! a proc's or spawned block's body its parent's name and its place in the
//! parent ([`Function::parent`]); a struct's name, or for a proc's captures
//! the proc's name. A function whose new body differs (positions included,
//! so panic reports stay right) is appended under a new id, and every
//! reference to the old version is redirected to it: calls in other
//! functions, vtables (so existing proc values and interface values run
//! the new code), `finalize` methods, constants. The old body's native
//! code stays where it was, so a frame already running it finishes it;
//! once the patch is loaded, its MIR keeps only what such a frame needs
//! ([`retire_replaced`]).
//!
//! The driver only asks for a swap when the program's declarations are
//! unchanged. What can still make one impossible, such as a proc whose
//! captures changed while values of the old one may exist, is an error
//! that tells the driver to restart instead.

use crate::*;
use std::collections::{BTreeMap, BTreeSet};

/// What a swap did.
#[derive(Debug, Default)]
pub struct Swap {
    /// Functions whose code changed, by readable name (`main's proc #1`),
    /// leaving out ones that only moved.
    pub changed: Vec<String>,
    /// Functions added or updated, moved ones included.
    pub replaced: usize,
    /// Each function appended (ids from the old program's length on, in
    /// order), with the old function it replaces, or `None` for one new
    /// to the program (a new generic instance or proc).
    pub appended: Vec<(FnId, Option<FnId>)>,
}

/// The stable name of every function ([`Function::parent`]).
pub fn fn_keys(p: &Program) -> Vec<String> {
    let mut keys: Vec<Option<String>> = vec![None; p.funcs.len()];
    fn key(p: &Program, i: usize, keys: &mut Vec<Option<String>>, depth: usize) -> String {
        if let Some(k) = &keys[i] {
            return k.clone();
        }
        let f = &p.funcs[i];
        let k = match f.parent {
            Some((parent, n)) if depth < 64 => {
                format!("{}/{n}", key(p, parent.0 as usize, keys, depth + 1))
            }
            _ => f.symbol.clone(),
        };
        keys[i] = Some(k.clone());
        k
    }
    (0..p.funcs.len())
        .map(|i| key(p, i, &mut keys, 0))
        .collect()
}

/// A readable name for function `i`: its own, or `main's block #1` for a
/// proc's or spawned block's body.
pub fn describe(p: &Program, i: usize) -> String {
    let f = &p.funcs[i];
    match f.parent {
        Some((parent, n)) => format!("{}'s block #{}", describe(p, parent.0 as usize), n + 1),
        None => f.name.clone(),
    }
}

/// The stable name of every struct: its own, except a proc's captures,
/// named after the proc.
fn struct_keys(p: &Program, fkeys: &[String]) -> Vec<String> {
    let mut keys: Vec<String> = p.structs.iter().map(|s| s.name.clone()).collect();
    for (i, f) in p.funcs.iter().enumerate() {
        if f.parent.is_some()
            && let Some(LocalDecl {
                ty: Ty::Struct(s),
                kind: LocalKind::SelfParam(_),
                ..
            }) = f.locals.first()
            && p.structs[*s as usize].name.ends_with(" env")
        {
            keys[*s as usize] = format!("env of {}", fkeys[i]);
        }
    }
    keys
}

/// Whether a struct's fields hold an opaque generic parameter, as the
/// check-only copies of generic code make (see [`Ty::Param`]).
fn opaque(s: &StructDef) -> bool {
    fn has(t: &Ty) -> bool {
        match t {
            Ty::Param(_) => true,
            Ty::Union(ms) => ms.iter().any(has),
            Ty::Array(e)
            | Ty::Shared(e)
            | Ty::Weak(e)
            | Ty::Atomic(e)
            | Ty::Fiber(e)
            | Ty::StaticArray(e, _)
            | Ty::Ptr(e) => has(e),
            _ => false,
        }
    }
    s.fields.iter().any(|(_, t)| has(t))
}

/// A C function's key: its C name and its types, since one C function
/// may be bound several times with different types (`memcpy` in std's
/// `compress`, `zstd` and `tls`), and each binding is its own entry.
fn extern_key(e: &ExternFn, skeys: &[String], dkeys: &[String]) -> String {
    let params: Vec<String> = e.params.iter().map(|t| ty_key(t, skeys, dkeys)).collect();
    format!(
        "{}({}) {}",
        e.c_name,
        params.join(", "),
        ty_key(&e.ret, skeys, dkeys)
    )
}

/// A type as text, with structs and interfaces by key.
fn ty_key(t: &Ty, skeys: &[String], dkeys: &[String]) -> String {
    match t {
        Ty::Struct(s) => format!("struct {}", skeys[*s as usize]),
        Ty::Dyn(d) => format!("dyn {}", dkeys[*d as usize]),
        Ty::Union(ms) => {
            let parts: Vec<String> = ms.iter().map(|m| ty_key(m, skeys, dkeys)).collect();
            format!("union({})", parts.join(", "))
        }
        Ty::Array(e) => format!("array({})", ty_key(e, skeys, dkeys)),
        Ty::Shared(e) => format!("shared({})", ty_key(e, skeys, dkeys)),
        Ty::Weak(e) => format!("weak({})", ty_key(e, skeys, dkeys)),
        Ty::Atomic(e) => format!("atomic({})", ty_key(e, skeys, dkeys)),
        Ty::Fiber(e) => format!("fiber({})", ty_key(e, skeys, dkeys)),
        Ty::Ptr(e) => format!("ptr({})", ty_key(e, skeys, dkeys)),
        Ty::StaticArray(e, n) => format!("static_array({}, {n:?})", ty_key(e, skeys, dkeys)),
        other => format!("{other:?}"),
    }
}

/// Id translations for [`remap_function`] and friends.
struct Maps<'a> {
    f: &'a dyn Fn(FnId) -> FnId,
    s: &'a dyn Fn(u32) -> u32,
    d: &'a dyn Fn(u32) -> u32,
    v: &'a dyn Fn(u32) -> u32,
    e: &'a dyn Fn(u32) -> u32,
    g: &'a dyn Fn(u32) -> u32,
}

fn remap_ty(t: &Ty, m: &Maps) -> Ty {
    match t {
        Ty::Struct(s) => Ty::Struct((m.s)(*s)),
        Ty::Dyn(d) => Ty::Dyn((m.d)(*d)),
        Ty::Union(ms) => Ty::Union(ms.iter().map(|x| remap_ty(x, m)).collect()),
        Ty::Array(e) => Ty::Array(Box::new(remap_ty(e, m))),
        Ty::Shared(e) => Ty::Shared(Box::new(remap_ty(e, m))),
        Ty::Weak(e) => Ty::Weak(Box::new(remap_ty(e, m))),
        Ty::Atomic(e) => Ty::Atomic(Box::new(remap_ty(e, m))),
        Ty::Fiber(e) => Ty::Fiber(Box::new(remap_ty(e, m))),
        Ty::Ptr(e) => Ty::Ptr(Box::new(remap_ty(e, m))),
        Ty::StaticArray(e, n) => Ty::StaticArray(Box::new(remap_ty(e, m)), *n),
        other => other.clone(),
    }
}

fn remap_callee(c: &Callee, m: &Maps) -> Callee {
    match c {
        Callee::Fn(f) => Callee::Fn((m.f)(*f)),
        Callee::Extern(e) => Callee::Extern((m.e)(*e)),
        Callee::Dyn(d, slot) => Callee::Dyn((m.d)(*d), *slot),
        Callee::DynCatch(d, s) => Callee::DynCatch((m.d)(*d), (m.s)(*s)),
        other => *other,
    }
}

fn remap_rvalue(r: &Rvalue, m: &Maps) -> Rvalue {
    match r {
        Rvalue::Struct(s, os) => Rvalue::Struct((m.s)(*s), os.clone()),
        Rvalue::Call(c, os) => Rvalue::Call(remap_callee(c, m), os.clone()),
        Rvalue::Global(g) => Rvalue::Global((m.g)(*g)),
        Rvalue::Variant(t, i, o) => Rvalue::Variant(remap_ty(t, m), *i, o.clone()),
        Rvalue::Array(t, os) => Rvalue::Array(remap_ty(t, m), os.clone()),
        Rvalue::Dyn(v, o) => Rvalue::Dyn((m.v)(*v), o.clone()),
        Rvalue::Spawn(s, f, os, site) => Rvalue::Spawn(s.clone(), (m.f)(*f), os.clone(), *site),
        Rvalue::ParMap(f, os, a) => Rvalue::ParMap((m.f)(*f), os.clone(), a.clone()),
        other => other.clone(),
    }
}

fn remap_statement(s: &Statement, m: &Maps) -> Statement {
    match s {
        Statement::Assign(p, r) => Statement::Assign(p.clone(), remap_rvalue(r, m)),
        Statement::Detach(f, os) => Statement::Detach((m.f)(*f), os.clone()),
        Statement::Drop(p, t, why) => Statement::Drop(p.clone(), remap_ty(t, m), *why),
        other => other.clone(),
    }
}

/// `f`, a function of `p`, with what it refers to remapped by `m`.
fn remap_function(f: &Function, p: &Program, m: &Maps) -> Function {
    let mut out = f.clone();
    out.ret = remap_ty(&f.ret, m);
    out.parent = f.parent.map(|(p, n)| ((m.f)(p), n));
    for l in &mut out.locals {
        l.ty = remap_ty(&l.ty, m);
    }
    for b in &mut out.blocks {
        for (s, _) in &mut b.stmts {
            *s = remap_statement(s, m);
            // Testing an abstract class's value (`is_a?`) names vtables,
            // which are numbered by the program they came from; a union's
            // members are positions, which stay.
            if let Statement::Assign(_, Rvalue::IsMember(op, members)) = s
                && let Operand::Copy(pl)
                | Operand::Move(pl, _)
                | Operand::Ref(pl)
                | Operand::RefMut(pl) = op
                && matches!(p.place_ty(f, pl), Ty::Dyn(_))
            {
                for v in members.iter_mut() {
                    *v = (m.v)(*v);
                }
            }
        }
    }
    out
}

/// Points every call, spawn and detach in `f` at `to(callee)`, in place.
fn redirect_calls(f: &mut Function, to: &dyn Fn(FnId) -> FnId) {
    for b in &mut f.blocks {
        for (s, _) in &mut b.stmts {
            match s {
                Statement::Assign(
                    _,
                    Rvalue::Call(Callee::Fn(g), _)
                    | Rvalue::Spawn(_, g, _, _)
                    | Rvalue::ParMap(g, _, _),
                )
                | Statement::Detach(g, _) => *g = to(*g),
                _ => {}
            }
        }
    }
}

/// `Debug` output without positions: every `Span { .. }` becomes `Span`.
fn strip_spans(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("Span {") {
        out.push_str(&rest[..i]);
        out.push_str("Span");
        match rest[i..].find('}') {
            Some(j) => rest = &rest[i + j + 1..],
            None => rest = "",
        }
    }
    out.push_str(rest);
    out
}

/// `Debug` output with each position in `file` made relative to `base`:
/// `Span { file: FileId(F), start: S, end: E }` becomes `start: S-base,
/// end: E-base` when `F` is `file`. Two versions of a function that differ
/// only in where the function sits in its file then print the same.
fn relative_spans(s: &str, file: u32, base: u32) -> String {
    const HEAD: &str = "Span { file: FileId(";
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(HEAD) {
        out.push_str(&rest[..i]);
        let tail = &rest[i + HEAD.len()..];
        let parsed = (|| {
            let (f, t) = tail.split_once(")")?;
            let t = t.strip_prefix(", start: ")?;
            let (a, t) = t.split_once(", end: ")?;
            let (b, t) = t.split_once(" }")?;
            Some((
                f.parse::<u32>().ok()?,
                a.parse::<i64>().ok()?,
                b.parse::<i64>().ok()?,
                t,
            ))
        })();
        match parsed {
            Some((f, a, b, t)) if f == file => {
                let base = i64::from(base);
                out.push_str(&format!(
                    "{HEAD}{f}), start: {}, end: {} }}",
                    a - base,
                    b - base
                ));
                rest = t;
            }
            _ => {
                out.push_str(HEAD);
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The running program's names, kept up to date across swaps so a swap's
/// work depends on the new code, not on the program's size: each
/// function's, struct's, interface's, vtable's, C function's and constant's
/// key, the current version of each key, and who calls each function.
pub struct Index {
    fkeys: Vec<String>,
    fns: BTreeMap<String, u32>,
    skeys: Vec<String>,
    structs: BTreeMap<String, u32>,
    dkeys: Vec<String>,
    dyns: BTreeMap<String, u32>,
    externs: BTreeMap<String, u32>,
    globals: BTreeMap<String, u32>,
    vtables: BTreeMap<String, u32>,
    /// For each function, the functions whose code calls it.
    callers: BTreeMap<u32, Vec<u32>>,
}

/// The functions `f`'s code calls, spawns or detaches.
/// The functions `f` calls, spawns or maps over.
pub fn callees_of(f: &Function) -> Vec<FnId> {
    callees(f)
}

fn callees(f: &Function) -> Vec<FnId> {
    let mut out = Vec::new();
    for b in &f.blocks {
        for (s, _) in &b.stmts {
            match s {
                Statement::Assign(
                    _,
                    Rvalue::Call(Callee::Fn(g), _)
                    | Rvalue::Spawn(_, g, _, _)
                    | Rvalue::ParMap(g, _, _),
                )
                | Statement::Detach(g, _) => out.push(*g),
                _ => {}
            }
        }
    }
    out
}

impl Index {
    /// The function whose key ([`fn_keys`]) is `key`: after a merge that
    /// replaced it, the replacement.
    pub fn func(&self, key: &str) -> Option<FnId> {
        self.fns.get(key).map(|&i| FnId(i))
    }

    /// The index of a whole program.
    pub fn new(p: &Program) -> Index {
        let fkeys = fn_keys(p);
        let skeys = struct_keys(p, &fkeys);
        let dkeys: Vec<String> = p.dyns.iter().map(|d| d.name.clone()).collect();
        let mut idx = Index {
            fns: BTreeMap::new(),
            structs: BTreeMap::new(),
            dyns: BTreeMap::new(),
            externs: BTreeMap::new(),
            globals: BTreeMap::new(),
            vtables: BTreeMap::new(),
            callers: BTreeMap::new(),
            fkeys,
            skeys,
            dkeys,
        };
        idx.fns = idx
            .fkeys
            .iter()
            .enumerate()
            .map(|(i, k)| (k.clone(), i as u32))
            .collect();
        idx.structs = idx
            .skeys
            .iter()
            .enumerate()
            .map(|(i, k)| (k.clone(), i as u32))
            .collect();
        idx.dyns = idx
            .dkeys
            .iter()
            .enumerate()
            .map(|(i, k)| (k.clone(), i as u32))
            .collect();
        idx.externs = p
            .externs
            .iter()
            .enumerate()
            .map(|(i, e)| (extern_key(e, &idx.skeys, &idx.dkeys), i as u32))
            .collect();
        idx.globals = p
            .globals
            .iter()
            .enumerate()
            .map(|(i, g)| (g.0.clone(), i as u32))
            .collect();
        for (i, v) in p.vtables.iter().enumerate() {
            let k = idx.vtable_key(v);
            idx.vtables.insert(k, i as u32);
        }
        for (i, f) in p.funcs.iter().enumerate() {
            for g in callees(f) {
                idx.callers.entry(g.0).or_default().push(i as u32);
            }
        }
        idx
    }

    fn vtable_key(&self, v: &VTable) -> String {
        format!(
            "{}|{}",
            self.dkeys[v.dyn_ as usize],
            ty_key(&v.ty, &self.skeys, &self.dkeys)
        )
    }
}

/// Merges `new` into `old` (see the module docs). On an error, `old` is
/// unchanged and the program has to restart.
pub fn merge(old: &mut Program, new: &Program) -> Result<Swap, String> {
    let mut idx = Index::new(old);
    merge_indexed(old, &mut idx, new)
}

/// [`merge`] with the running program's [`Index`], which it updates.
pub fn merge_indexed(old: &mut Program, idx: &mut Index, new: &Program) -> Result<Swap, String> {
    let nfk = fn_keys(new);
    let nsk = struct_keys(new, &nfk);
    let ndk: Vec<String> = new.dyns.iter().map(|d| d.name.clone()).collect();
    let nvk: Vec<String> = new
        .vtables
        .iter()
        .map(|v| format!("{}|{}", ndk[v.dyn_ as usize], ty_key(&v.ty, &nsk, &ndk)))
        .collect();
    // Constants can't change here (the declarations didn't).
    for (name, _) in &new.globals {
        if !idx.globals.contains_key(name.as_str()) {
            return Err(format!("constant `{name}` is new"));
        }
    }
    // Ids in `new` that exist in `old`; new ones get appended ids.
    fn assign(
        keys: &[String],
        olds: &BTreeMap<String, u32>,
        next: usize,
    ) -> (Vec<u32>, Vec<usize>) {
        let mut map = Vec::with_capacity(keys.len());
        let mut added = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            match olds.get(k) {
                Some(&o) => map.push(o),
                None => {
                    map.push((next + added.len()) as u32);
                    added.push(i);
                }
            }
        }
        (map, added)
    }
    let (smap, sadd) = assign(&nsk, &idx.structs, old.structs.len());
    let (dmap, dadd) = assign(&ndk, &idx.dyns, old.dyns.len());
    let nek: Vec<String> = new
        .externs
        .iter()
        .map(|e| extern_key(e, &nsk, &ndk))
        .collect();
    let (emap, eadd) = assign(&nek, &idx.externs, old.externs.len());
    let ngk: Vec<String> = new.globals.iter().map(|g| g.0.clone()).collect();
    let (gmap, _) = assign(&ngk, &idx.globals, old.globals.len());
    let (vmap, vadd) = assign(&nvk, &idx.vtables, old.vtables.len());
    // Which functions changed: compare each with its old version, ids
    // translated (a call compares by the callee's name).
    let placeholder = |i: usize| FnId(u32::MAX - i as u32);
    let tentative: Vec<FnId> = nfk
        .iter()
        .enumerate()
        .map(|(i, k)| idx.fns.get(k).map_or(placeholder(i), |&o| FnId(o)))
        .collect();
    let compare_maps = Maps {
        f: &|f| tentative[f.0 as usize],
        s: &|s| smap[s as usize],
        d: &|d| dmap[d as usize],
        v: &|v| vmap[v as usize],
        e: &|e| emap[e as usize],
        g: &|g| gmap[g as usize],
    };
    let mut changed: Vec<usize> = Vec::new();
    // Functions that only moved in their file (an edit above them changed
    // its length): their code stays, and they take their new positions,
    // which `rain dev` reads to report panics in them where they are now.
    let mut moved: Vec<(u32, Function)> = Vec::new();
    // Stubs (code left unlowered) whose function moved: the old function
    // and its new span. Only the span changes, which is what a program
    // whose panic sites count from their function's start needs.
    let mut stub_moved: Vec<(u32, rain_diagnostics::Span)> = Vec::new();
    let mut swap = Swap::default();
    for (i, f) in new.funcs.iter().enumerate() {
        let Some(&o) = idx.fns.get(&nfk[i]) else {
            if f.skipped {
                // A stub stands for unchanged code, which must exist.
                return Err(format!("`{}` has no code to keep", f.name));
            }
            changed.push(i);
            continue;
        };
        if f.skipped {
            // Unchanged: the old code stays, at its new place if it moved.
            if f.span != old.funcs[o as usize].span
                && f.span.file == old.funcs[o as usize].span.file
            {
                stub_moved.push((o, f.span));
            }
            continue;
        }
        let mut g = remap_function(f, new, &compare_maps);
        let of = &old.funcs[o as usize];
        if f.parent.is_some() {
            // A proc's or block's name and symbol number it by where
            // lowering reached it, which differs when only some functions
            // are lowered; it's matched by its parent and place instead.
            g.name.clone_from(&of.name);
            g.symbol.clone_from(&of.symbol);
        }
        let a = format!("{g:?}");
        let b = format!("{of:?}");
        if a != b {
            let ra = relative_spans(&a, g.span.file.0, g.span.start);
            let rb = relative_spans(&b, of.span.file.0, of.span.start);
            if ra == rb {
                g.name.clone_from(&of.name);
                g.symbol.clone_from(&of.symbol);
                moved.push((o, g));
                continue;
            }
            if strip_spans(&a) != strip_spans(&b) && !f.check_only {
                swap.changed.push(describe(new, i));
            }
            changed.push(i);
        }
    }
    // A struct both programs have must keep its layout: values of it may
    // be alive. One holding an opaque generic parameter belongs to the
    // check-only copy of generic code, which never runs, so no value of it
    // exists; its name (`Hash(T, Bool)`) doesn't say whose `T` it is, so
    // two different ones can share it.
    for (i, s) in new.structs.iter().enumerate() {
        if let Some(&o) = idx.structs.get(&nsk[i]) {
            let os = &old.structs[o as usize];
            if opaque(s) || opaque(os) {
                continue;
            }
            let fields = |st: &StructDef, sk: &[String], dk: &[String]| -> Vec<String> {
                st.fields
                    .iter()
                    .map(|(n, t)| format!("{n}: {}", ty_key(t, sk, dk)))
                    .collect()
            };
            if fields(s, &nsk, &ndk) != fields(os, &idx.skeys, &idx.dkeys) {
                let what = if nsk[i].starts_with("env of ") {
                    "what a proc captures changed".to_string()
                } else {
                    format!("the fields of `{}` changed", s.name)
                };
                return Err(what);
            }
        }
    }
    // Final ids: changed functions are appended.
    let base = old.funcs.len();
    let mut fmap: Vec<FnId> = tentative.clone();
    for (n, &i) in changed.iter().enumerate() {
        fmap[i] = FnId((base + n) as u32);
    }
    let maps = Maps {
        f: &|f| fmap[f.0 as usize],
        s: &|s| smap[s as usize],
        d: &|d| dmap[d as usize],
        v: &|v| vmap[v as usize],
        e: &|e| emap[e as usize],
        g: &|g| gmap[g as usize],
    };
    for &i in &sadd {
        let mut st = new.structs[i].clone();
        for (_, t) in &mut st.fields {
            *t = remap_ty(t, &maps);
        }
        st.finalize = st.finalize.map(|f| fmap[f.0 as usize]);
        idx.structs.insert(nsk[i].clone(), old.structs.len() as u32);
        idx.skeys.push(nsk[i].clone());
        old.structs.push(st);
    }
    for &i in &dadd {
        let mut d = new.dyns[i].clone();
        for slot in &mut d.slots {
            for (t, _) in &mut slot.params {
                *t = remap_ty(t, &maps);
            }
            slot.ret = remap_ty(&slot.ret, &maps);
        }
        idx.dyns.insert(ndk[i].clone(), old.dyns.len() as u32);
        idx.dkeys.push(ndk[i].clone());
        old.dyns.push(d);
    }
    for &i in &eadd {
        let mut e = new.externs[i].clone();
        for t in &mut e.params {
            *t = remap_ty(t, &maps);
        }
        e.ret = remap_ty(&e.ret, &maps);
        idx.externs.insert(nek[i].clone(), old.externs.len() as u32);
        old.externs.push(e);
    }
    for &i in &vadd {
        let v = &new.vtables[i];
        idx.vtables.insert(nvk[i].clone(), old.vtables.len() as u32);
        old.vtables.push(VTable {
            dyn_: dmap[v.dyn_ as usize],
            ty: remap_ty(&v.ty, &maps),
            methods: v.methods.iter().map(|f| fmap[f.0 as usize]).collect(),
        });
    }
    // Moved functions take their new positions in place; their code (and
    // id, callers and symbol) stays.
    for (o, g) in moved {
        old.funcs[o as usize] = g;
    }
    // A moved stub's blocks and procs aren't in the new program (they're
    // made when their parent is lowered): they move with it.
    if !stub_moved.is_empty() {
        let mut shift: BTreeMap<u32, i64> = BTreeMap::new();
        for (o, span) in stub_moved {
            let f = &mut old.funcs[o as usize];
            shift.insert(o, i64::from(span.start) - i64::from(f.span.start));
            f.span = span;
        }
        for c in 0..old.funcs.len() {
            let mut up = old.funcs[c].parent;
            for _ in 0..64 {
                let Some((p, _)) = up else { break };
                if let Some(&d) = shift.get(&p.0) {
                    let f = &mut old.funcs[c];
                    let at = |x: u32| (i64::from(x) + d).max(0) as u32;
                    f.span = rain_diagnostics::Span {
                        file: f.span.file,
                        start: at(f.span.start),
                        end: at(f.span.end),
                    };
                    break;
                }
                up = old.funcs[p.0 as usize].parent;
            }
        }
    }
    for &i in &changed {
        let f = remap_function(&new.funcs[i], new, &maps);
        let id = old.funcs.len() as u32;
        for g in callees(&f) {
            idx.callers.entry(g.0).or_default().push(id);
        }
        idx.fns.insert(nfk[i].clone(), id);
        idx.fkeys.push(nfk[i].clone());
        old.funcs.push(f);
    }
    // Redirect everything that refers to a replaced function: its callers
    // (by the index), vtables, `finalize` methods, constants.
    let mut redirect: BTreeMap<u32, FnId> = BTreeMap::new();
    for &i in &changed {
        if let Some(&o) = tentative.get(i).filter(|t| t.0 < base as u32).map(|t| &t.0) {
            redirect.insert(o, fmap[i]);
        }
    }
    let to = |f: FnId| redirect.get(&f.0).copied().unwrap_or(f);
    let mut touched: BTreeSet<u32> = BTreeSet::new();
    for o in redirect.keys() {
        if let Some(cs) = idx.callers.get(o) {
            touched.extend(cs.iter().copied().filter(|c| (*c as usize) < base));
        }
    }
    for c in &touched {
        redirect_calls(&mut old.funcs[*c as usize], &to);
    }
    // The new versions' callers: who called the old version now calls the
    // new one.
    for (o, n) in &redirect {
        if let Some(cs) = idx.callers.get(o).cloned() {
            idx.callers.entry(n.0).or_default().extend(cs);
        }
    }
    for v in &mut old.vtables {
        for m in &mut v.methods {
            *m = to(*m);
        }
    }
    for s in &mut old.structs {
        s.finalize = s.finalize.map(to);
    }
    for (_, f) in &mut old.globals {
        *f = to(*f);
    }
    // Procs and spawned blocks appended now name their captures' struct
    // after themselves.
    for (n, &i) in changed.iter().enumerate() {
        let f = &old.funcs[base + n];
        if f.parent.is_some()
            && let Some(LocalDecl {
                ty: Ty::Struct(st),
                kind: LocalKind::SelfParam(_),
                ..
            }) = f.locals.first()
            && old.structs[*st as usize].name.ends_with(" env")
        {
            let k = format!("env of {}", nfk[i]);
            idx.structs.insert(k.clone(), *st);
            idx.skeys[*st as usize] = k;
        }
    }
    swap.replaced = changed.len();
    swap.appended = changed
        .iter()
        .map(|&i| {
            let old = tentative[i];
            (fmap[i], (old.0 < base as u32).then_some(old))
        })
        .collect();
    Ok(swap)
}

/// Once a swap's patch is loaded, drops the code of functions that no
/// longer run: the ones it replaced, and the check-only copies it added
/// (generic code checked but never built; a copy shares its function's
/// name, so the index keeps only one of them, and the other was never
/// replaced). Nothing runs or lowers their MIR again: calls to them were
/// redirected, and the native code of frames still in them lives in the
/// program. What a frame still needs stays: the locals (for `/inspect`),
/// the span and the symbol (for panic positions). A function the index
/// names keeps its code, since the next swap compares against it. Before,
/// `rain dev` kept all of it for the session, about 0.85 MB a swap on
/// a large web app.
pub fn retire_replaced(p: &mut Program, idx: &Index, swap: &Swap) {
    let current: BTreeSet<u32> = idx.fns.values().copied().collect();
    let mut gone: Vec<FnId> = Vec::new();
    for &(new, old) in &swap.appended {
        gone.extend(old);
        if p.funcs.get(new.0 as usize).is_some_and(|f| f.check_only) {
            gone.push(new);
        }
    }
    for id in gone {
        if !current.contains(&id.0)
            && let Some(f) = p.funcs.get_mut(id.0 as usize)
        {
            f.blocks = Vec::new();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(fields: Vec<(String, Ty)>) -> Program {
        Program {
            structs: vec![StructDef {
                name: "Hash(T, Bool)".into(),
                fields,
                is_copy: false,
                finalize: None,
                needs_drop: true,
                heap: false,
            }],
            ..Program::default()
        }
    }

    #[test]
    fn check_only_structs_may_differ_under_one_name() {
        // Two check-only instances named alike, each over a different
        // generic's `T`: not a layout change.
        let mut old = program(vec![("keys".into(), Ty::Array(Box::new(Ty::Param(0))))]);
        let new = program(vec![("keys".into(), Ty::Array(Box::new(Ty::Param(1))))]);
        assert!(merge(&mut old, &new).is_ok());
    }

    #[test]
    fn a_real_layout_change_is_refused() {
        let mut old = program(vec![("n".into(), Ty::Prim(Prim::Int64))]);
        let new = program(vec![("n".into(), Ty::Prim(Prim::Float64))]);
        let err = merge(&mut old, &new).unwrap_err();
        assert!(
            err.contains("the fields of `Hash(T, Bool)` changed"),
            "{err}"
        );
    }

    /// `is_a?` on an abstract class's value names vtables, which a merge
    /// renumbers into the running program's (it compared against another
    /// type's vtable when the two programs numbered them differently);
    /// a union's member positions stay.
    #[test]
    fn vtable_tests_are_remapped() {
        let span = Span {
            file: rain_diagnostics::FileId(0),
            start: 0,
            end: 0,
        };
        let local = |ty: Ty| LocalDecl {
            name: None,
            span: None,
            source: None,
            binding: false,
            ty,
            kind: LocalKind::Temp,
        };
        let place = |l: u32| Place::local(Local(l));
        let union = Ty::Union(vec![Ty::Prim(Prim::Int64), Ty::Prim(Prim::Nil)]);
        let f = Function {
            name: "label".into(),
            symbol: "label".into(),
            params: 0,
            ret: Ty::Prim(Prim::Bool),
            drop: 0,
            check_only: false,
            instance: false,
            skipped: false,
            parent: None,
            locals: vec![local(Ty::Prim(Prim::Bool)), local(Ty::Dyn(0)), local(union)],
            blocks: vec![Block {
                stmts: vec![
                    (
                        Statement::Assign(
                            place(0),
                            Rvalue::IsMember(Operand::Ref(place(1)), vec![1, 2]),
                        ),
                        span,
                    ),
                    (
                        Statement::Assign(
                            place(0),
                            Rvalue::IsMember(Operand::Ref(place(2)), vec![1]),
                        ),
                        span,
                    ),
                ],
                term: Terminator::Return(Operand::Copy(place(0))),
                term_span: span,
            }],
            span,
        };
        let same = |x: u32| x;
        let fid = |x: FnId| x;
        let moved = |v: u32| v + 10;
        let m = Maps {
            f: &fid,
            s: &same,
            d: &same,
            v: &moved,
            e: &same,
            g: &same,
        };
        let out = remap_function(&f, &Program::default(), &m);
        let members: Vec<Vec<u32>> = out.blocks[0]
            .stmts
            .iter()
            .map(|(s, _)| match s {
                Statement::Assign(_, Rvalue::IsMember(_, ms)) => ms.clone(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(members, vec![vec![11, 12], vec![1]]);
    }

    /// One C function bound twice with different types (std's `compress`
    /// binds `memcpy` as `copy_in(dst : UInt64, ...)` and `copy_out(dst :
    /// UInt8*, ...)`): a patched call keeps its own binding. Keyed by the C
    /// name alone, both were one entry and the patch called `memcpy` with
    /// the other binding's types, which LLVM refused, so `rain dev`
    /// restarted.
    #[test]
    fn c_functions_bound_twice_keep_their_types() {
        let span = Span {
            file: rain_diagnostics::FileId(0),
            start: 0,
            end: 0,
        };
        let int = Ty::Prim(Prim::Int64);
        let ptr = Ty::Ptr(Box::new(Ty::Prim(Prim::UInt8)));
        let binding = |params: Vec<Ty>| ExternFn {
            c_name: "memcpy".into(),
            params,
            ret: Ty::Prim(Prim::Int64),
            span,
        };
        let calling = |e: u32| Function {
            name: "copy".into(),
            symbol: "copy".into(),
            params: 0,
            ret: Ty::Prim(Prim::Int64),
            drop: 0,
            check_only: false,
            instance: false,
            skipped: false,
            parent: None,
            locals: vec![LocalDecl {
                name: None,
                span: None,
                source: None,
                binding: false,
                ty: Ty::Prim(Prim::Int64),
                kind: LocalKind::Temp,
            }],
            blocks: vec![Block {
                stmts: vec![(
                    Statement::Assign(
                        Place::local(Local(0)),
                        Rvalue::Call(Callee::Extern(e), Vec::new()),
                    ),
                    span,
                )],
                term: Terminator::Return(Operand::Copy(Place::local(Local(0)))),
                term_span: span,
            }],
            span,
        };
        let with = |e: u32| Program {
            externs: vec![
                binding(vec![int.clone(), ptr.clone(), int.clone()]),
                binding(vec![ptr.clone(), int.clone(), int.clone()]),
            ],
            funcs: vec![calling(e)],
            ..Program::default()
        };
        // Each edit calls one binding; the patched call uses its types.
        for (from, to) in [(1, 0), (0, 1)] {
            let mut old = with(from);
            let new = with(to);
            let swap = merge(&mut old, &new).unwrap();
            assert_eq!(
                swap.appended.len(),
                1,
                "the switch to the other binding wasn't seen"
            );
            let (id, _) = swap.appended[0];
            let called = old.funcs[id.0 as usize].blocks[0]
                .stmts
                .iter()
                .find_map(|(s, _)| match s {
                    Statement::Assign(_, Rvalue::Call(Callee::Extern(e), _)) => Some(*e),
                    _ => None,
                })
                .unwrap();
            assert_eq!(old.externs.len(), 2);
            assert_eq!(
                old.externs[called as usize].params,
                new.externs[to as usize].params
            );
        }
    }

    /// After a swap's patch loads, the replaced function's code goes and
    /// what a frame still in it needs stays; the new version keeps its
    /// code (`rain dev` kept every old body for the session).
    #[test]
    fn retired_functions_keep_locals_not_code() {
        let span = Span {
            file: rain_diagnostics::FileId(0),
            start: 0,
            end: 10,
        };
        let returning = |n: i128| Function {
            name: "answer".into(),
            symbol: "answer".into(),
            params: 0,
            ret: Ty::Prim(Prim::Int64),
            drop: 0,
            check_only: false,
            instance: false,
            skipped: false,
            parent: None,
            locals: vec![LocalDecl {
                name: Some("x".into()),
                span: None,
                source: None,
                binding: true,
                ty: Ty::Prim(Prim::Int64),
                kind: LocalKind::Temp,
            }],
            blocks: vec![Block {
                stmts: Vec::new(),
                term: Terminator::Return(Operand::Const(Const::Int(n, Prim::Int64))),
                term_span: span,
            }],
            span,
        };
        let mut old = Program {
            funcs: vec![returning(1)],
            ..Program::default()
        };
        let new = Program {
            funcs: vec![returning(2)],
            ..Program::default()
        };
        let mut idx = Index::new(&old);
        let swap = merge_indexed(&mut old, &mut idx, &new).unwrap();
        assert_eq!(swap.appended, vec![(FnId(1), Some(FnId(0)))]);
        retire_replaced(&mut old, &idx, &swap);
        let gone = &old.funcs[0];
        assert!(gone.blocks.is_empty(), "the old body's code was kept");
        assert_eq!(gone.locals.len(), 1);
        assert_eq!(gone.locals[0].name.as_deref(), Some("x"));
        assert_eq!((gone.symbol.as_str(), gone.span), ("answer", span));
        assert_eq!(
            old.funcs[1].blocks.len(),
            1,
            "the new version lost its code"
        );
    }

    /// A check-only copy of a function (generic code checked, never built)
    /// shares its name, so a swap appends both and the index keeps one: the
    /// other is never replaced later, so its code must go now, or each swap
    /// leaves one behind.
    #[test]
    fn check_only_copies_are_retired() {
        let span = Span {
            file: rain_diagnostics::FileId(0),
            start: 0,
            end: 10,
        };
        let returning = |n: i128, check_only: bool| Function {
            name: "answer".into(),
            symbol: "answer".into(),
            params: 0,
            ret: Ty::Prim(Prim::Int64),
            drop: 0,
            check_only,
            instance: false,
            skipped: false,
            parent: None,
            locals: Vec::new(),
            blocks: vec![Block {
                stmts: Vec::new(),
                term: Terminator::Return(Operand::Const(Const::Int(n, Prim::Int64))),
                term_span: span,
            }],
            span,
        };
        let mut old = Program {
            funcs: vec![returning(1, false)],
            ..Program::default()
        };
        let mut idx = Index::new(&old);
        for n in 2..5 {
            let new = Program {
                funcs: vec![returning(n, true), returning(n, false)],
                ..Program::default()
            };
            let swap = merge_indexed(&mut old, &mut idx, &new).unwrap();
            retire_replaced(&mut old, &idx, &swap);
            let with_code: Vec<usize> = (0..old.funcs.len())
                .filter(|&i| !old.funcs[i].blocks.is_empty())
                .collect();
            let current: Vec<usize> = idx.fns.values().map(|&i| i as usize).collect();
            assert_eq!(
                with_code, current,
                "after swap {n}, functions that no longer run kept their code"
            );
        }
    }

    #[test]
    fn strips_spans() {
        assert_eq!(
            strip_spans("Move(P, Span { file: FileId(0), start: 1, end: 2 })"),
            "Move(P, Span)"
        );
    }
    #[test]
    fn relative_spans_in_one_file() {
        let s = "a: Span { file: FileId(0), start: 110, end: 115 }, b: Span { file: FileId(1), start: 7, end: 9 }";
        assert_eq!(
            relative_spans(s, 0, 100),
            "a: Span { file: FileId(0), start: 10, end: 15 }, b: Span { file: FileId(1), start: 7, end: 9 }"
        );
        // A function that moved prints the same; one that grew doesn't.
        let at = |start: u32, len: u32| {
            relative_spans(
                &format!(
                    "Span {{ file: FileId(0), start: {start}, end: {} }}",
                    start + len
                ),
                0,
                start,
            )
        };
        assert_eq!(at(100, 20), at(140, 20));
        assert_ne!(at(100, 20), at(140, 21));
    }
}
