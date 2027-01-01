//! Saving and loading checked bodies, so a build can load a clean
//! function's body from `rain check`'s cache instead of checking it again,
//!
//! and a program can load a dependency's bodies from its interface file
//! (docs/interfaces.md).
//!
//! A body is saved with its spans relative to its definition
//! ([`rain_diagnostics::span_codec`]), a table of the names of the types,
//! functions, constants and generic parameters it refers to, and a table
//! of the interned types it uses (unions, generic instances and proc
//! types), whose ids depend on the order types were met in. So a body
//! saved by one program loads into another that numbers things
//! differently: another project requiring the same drop, with its drops
//! in another order. Loading looks each name up in today's program and
//! interns the table's types, in dependency order; the body is read with
//! each saved id replaced by today's. A union whose members come out in
//! another order has the positions the body names its members by (`case
//! ... in`, a scope's failing members) renumbered.
//!
//! Loading treats the bytes as untrusted: anything that doesn't fit
//! today's program (a name it lacks, a union that isn't one, a span
//! outside the definition, a tree nested too deeply) fails the load, and
//! the caller checks the function from source instead.

use crate::program::*;
use rain_diagnostics::Span;
use rain_diagnostics::span_codec;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

/// A type as saved: interned ids as they were in the saving program, and
/// named ones through the name table.
#[derive(Serialize, Deserialize)]
enum RawTy {
    Named(TypeId),
    Union(u32),
    Param(ParamId),
    App(u32),
    Proc(u32),
    Error,
    Never,
    Int(i64),
}

/// The interned types a saved body uses, each defined by the types it's
/// made of (which come earlier in the table, or aren't interned).
#[derive(Serialize, Deserialize)]
enum Entry {
    Union(u32, Vec<Ty>),
    App(u32, TypeId, Vec<Ty>),
    Proc(u32, ProcTy),
}

/// How a generic parameter is named in a saved body: by what declares it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
enum ParamName {
    /// A type's parameter (`u32::MAX`: an interface's `Self`).
    Type(String, u32),
    /// A function's own `forall` parameter.
    Func(String, u32),
    /// The parameter holding what a method requires of its owner's `i`th
    /// requirement (`Program::requires`).
    Requires(String, u32),
}

/// The names a saved body refers to, by kind: what the indices it saved
/// in place of ids stand for.
#[derive(Default, Serialize, Deserialize)]
struct Names {
    types: Vec<String>,
    funcs: Vec<String>,
    consts: Vec<String>,
    params: Vec<ParamName>,
}

/// Ids met while saving, each given the next index of its kind.
#[derive(Default)]
struct Saving {
    types: BTreeMap<u32, u32>,
    funcs: BTreeMap<u32, u32>,
    consts: BTreeMap<u32, u32>,
    params: BTreeMap<u32, u32>,
    unions: BTreeSet<u32>,
    apps: BTreeSet<u32>,
    procs: BTreeSet<u32>,
}

/// Saved indices and ids to today's, while loading a body.
#[derive(Default)]
struct Loading {
    types: Vec<TypeId>,
    funcs: Vec<FuncId>,
    consts: Vec<ConstId>,
    params: Vec<ParamId>,
    unions: BTreeMap<u32, u32>,
    apps: BTreeMap<u32, u32>,
    procs: BTreeMap<u32, u32>,
    /// Whether the table is being read: interned ids stay as saved.
    table: bool,
}

thread_local! {
    static SAVING: RefCell<Option<Saving>> = const { RefCell::new(None) };
    static LOADING: RefCell<Option<Loading>> = const { RefCell::new(None) };
}

/// Saves an id of one kind: its index in the body's name table while a
/// body is saved, else the id itself.
fn save_id<S: Serializer>(
    s: S,
    id: u32,
    pick: impl FnOnce(&mut Saving) -> &mut BTreeMap<u32, u32>,
) -> Result<S::Ok, S::Error> {
    let v = SAVING.with(|sv| {
        sv.borrow_mut().as_mut().map(|sv| {
            let m = pick(sv);
            let n = m.len() as u32;
            *m.entry(id).or_insert(n)
        })
    });
    v.unwrap_or(id).serialize(s)
}

/// Loads an id of one kind saved by [`save_id`]: `pick` finds today's id
/// for the saved index while a body is loaded.
fn load_id<'de, D: Deserializer<'de>>(
    d: D,
    pick: impl FnOnce(&Loading, usize) -> Option<u32>,
) -> Result<u32, D::Error> {
    let raw = u32::deserialize(d)?;
    LOADING.with(|l| match l.borrow().as_ref() {
        None => Ok(raw),
        Some(l) => pick(l, raw as usize)
            .ok_or_else(|| D::Error::custom("a name missing from today's program")),
    })
}

impl Serialize for TypeId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        save_id(s, self.0, |sv| &mut sv.types)
    }
}

impl<'de> Deserialize<'de> for TypeId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<TypeId, D::Error> {
        load_id(d, |l, i| l.types.get(i).map(|t| t.0)).map(TypeId)
    }
}

impl Serialize for FuncId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        save_id(s, self.0, |sv| &mut sv.funcs)
    }
}

impl<'de> Deserialize<'de> for FuncId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<FuncId, D::Error> {
        load_id(d, |l, i| l.funcs.get(i).map(|t| t.0)).map(FuncId)
    }
}

impl Serialize for ConstId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        save_id(s, self.0, |sv| &mut sv.consts)
    }
}

impl<'de> Deserialize<'de> for ConstId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<ConstId, D::Error> {
        load_id(d, |l, i| l.consts.get(i).map(|t| t.0)).map(ConstId)
    }
}

impl Serialize for ParamId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        save_id(s, self.0, |sv| &mut sv.params)
    }
}

impl<'de> Deserialize<'de> for ParamId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<ParamId, D::Error> {
        load_id(d, |l, i| l.params.get(i).map(|t| t.0)).map(ParamId)
    }
}

impl Serialize for Ty {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        SAVING.with(|sv| {
            if let Some(sv) = sv.borrow_mut().as_mut() {
                match self {
                    Ty::Union(u) => {
                        sv.unions.insert(u.0);
                    }
                    Ty::App(a) => {
                        sv.apps.insert(a.0);
                    }
                    Ty::Proc(p) => {
                        sv.procs.insert(p.0);
                    }
                    _ => {}
                }
            }
        });
        let raw = match *self {
            Ty::Named(t) => RawTy::Named(t),
            Ty::Union(u) => RawTy::Union(u.0),
            Ty::Param(p) => RawTy::Param(p),
            Ty::App(a) => RawTy::App(a.0),
            Ty::Proc(p) => RawTy::Proc(p.0),
            Ty::Error => RawTy::Error,
            Ty::Never => RawTy::Never,
            Ty::Int(v) => RawTy::Int(v),
        };
        raw.serialize(s)
    }
}

impl<'de> Deserialize<'de> for Ty {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Ty, D::Error> {
        let raw = RawTy::deserialize(d)?;
        LOADING.with(|l| {
            let l = l.borrow();
            // Outside a body load, and in the type table, interned ids
            // stay as saved.
            let get = |m: Option<&BTreeMap<u32, u32>>, id: u32| match m {
                None => Ok(id),
                Some(m) => m
                    .get(&id)
                    .copied()
                    .ok_or_else(|| D::Error::custom("an interned type missing from the table")),
            };
            let live = l.as_ref().filter(|l| !l.table);
            Ok(match raw {
                RawTy::Named(t) => Ty::Named(t),
                RawTy::Param(p) => Ty::Param(p),
                RawTy::Union(u) => Ty::Union(UnionId(get(live.map(|r| &r.unions), u)?)),
                RawTy::App(a) => Ty::App(AppId(get(live.map(|r| &r.apps), a)?)),
                RawTy::Proc(p) => Ty::Proc(ProcId(get(live.map(|r| &r.procs), p)?)),
                RawTy::Error => Ty::Error,
                RawTy::Never => Ty::Never,
                RawTy::Int(v) => Ty::Int(v),
            })
        })
    }
}

/// A checked expression's guarded load: one level of nesting each
/// ([`span_codec::nest`]), so a crafted body can't overflow the stack.
#[derive(Deserialize)]
#[serde(remote = "Expr")]
struct ExprDe {
    kind: ExprKind,
    ty: Ty,
    span: Span,
}

impl<'de> Deserialize<'de> for Expr {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Expr, D::Error> {
        let _level =
            span_codec::nest().ok_or_else(|| D::Error::custom("a body nested too deeply"))?;
        ExprDe::deserialize(d)
    }
}

/// Names for the types, functions, constants and generic parameters of a
/// program, both ways, made once and kept while the program only grows
/// ([`NameIndex::refresh`]). Names that two things share name neither.
#[derive(Default)]
pub struct NameIndex {
    lens: (usize, usize, usize, usize),
    type_names: Vec<Option<String>>,
    func_names: Vec<Option<String>>,
    const_names: Vec<Option<String>>,
    param_names: Vec<Option<ParamName>>,
    types: BTreeMap<String, Option<TypeId>>,
    funcs: BTreeMap<String, Option<FuncId>>,
    consts: BTreeMap<String, Option<ConstId>>,
    params: BTreeMap<ParamName, Option<ParamId>>,
}

fn unique<K: Ord, V: Copy + PartialEq>(m: &mut BTreeMap<K, Option<V>>, k: K, v: V) {
    match m.get(&k) {
        None => {
            m.insert(k, Some(v));
        }
        Some(Some(old)) if *old == v => {}
        Some(_) => {
            m.insert(k, None);
        }
    }
}

impl NameIndex {
    /// Makes the index again if `prog` gained types, functions, constants
    /// or parameters since it was made.
    fn refresh(&mut self, prog: &Program) {
        let lens = (
            prog.types.len(),
            prog.funcs.len(),
            prog.consts.len(),
            prog.params.len(),
        );
        if lens == self.lens {
            return;
        }
        // Only what was added since: existing types, functions, constants
        // and parameters keep their names (checking bodies only adds
        // functions, default thunks, and interned types).
        let (t0, f0, c0, _) = self.lens;
        if lens.0 < t0 || lens.1 < f0 || lens.2 < c0 || lens.3 < self.param_names.len() {
            *self = NameIndex::default();
            return self.refresh(prog);
        }
        self.lens = lens;
        for (i, t) in prog.types.iter().enumerate().skip(t0) {
            let n = prog.drops.get(t.drop).map(|d| format!("{d}|{}", t.name));
            if let Some(n) = &n {
                unique(&mut self.types, n.clone(), TypeId(i as u32));
            }
            self.type_names.push(n);
        }
        for i in f0..prog.funcs.len() {
            let n = prog
                .drops
                .get(prog.funcs[i].drop)
                .map(|_| prog.func_key(FuncId(i as u32)));
            if let Some(n) = &n {
                unique(&mut self.funcs, n.clone(), FuncId(i as u32));
            }
            self.func_names.push(n);
        }
        for (i, c) in prog.consts.iter().enumerate().skip(c0) {
            let n = prog.drops.get(c.drop).map(|d| format!("{d}|{}", c.name));
            if let Some(n) = &n {
                unique(&mut self.consts, n.clone(), ConstId(i as u32));
            }
            self.const_names.push(n);
        }
        // A parameter is named by what declares it first: its type, else
        // the first function listing it (a default's thunk in a generic
        // type lists the type's parameters again, and keeps their names).
        // Parameters are all made while declarations are collected, so
        // only what was added since needs looking at.
        self.param_names.resize(prog.params.len(), None);
        let mut named: Vec<(ParamId, ParamName)> = Vec::new();
        let mut name_param = |p: ParamId, n: ParamName, pn: &mut Vec<Option<ParamName>>| {
            if let Some(slot) = pn.get_mut(p.0 as usize)
                && slot.is_none()
            {
                *slot = Some(n.clone());
                named.push((p, n));
            }
        };
        for (i, t) in prog.types.iter().enumerate().skip(t0) {
            if t.self_param.is_none() && t.params.is_empty() {
                continue;
            }
            let Some(tn) = self.type_names[i].clone() else {
                continue;
            };
            if let Some(s) = t.self_param {
                name_param(
                    s,
                    ParamName::Type(tn.clone(), u32::MAX),
                    &mut self.param_names,
                );
            }
            for (k, p) in t.params.iter().enumerate() {
                name_param(
                    *p,
                    ParamName::Type(tn.clone(), k as u32),
                    &mut self.param_names,
                );
            }
        }
        for (i, f) in prog.funcs.iter().enumerate().skip(f0) {
            if f.type_params.is_empty() && !prog.requires.contains_key(&FuncId(i as u32)) {
                continue;
            }
            let Some(fname) = self.func_names[i].clone() else {
                continue;
            };
            for (k, p) in f.type_params.iter().enumerate() {
                name_param(
                    *p,
                    ParamName::Func(fname.clone(), k as u32),
                    &mut self.param_names,
                );
            }
            if let Some(req) = prog.requires.get(&FuncId(i as u32)) {
                for (k, (_, p)) in req.iter().enumerate() {
                    name_param(
                        *p,
                        ParamName::Requires(fname.clone(), k as u32),
                        &mut self.param_names,
                    );
                }
            }
        }
        for (p, n) in named {
            unique(&mut self.params, n, p);
        }
    }

    /// Function `f`'s checked body, saved: `None` if it has none, a span
    /// in it lies outside its definition `def`, or it refers to something
    /// without a name of its own.
    pub fn encode(&mut self, prog: &Program, f: FuncId, def: Span) -> Option<Vec<u8>> {
        let FuncBody::Code(body) = &prog.func(f).body else {
            return None;
        };
        self.refresh(prog);
        SAVING.with(|s| *s.borrow_mut() = Some(Saving::default()));
        let saved = (|| {
            let body_bytes = span_codec::saving(def, || postcard::to_allocvec(body).ok())??;
            // The table: every interned type the body uses, with the types
            // they're made of first.
            let seen = SAVING.with(|s| {
                let s = s.borrow();
                let s = s.as_ref().expect("saving");
                (s.unions.clone(), s.apps.clone(), s.procs.clone())
            });
            let mut entries = Vec::new();
            let mut done = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
            #[allow(clippy::type_complexity)]
            fn visit(
                prog: &Program,
                t: Ty,
                done: &mut (BTreeSet<u32>, BTreeSet<u32>, BTreeSet<u32>),
                out: &mut Vec<Entry>,
            ) {
                match t {
                    Ty::Union(u) if done.0.insert(u.0) => {
                        let ms = prog.unions[u.0 as usize].clone();
                        for m in &ms {
                            visit(prog, *m, done, out);
                        }
                        out.push(Entry::Union(u.0, ms));
                    }
                    Ty::App(a) if done.1.insert(a.0) => {
                        let (head, args) = prog.apps[a.0 as usize].clone();
                        for x in &args {
                            visit(prog, *x, done, out);
                        }
                        out.push(Entry::App(a.0, head, args));
                    }
                    Ty::Proc(p) if done.2.insert(p.0) => {
                        let t = prog.procs[p.0 as usize].clone();
                        for x in t.types() {
                            visit(prog, *x, done, out);
                        }
                        out.push(Entry::Proc(p.0, t));
                    }
                    _ => {}
                }
            }
            for u in &seen.0 {
                visit(prog, Ty::Union(UnionId(*u)), &mut done, &mut entries);
            }
            for a in &seen.1 {
                visit(prog, Ty::App(AppId(*a)), &mut done, &mut entries);
            }
            for p in &seen.2 {
                visit(prog, Ty::Proc(ProcId(*p)), &mut done, &mut entries);
            }
            let table = postcard::to_allocvec(&entries).ok()?;
            Some((table, body_bytes))
        })();
        let sv = SAVING.with(|s| s.borrow_mut().take()).unwrap_or_default();
        let (table, body_bytes) = saved?;
        // The names, by the index each id was given.
        fn names_of<T: Clone>(m: &BTreeMap<u32, u32>, of: &[Option<T>]) -> Option<Vec<T>> {
            let mut out: Vec<Option<T>> = vec![None; m.len()];
            for (id, i) in m {
                out[*i as usize] = Some(of.get(*id as usize)?.clone()?);
            }
            out.into_iter().collect()
        }
        let names = Names {
            types: names_of(&sv.types, &self.type_names)?,
            funcs: names_of(&sv.funcs, &self.func_names)?,
            consts: names_of(&sv.consts, &self.const_names)?,
            params: names_of(&sv.params, &self.param_names)?,
        };
        // A name two things share can't be loaded back as either.
        let shared = names.types.iter().any(|n| self.types.get(n) == Some(&None))
            || names.funcs.iter().any(|n| self.funcs.get(n) == Some(&None))
            || names
                .consts
                .iter()
                .any(|n| self.consts.get(n) == Some(&None))
            || names
                .params
                .iter()
                .any(|n| self.params.get(n) == Some(&None));
        if shared {
            return None;
        }
        let names = postcard::to_allocvec(&names).ok()?;
        postcard::to_allocvec(&(names, table, body_bytes)).ok()
    }

    /// A body saved by [`NameIndex::encode`], for the function whose
    /// definition is at `def` today. Interns the types it uses into
    /// `prog`. `None` if it can't be loaded into `prog`; the function is
    /// then checked.
    pub fn decode(&mut self, prog: &mut Program, bytes: &[u8], def: Span) -> Option<Body> {
        let (names, table, body): (Vec<u8>, Vec<u8>, Vec<u8>) = postcard::from_bytes(bytes).ok()?;
        let names: Names = postcard::from_bytes(&names).ok()?;
        self.refresh(prog);
        let mut l = Loading {
            types: names
                .types
                .iter()
                .map(|n| self.types.get(n).copied().flatten())
                .collect::<Option<_>>()?,
            funcs: names
                .funcs
                .iter()
                .map(|n| self.funcs.get(n).copied().flatten())
                .collect::<Option<_>>()?,
            consts: names
                .consts
                .iter()
                .map(|n| self.consts.get(n).copied().flatten())
                .collect::<Option<_>>()?,
            params: names
                .params
                .iter()
                .map(|n| self.params.get(n).copied().flatten())
                .collect::<Option<_>>()?,
            table: true,
            ..Loading::default()
        };
        // The table: named types through the names, interned ids as saved.
        LOADING.with(|c| *c.borrow_mut() = Some(std::mem::take(&mut l)));
        let entries = postcard::from_bytes::<Vec<Entry>>(&table).ok();
        let mut l = LOADING.with(|c| c.borrow_mut().take()).expect("loading");
        let entries = entries?;
        // How each union's members were numbered when saved, where today's
        // order differs: saved position to today's.
        let mut renumber: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        let (n_types, n_params) = (prog.types.len(), prog.params.len());
        let today = |t: Ty, l: &Loading| -> Option<Ty> {
            Some(match t {
                Ty::Union(u) => Ty::Union(UnionId(*l.unions.get(&u.0)?)),
                Ty::App(a) => Ty::App(AppId(*l.apps.get(&a.0)?)),
                Ty::Proc(p) => Ty::Proc(ProcId(*l.procs.get(&p.0)?)),
                Ty::Named(t) if t.0 as usize >= n_types => return None,
                Ty::Param(p) if p.0 as usize >= n_params => return None,
                t => t,
            })
        };
        for e in entries {
            match e {
                Entry::Union(old, ms) => {
                    let ms = ms
                        .into_iter()
                        .map(|m| today(m, &l))
                        .collect::<Option<Vec<Ty>>>()?;
                    let Ty::Union(u) = prog.union_of(ms.clone()) else {
                        return None;
                    };
                    let now = &prog.unions[u.0 as usize];
                    if *now != ms {
                        // The same members in another order (another
                        // program numbers types differently): renumber.
                        if now.len() != ms.len() {
                            return None;
                        }
                        let perm = ms
                            .iter()
                            .map(|m| now.iter().position(|x| x == m))
                            .collect::<Option<Vec<usize>>>()?;
                        renumber.insert(u.0, perm);
                    }
                    l.unions.insert(old, u.0);
                }
                Entry::App(old, head, args) => {
                    if head.0 as usize >= prog.types.len() {
                        return None;
                    }
                    let args = args
                        .into_iter()
                        .map(|x| today(x, &l))
                        .collect::<Option<Vec<Ty>>>()?;
                    let Ty::App(a) = prog.app(head, args) else {
                        return None;
                    };
                    l.apps.insert(old, a.0);
                }
                Entry::Proc(old, t) => {
                    let ps = t
                        .params
                        .into_iter()
                        .map(|x| today(x, &l))
                        .collect::<Option<Vec<Ty>>>()?;
                    let t = ProcTy {
                        params: ps,
                        muts: t.muts,
                        ret: today(t.ret, &l)?,
                    };
                    let Ty::Proc(p) = prog.proc_of(t) else {
                        return None;
                    };
                    l.procs.insert(old, p.0);
                }
            }
        }
        l.table = false;
        LOADING.with(|c| *c.borrow_mut() = Some(l));
        let loaded = span_codec::loading(def, || postcard::from_bytes::<Body>(&body).ok());
        LOADING.with(|c| *c.borrow_mut() = None);
        let mut body = loaded?;
        if !valid(prog, &body) {
            return None;
        }
        if !renumber.is_empty() {
            renumber_members(&mut body.expr, &renumber);
        }
        Some(body)
    }
}

/// Whether every id a loaded body uses is one of today's program's: a
/// crafted file mustn't make the checker index past its tables.
fn valid(prog: &Program, body: &Body) -> bool {
    fn ty_ok(prog: &Program, t: Ty) -> bool {
        match t {
            Ty::Named(t) => (t.0 as usize) < prog.types.len(),
            Ty::Union(u) => (u.0 as usize) < prog.unions.len(),
            Ty::Param(p) => (p.0 as usize) < prog.params.len(),
            Ty::App(a) => (a.0 as usize) < prog.apps.len(),
            Ty::Proc(p) => (p.0 as usize) < prog.procs.len(),
            Ty::Error | Ty::Never | Ty::Int(_) => true,
        }
    }
    let n = body.locals.len();
    fn expr_ok(prog: &Program, e: &Expr, n: usize) -> bool {
        let local = |l: &LocalId| (l.0 as usize) < n;
        let own = match &e.kind {
            ExprKind::Local(l) | ExprKind::Assign(l, _) | ExprKind::PointerOf(l) => local(l),
            ExprKind::Const(c) => (c.0 as usize) < prog.consts.len(),
            ExprKind::Call {
                func, targs, block, ..
            } => {
                (func.0 as usize) < prog.funcs.len()
                    && targs.iter().all(|t| ty_ok(prog, *t))
                    && block.as_ref().is_none_or(|b| b.params.iter().all(local))
            }
            ExprKind::SizeOf(t) => ty_ok(prog, *t),
            // A union's (or enum's) member `i` is reached as its field `i`.
            ExprKind::Field { recv, index } | ExprKind::SetField { recv, index, .. } => {
                ty_ok(prog, recv.ty)
                    && if prog.is_union(recv.ty) {
                        *index < prog.union_members(recv.ty).len()
                    } else {
                        prog.head(recv.ty)
                            .is_none_or(|(t, _)| *index < prog.ty(t).fields.len())
                    }
            }
            ExprKind::IsMember { value, members } => {
                ty_ok(prog, value.ty) && {
                    let n = prog.union_members(value.ty).len();
                    members.iter().all(|m| *m < n)
                }
            }
            ExprKind::Proc {
                params,
                captures,
                locals,
                ..
            } => {
                params.iter().chain(captures).all(local)
                    && locals.0 <= locals.1
                    && (locals.1 as usize) <= n
            }
            ExprKind::Scope {
                scope,
                status,
                failed,
                ..
            } => local(scope) && local(status) && failed.iter().flatten().all(local),
            ExprKind::Spawn {
                scope,
                params,
                captures,
                locals,
                ..
            } => {
                local(scope)
                    && params.iter().chain(captures).all(local)
                    && locals.0 <= locals.1
                    && (locals.1 as usize) <= n
            }
            ExprKind::ParMap {
                param,
                captures,
                locals,
                ..
            } => {
                local(param)
                    && captures.iter().all(local)
                    && locals.0 <= locals.1
                    && (locals.1 as usize) <= n
            }
            ExprKind::Detach {
                captures, locals, ..
            } => captures.iter().all(local) && locals.0 <= locals.1 && (locals.1 as usize) <= n,
            _ => true,
        };
        own && ty_ok(prog, e.ty) && e.children().into_iter().all(|c| expr_ok(prog, c, n))
    }
    body.locals.iter().all(|l| ty_ok(prog, l.ty)) && expr_ok(prog, &body.expr, n)
}

/// Renumbers the union member positions in `e` (`case ... in` tests, a
/// member read as a field, a scope's or fiber's failing members) whose union's members come out in
/// another order today: `renumber` maps each such union to today's
/// position of each saved position.
fn renumber_members(e: &mut Expr, renumber: &BTreeMap<u32, Vec<usize>>) {
    let fix = |ty: Ty, ms: &mut Vec<usize>| {
        if let Ty::Union(u) = ty
            && let Some(perm) = renumber.get(&u.0)
        {
            for m in ms.iter_mut() {
                if let Some(&to) = perm.get(*m) {
                    *m = to;
                }
            }
        }
    };
    match &mut e.kind {
        ExprKind::IsMember { value, members } => fix(value.ty, members),
        // A union's member, read as its field.
        ExprKind::Field { recv, index } | ExprKind::SetField { recv, index, .. } => {
            let mut one = vec![*index];
            fix(recv.ty, &mut one);
            *index = one[0];
        }
        ExprKind::Scope { body, errs, .. } | ExprKind::Spawn { body, errs, .. } => {
            fix(body.ty, errs)
        }
        _ => {}
    }
    e.for_each_child_mut(&mut |c| renumber_members(c, renumber));
}

/// Function `f`'s checked body, saved ([`NameIndex::encode`]).
pub fn encode_body(prog: &Program, f: FuncId, def: Span) -> Option<Vec<u8>> {
    NameIndex::default().encode(prog, f, def)
}

/// A body saved by [`encode_body`] ([`NameIndex::decode`]).
pub fn decode_body(prog: &mut Program, bytes: &[u8], def: Span) -> Option<Body> {
    NameIndex::default().decode(prog, bytes, def)
}

/// What a checked body or expression names, after name resolution: the
/// functions it calls, the types it uses (also inside unions, generic
/// instances and proc types) and the constants it reads, each once, in
/// id order. The definition index's dependencies (docs/index.md).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Refs {
    /// Functions called.
    pub funcs: Vec<FuncId>,
    /// Named types used.
    pub types: Vec<TypeId>,
    /// Constants read.
    pub consts: Vec<ConstId>,
}

/// [`Refs`] of `value` (a [`Body`] or an [`Expr`]), found by writing it as
/// a body is saved ([`NameIndex::encode`]) and keeping the ids met.
pub fn refs_of<T: Serialize>(prog: &Program, value: &T) -> Refs {
    SAVING.with(|s| *s.borrow_mut() = Some(Saving::default()));
    let _ = span_codec::hashing(|| postcard::to_allocvec(value));
    let sv = SAVING.with(|s| s.borrow_mut().take()).unwrap_or_default();
    let mut types: BTreeSet<u32> = sv.types.keys().copied().collect();
    // The named types inside interned ones.
    let mut seen = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    fn visit(
        prog: &Program,
        t: Ty,
        types: &mut BTreeSet<u32>,
        seen: &mut (BTreeSet<u32>, BTreeSet<u32>, BTreeSet<u32>),
    ) {
        match t {
            Ty::Named(id) => {
                types.insert(id.0);
            }
            Ty::Union(u) if seen.0.insert(u.0) => {
                for m in prog.unions.get(u.0 as usize).into_iter().flatten() {
                    visit(prog, *m, types, seen);
                }
            }
            Ty::App(a) if seen.1.insert(a.0) => {
                if let Some((head, args)) = prog.apps.get(a.0 as usize) {
                    types.insert(head.0);
                    for x in args {
                        visit(prog, *x, types, seen);
                    }
                }
            }
            Ty::Proc(p) if seen.2.insert(p.0) => {
                if let Some(t) = prog.procs.get(p.0 as usize) {
                    for x in t.types() {
                        visit(prog, *x, types, seen);
                    }
                }
            }
            _ => {}
        }
    }
    for u in &sv.unions {
        visit(prog, Ty::Union(UnionId(*u)), &mut types, &mut seen);
    }
    for a in &sv.apps {
        visit(prog, Ty::App(AppId(*a)), &mut types, &mut seen);
    }
    for p in &sv.procs {
        visit(prog, Ty::Proc(ProcId(*p)), &mut types, &mut seen);
    }
    Refs {
        funcs: sv.funcs.keys().map(|f| FuncId(*f)).collect(),
        types: types
            .into_iter()
            .filter(|t| (*t as usize) < prog.types.len())
            .map(TypeId)
            .collect(),
        consts: sv.consts.keys().map(|c| ConstId(*c)).collect(),
    }
}
