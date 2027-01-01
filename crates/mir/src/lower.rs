//! Lowering the checked program to MIR.
//!
//! Every use of a value is classified by its context (SPEC §1):
//! assigning, storing, returning and `own` arguments **consume** (move, or
//! copy for copy types); ordinary parameters, `puts`, interpolation and
//! operators **borrow**; `mut` arguments and the receivers of methods that
//! may change `self` **borrow mutably**. Drops are inserted at returns,
//! after each statement for its temporaries, and before overwriting a value
//! whose type needs dropping (`finalize`, or a `String` to free).
//!
//! Generic code is monomorphized: each function and struct is lowered once
//! per set of type arguments it's used with, found from a worklist that
//! starts at every non-generic function. Each generic function is also
//! lowered once with its parameters left opaque ([`Function::check_only`]),
//! for the ownership checker: that's how generic code is checked once,
//! where it's defined.

use crate::*;
use rain_hir as hir;
use rain_hir::{ExprKind as HK, FuncBody, Owner};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;

/// A concrete type during lowering: generic parameters replaced by their
/// arguments (or left opaque in check-only copies), unions in canonical
/// order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum LTy {
    Named(hir::TypeId),
    App(hir::TypeId, Vec<LTy>),
    Union(Vec<LTy>),
    Opaque(hir::ParamId),
    /// A proc type: parameters, then the return type last; and which
    /// parameters are `mut`.
    Proc(Vec<LTy>, Vec<bool>),
    /// An integer type argument (SPEC §5): what an integer parameter
    /// stands for.
    Int(i64),
}

/// What generic parameters stand for in the code being lowered.
type Env = BTreeMap<hir::ParamId, LTy>;

/// The operand of the [`Statement::Hold`] that marks a contract clause
/// only tested (an inherited `expects` group): the capability check finds
/// the clause's calls by its span.
pub fn contract_mark() -> Operand {
    Operand::Const(Const::Str("%contract".into()))
}

/// How deep type arguments may nest, and how many types they may be made
/// of, before a generic function's instance is taken for one that makes
/// ever bigger ones (E0423). No program writes types this big
/// (`Array(Array(...))` 64 levels deep, or 4096 types in one).
const MAX_TYPE_DEPTH: usize = 64;
const MAX_TYPE_SIZE: usize = 4096;

/// Whether a type nests deeper than [`MAX_TYPE_DEPTH`] or is made of more
/// than [`MAX_TYPE_SIZE`] types. Stops counting at the limit: a type that
/// doubles at each level (`{x, x}`) is too big to walk.
fn too_big(t: &LTy) -> bool {
    fn walk(t: &LTy, depth: usize, size: &mut usize) -> bool {
        *size += 1;
        if depth > MAX_TYPE_DEPTH || *size > MAX_TYPE_SIZE {
            return true;
        }
        match t {
            LTy::Named(_) | LTy::Opaque(_) | LTy::Int(_) => false,
            LTy::App(_, args) | LTy::Proc(args, _) => args.iter().any(|a| walk(a, depth + 1, size)),
            LTy::Union(ms) => ms.iter().any(|m| walk(m, depth, size)),
        }
    }
    walk(t, 1, &mut 0)
}

/// Lowers a program that checked without errors.
pub fn lower(p: &hir::Program) -> Program {
    lower_some(p, None, &BTreeSet::new())
}

/// Lowers a program for `rain check`, which only checks it: generic code
/// whose ownership result the check cache kept ([`hir::Program::unchanged`])
/// gets no check-only copy, only a stub ([`Function::skipped`]). Its
/// instances are lowered as always. Not for builds: the functions are
/// numbered as [`lower`] numbers them, but structs only check-only copies
/// use are left out.
pub fn lower_for_check(p: &hir::Program) -> Program {
    let mut l = Lowerer::new(p, None);
    l.stub_unchanged = true;
    l.run(&BTreeSet::new())
}

/// Lowers only the functions in `only` (`rain dev` after an edit):
/// another non-generic function that one of them calls becomes a stub
/// ([`Function::skipped`]); generic code and methods that yield are lowered
/// where they're used, as always; constants are stubs.
pub fn lower_only(p: &hir::Program, only: &BTreeSet<hir::FuncId>) -> Program {
    lower_some(p, Some(only), &BTreeSet::new())
}

/// [`lower_only`], with `stubs` in the program too as stubs (functions
/// left unlowered) even when nothing lowered calls them: `rain dev`'s
/// functions that only moved, which take their new spans without new code.
pub fn lower_only_with_stubs(
    p: &hir::Program,
    only: &BTreeSet<hir::FuncId>,
    stubs: &BTreeSet<hir::FuncId>,
) -> Program {
    lower_some(p, Some(only), stubs)
}

fn lower_some(
    p: &hir::Program,
    only: Option<&BTreeSet<hir::FuncId>>,
    stubs: &BTreeSet<hir::FuncId>,
) -> Program {
    Lowerer::new(p, only).run(stubs)
}

/// [`lower_only`], with the bodies of some functions replaced by those in
/// `bodies`: the clone lint (L0010, [`crate::clones`]) lowers a body with
/// `.clone`s taken out, to see whether it still checks.
pub fn lower_only_with_bodies(
    p: &hir::Program,
    only: &BTreeSet<hir::FuncId>,
    bodies: &BTreeMap<hir::FuncId, hir::Body>,
) -> Program {
    let mut l = Lowerer::new(p, Some(only));
    l.bodies = Some(bodies);
    l.run(&BTreeSet::new())
}

impl<'p> Lowerer<'p> {
    fn new(p: &'p hir::Program, only: Option<&'p BTreeSet<hir::FuncId>>) -> Lowerer<'p> {
        Lowerer {
            second_of_a_name: second_of_a_name(p),
            only,
            hir: p,
            structs: BTreeMap::new(),
            fns: BTreeMap::new(),
            queue: VecDeque::new(),
            funcs: Vec::new(),
            externs: Default::default(),
            dyns: BTreeMap::new(),
            dyn_slots: Vec::new(),
            replaced: replaced_defaults(p),
            vtables: BTreeMap::new(),
            making_structs: 0,
            unsettled: Vec::new(),
            proc_dyns: BTreeMap::new(),
            proc_jobs: BTreeMap::new(),
            spawn_jobs: BTreeMap::new(),
            union_jobs: BTreeSet::new(),
            current: None,
            child_origins: BTreeMap::new(),
            origins: BTreeMap::new(),
            found: 0,
            stub_unchanged: false,
            views: HashMap::new(),
            bodies: None,
            out: Program::default(),
        }
    }

    /// Function `id`'s body: its replacement in [`Lowerer::bodies`] if it
    /// has one, else its own; `None` for a function without code.
    fn code(&self, id: hir::FuncId) -> Option<&'p hir::Body> {
        if let Some(b) = self.bodies.and_then(|m| m.get(&id)) {
            return Some(b);
        }
        match &self.hir.func(id).body {
            FuncBody::Code(b) => Some(b),
            _ => None,
        }
    }

    fn run(mut self, stubs: &BTreeSet<hir::FuncId>) -> Program {
        let l = &mut self;
        let p = l.hir;
        let only = l.only;
        // Every non-generic function, in declaration order (so ids are stable),
        // and a check-only copy of each generic one.
        let ids: Vec<hir::FuncId> = match only {
            Some(o) => o
                .iter()
                .chain(stubs.iter().filter(|s| !o.contains(s)))
                .copied()
                .collect(),
            None => (0..p.funcs.len()).map(|i| hir::FuncId(i as u32)).collect(),
        };
        for id in ids {
            let i = id.0 as usize;
            if !matches!(p.funcs[i].body, FuncBody::Code(_)) {
                continue;
            }
            // A method that yields only runs inlined at its calls; its body is
            // checked once as a check-only copy.
            if p.generic_params(id).is_empty() && p.funcs[i].block.is_none() {
                l.instance(id, Vec::new());
            } else {
                let fid = FnId(l.funcs.len() as u32);
                l.funcs.push(None);
                l.queue.push_back(Job {
                    func: id,
                    targs: Vec::new(),
                    id: fid,
                    check_only: true,
                });
            }
        }
        let mut globals = Vec::new();
        for c in &p.consts {
            if let Some(v) = &c.value {
                let fid = FnId(l.funcs.len() as u32);
                l.funcs.push(None);
                globals.push((c.name.clone(), fid, c.drop, c.ty, v, c.span));
            }
        }
        l.drain();
        for (name, fid, drop, ty, v, span) in globals {
            if only.is_some() {
                // Unchanged: the running program's initializer stays.
                l.funcs[fid.0 as usize] = Some(Function {
                    symbol: symbol(&p.drops[drop], &format!("const {name}"), 0),
                    name: format!("const {name}"),
                    params: 0,
                    ret: Ty::Prim(Prim::Nil),
                    drop,
                    check_only: true,
                    instance: false,
                    skipped: true,
                    parent: None,
                    locals: Vec::new(),
                    blocks: Vec::new(),
                    span,
                });
                l.out.globals.push((name, fid));
                continue;
            }
            let found = l.found;
            let f = l.const_fn(drop, &name, ty, v, span);
            if l.found > found {
                l.out.diag_fns.push(fid);
            }
            l.funcs[fid.0 as usize] = Some(f);
            l.out.globals.push((name, fid));
            // A constant may use generic code too.
            l.drain();
        }
        l.out.funcs = std::mem::take(&mut l.funcs)
            .into_iter()
            .map(|f| f.expect("every queued function is lowered"))
            .collect();
        l.check_value_sizes();
        l.out.origins = (0..l.out.funcs.len() as u32)
            .map(|i| l.origins.get(&i).copied())
            .collect();
        l.out.missing.sort();
        l.out.missing.dedup();
        l.out.main = p.main.and_then(|m| l.fns.get(&(m, Vec::new())).copied());
        // The entry file's statements are a function named `main`, and so may
        // a method be (`def main`). Theirs is the one symbol without an
        // arity, so no method can share it: the backend compiles one
        // function per symbol, and left the program itself out.
        if let Some(m) = l.out.main {
            let f = &mut l.out.funcs[m.0 as usize];
            f.symbol = symbol(&p.drops[f.drop], "main", 0);
            f.symbol.truncate(f.symbol.len() - ".0".len());
        }
        l.out.embeds = p.embeds.clone();
        l.out.externs = std::mem::take(&mut l.externs.1);
        l.out.links = p.links.clone();
        l.out.link_flags = p.link_flags.clone();
        l.out.link_uses = p.link_uses.clone();
        l.out.drops = (0..p.drops.len())
            .map(|d| {
                let mut deps = p.drop_deps[d].clone();
                if let Some(c) = p.core_drop
                    && c != d
                {
                    deps.push(c);
                }
                DropInfo {
                    name: p.drops[d].clone(),
                    files: p.drop_files[d].clone(),
                    deps,
                    core: p.core_drop == Some(d),
                }
            })
            .collect();
        l.out.tests = p
            .tests
            .iter()
            .filter_map(|t| {
                l.fns
                    .get(&(t.func, Vec::new()))
                    .map(|f| (t.name.clone(), *f, t.drop, t.span))
            })
            .collect();
        l.out.exports = p
            .exports
            .iter()
            .filter_map(|e| {
                l.fns
                    .get(&(e.func, Vec::new()))
                    .map(|f| (*f, e.name.clone()))
            })
            .collect();
        l.out.test_describe = p
            .tests
            .iter()
            .filter_map(|t| {
                let f = *l.fns.get(&(t.func, Vec::new()))?;
                let d = *l.fns.get(&(t.describe?, Vec::new()))?;
                Some((f, d))
            })
            .collect();
        // Two tests may share a name (each runs on its own); their functions
        // get distinct symbols, numbered in order, for native test binaries.
        let mut seen: std::collections::BTreeMap<String, usize> = Default::default();
        let tests: Vec<FnId> = l.out.tests.iter().map(|t| t.1).collect();
        for id in tests {
            let f = &mut l.out.funcs[id.0 as usize];
            let n = seen.entry(f.symbol.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                f.symbol = format!("{}.{}", f.symbol, *n - 1);
            }
        }
        // A proc's or spawned block's symbol is its parent's and its place
        // there, not its id: ids number the whole program's functions, so
        // a library's objects, made for one program, defined `procN`s that
        // another program's instances of the library's generic code could
        // be numbered too, and the link failed on duplicates.
        // Parents come first.
        for i in 0..l.out.funcs.len() {
            if let Some((p, n)) = l.out.funcs[i].parent
                && (p.0 as usize) < i
            {
                let parent = l.out.funcs[p.0 as usize].symbol.clone();
                let f = &mut l.out.funcs[i];
                f.symbol = format!("{parent}.block{n}.{}", f.params);
            }
        }
        std::mem::take(&mut l.out)
    }
}

impl Lowerer<'_> {
    /// E0516 at each function whose locals hold a value type over 2 GiB
    /// (`layout::MAX_VALUE_SIZE`), each such type once. The checker refuses
    /// the ones a program writes; these are the ones generic code makes
    /// (`StaticArray(T, 1073741824)` for a `T` that is itself big), which
    /// would otherwise reach the backend.
    fn check_value_sizes(&mut self) {
        let mut seen = BTreeSet::new();
        let mut reported = BTreeSet::new();
        let mut found = Vec::new();
        for (i, f) in self.out.funcs.iter().enumerate() {
            if f.check_only || f.skipped {
                continue;
            }
            let tys = f.locals.iter().map(|l| &l.ty).chain([&f.ret]);
            for t in tys {
                let Some((big, size)) = crate::layout::too_big(&self.out, t, &mut seen) else {
                    continue;
                };
                let name = self.out.ty_name(&big);
                if reported.insert(name.clone()) {
                    found.push((i, f.name.clone(), f.span, name, size));
                }
            }
        }
        for (i, fname, span, name, size) in found {
            let shown = if name.chars().count() > 100 {
                format!("{}...", name.chars().take(80).collect::<String>())
            } else {
                name
            };
            let size = crate::layout::show_bytes(size);
            let d = rain_diagnostics::Diagnostic::new(
                &rain_diagnostics::codes::E0516,
                format!("`{fname}` is made for `{shown}`, which would be {size}, over the 2 GiB a value may be"),
            )
            .at(span)
            .label("generic code made with a value type over 2 GiB")
            .note("a value lives on the stack or inside another value (an `Array`'s elements too), and no stack holds more than 2 GiB")
            .help("call it with smaller types: keep big values on the heap, in an `Array` of smaller parts");
            self.out.diags.push(d);
            self.out.diag_fns.push(FnId(i as u32));
        }
    }
}

/// A function's linker symbol: `rn.` + drop + `.` + name + `.` + arity,
/// with anything but ASCII letters, digits and `_` escaped as `$xx` (hex
/// UTF-8 bytes) so every linker and tool accepts it. The program's own
/// statements are `rn.` + drop + `.main`, without an arity.
pub fn symbol(drop: &str, name: &str, params: usize) -> String {
    let mut s = String::from("rn.");
    for (i, part) in [drop, name].into_iter().enumerate() {
        if i > 0 {
            s.push('.');
        }
        for b in part.bytes() {
            if b.is_ascii_alphanumeric() || b == b'_' {
                s.push(b as char);
            } else {
                s.push_str(&format!("${b:02x}"));
            }
        }
    }
    s.push_str(&format!(".{params}"));
    s
}

/// How method `f` treats `self`: from its name, and every method an
/// iterator gets from `Iterator` takes it (SPEC §1.11).
pub fn self_kind_of(hir: &hir::Program, f: hir::FuncId) -> ParamKind {
    if hir.takes_self(f) {
        ParamKind::Own
    } else {
        self_kind(&hir.func(f).name)
    }
}

/// The method type `t` inherits from an abstract class in place of `orig`,
/// a method with a body in one of that class's ancestors or an interface:
/// the nearest ancestor's, unless `orig`'s owner is nearer.
fn inherited(hir: &hir::Program, t: hir::TypeId, orig: hir::FuncId) -> Option<hir::FuncId> {
    let def = hir.func(orig);
    let Owner::Instance(owner) = def.owner else {
        return None;
    };
    for inc in &hir.ty(t).includes {
        let Some((m, _)) = hir.head(*inc) else {
            continue;
        };
        if m == owner {
            return None;
        }
        if !hir.ty(m).class {
            continue;
        }
        if let Some(&f) = hir.ty(m).methods.get(&def.name).and_then(|v| {
            v.iter().find(|f| {
                let g = hir.func(**f);
                g.params.len() == def.params.len()
                    && g.block.is_some() == def.block.is_some()
                    && !matches!(g.body, FuncBody::Abstract)
            })
        }) {
            return Some(f);
        }
    }
    None
}

/// The interfaces' defaults (methods with a body) that some type replaces
/// with its own method or one it inherits: a call through an interface
/// value looks these up in the value's type, as it does the abstract ones.
/// Every other default is compiled once and called directly. One that
/// takes a block, is generic, mentions `Self` or uses up `self` can't be
/// looked up (SPEC §5).
fn replaced_defaults(hir: &hir::Program) -> BTreeSet<hir::FuncId> {
    let mut out = BTreeSet::new();
    for (i, td) in hir.types.iter().enumerate() {
        if td.kind == hir::TypeKind::Module {
            continue;
        }
        for inc in &td.includes {
            let Some((m, _)) = hir.head(*inc) else {
                continue;
            };
            let md = hir.ty(m);
            let Some(me) = md.self_param else {
                continue;
            };
            for (name, defaults) in &md.methods {
                for &d in defaults {
                    let def = hir.func(d);
                    if out.contains(&d)
                        || !matches!(def.body, FuncBody::Code(_) | FuncBody::Missing)
                        || def.block.is_some()
                        || !def.type_params.is_empty()
                        || hir.takes_self(d)
                        || def
                            .params
                            .iter()
                            .map(|p| p.ty)
                            .chain([def.ret])
                            .any(|t| hir.mentions(t, hir::Ty::Param(me)))
                    {
                        continue;
                    }
                    let own = td.methods.get(name).is_some_and(|v| {
                        v.iter().any(|f| {
                            let g = hir.func(*f);
                            g.params.len() == def.params.len() && g.block.is_none()
                        })
                    });
                    if own || inherited(hir, hir::TypeId(i as u32), d).is_some() {
                        out.insert(d);
                    }
                }
            }
        }
    }
    out
}

/// How a method treats `self`, from its name (SPEC §1.10).
pub fn self_kind(name: &str) -> ParamKind {
    let setter = name.ends_with('=') && !matches!(name, "==" | "!=" | "<=" | ">=" | "===");
    if name.starts_with("into_") {
        ParamKind::Own
    } else if name.ends_with('!') || setter || name == "<<" || name == "finalize" {
        ParamKind::Mut
    } else {
        ParamKind::Read
    }
}

fn param_kind(m: rain_syntax::ast::Mode) -> ParamKind {
    match m {
        rain_syntax::ast::Mode::Borrow => ParamKind::Read,
        rain_syntax::ast::Mode::Mut => ParamKind::Mut,
        rain_syntax::ast::Mode::Own => ParamKind::Own,
    }
}

/// A proc's body to lower as a function (SPEC §8): `self` is its
/// environment struct, which holds the captures in order.
struct ProcJob<'p> {
    expr: &'p hir::Expr,
    hir_locals: &'p [hir::LocalDef],
    env: Env,
    env_struct: u32,
    drop: usize,
    parent: Option<(FnId, u32)>,
}

/// A spawned block to lower as a function (SPEC §9): its captures, then
/// the values moved in, are its parameters.
struct SpawnJob<'p> {
    expr: &'p hir::Expr,
    hir_locals: &'p [hir::LocalDef],
    env: Env,
    drop: usize,
    parent: Option<(FnId, u32)>,
}

/// A function to lower.
struct Job {
    func: hir::FuncId,
    /// Arguments for its generic parameters (`Program::generic_params`).
    targs: Vec<LTy>,
    id: FnId,
    check_only: bool,
}

/// A type's name with its drop's namespace, if source code would write that.
fn plain_type_name(hir: &hir::Program, id: hir::TypeId) -> String {
    let td = hir.ty(id);
    let qualify = Some(td.drop) != hir.main_drop && Some(td.drop) != hir.core_drop;
    match hir.namespaces.get(td.drop) {
        Some(ns) if qualify && td.name != *ns && !td.name.starts_with(&format!("{ns}::")) => {
            format!("{ns}::{}", td.name)
        }
        _ => td.name.clone(),
    }
}

/// The types whose plain name ([`plain_type_name`]) another type has first:
/// the core library's come first, then the other drops', the main drop's
/// last. So a library's names don't depend on the program (its functions
/// are compiled ahead of it), and two types never share a name: their drop
/// and clone helpers, and generic functions made for them, would be shared
/// too, and free or read one as if it were the other.
fn second_of_a_name(hir: &hir::Program) -> BTreeSet<hir::TypeId> {
    let rank = |id: &hir::TypeId| {
        let drop = Some(hir.ty(*id).drop);
        (drop != hir.core_drop, drop == hir.main_drop, id.0)
    };
    let mut ids: Vec<_> = (0..hir.types.len() as u32).map(hir::TypeId).collect();
    ids.sort_by_key(rank);
    let mut seen = BTreeSet::new();
    ids.retain(|id| !seen.insert(plain_type_name(hir, *id)));
    ids.into_iter().collect()
}

struct Lowerer<'p> {
    second_of_a_name: BTreeSet<hir::TypeId>,
    /// With `lower_only`: the functions to lower.
    only: Option<&'p BTreeSet<hir::FuncId>>,
    hir: &'p hir::Program,
    /// Struct instances: the struct and its type arguments.
    structs: BTreeMap<(hir::TypeId, Vec<LTy>), u32>,
    /// Function instances: the function and its type arguments.
    fns: BTreeMap<(hir::FuncId, Vec<LTy>), FnId>,
    queue: VecDeque<Job>,
    funcs: Vec<Option<Function>>,
    /// C functions called so far: HIR extern index to MIR index, and the
    /// MIR list.
    externs: (BTreeMap<usize, u32>, Vec<ExternFn>),
    /// Interfaces used as values: the interface and its type arguments, to
    /// the MIR index; and the methods a call on one looks up in the value's
    /// type, in slot order: the abstract ones, and the defaults some type
    /// replaces.
    dyns: BTreeMap<(hir::TypeId, Vec<LTy>), u32>,
    dyn_slots: Vec<Vec<hir::FuncId>>,
    replaced: BTreeSet<hir::FuncId>,
    /// Implementations: the type and the interface, to the MIR index.
    vtables: BTreeMap<(LTy, u32), u32>,
    /// How many structs [`Lowerer::struct_index`] is in the middle of, and
    /// those it found nothing to drop in meanwhile: one holding a type
    /// that wasn't finished yet is asked again once they all are.
    making_structs: usize,
    unsettled: Vec<u32>,
    /// Proc types as interfaces with one `call` slot.
    proc_dyns: BTreeMap<(Vec<LTy>, Vec<bool>), u32>,
    /// Proc bodies waiting in the queue, by function id.
    proc_jobs: BTreeMap<u32, ProcJob<'p>>,
    /// Spawned blocks waiting in the queue, by function id.
    spawn_jobs: BTreeMap<u32, SpawnJob<'p>>,
    /// Interface methods compiled for a union `Self` (SPEC §5), waiting in
    /// the queue: their ids.
    union_jobs: BTreeSet<u32>,
    /// The HIR function whose code the job being lowered comes from (see
    /// [`Program::origins`]).
    current: Option<hir::FuncId>,
    /// Procs and spawned blocks waiting in the queue: the HIR function
    /// whose code made them.
    child_origins: BTreeMap<u32, Option<hir::FuncId>>,
    /// Each lowered function's origin, by function id.
    origins: BTreeMap<u32, hir::FuncId>,
    /// How many problems lowering has found so far, counting ones already
    /// reported at the same place.
    found: usize,
    /// [`lower_for_check`]: check-only copies of unchanged code are stubs.
    stub_unchanged: bool,
    /// [`views`] of each body, by where it is.
    views: HashMap<*const hir::Expr, Rc<Vec<bool>>>,
    /// With [`lower_only_with_bodies`]: bodies to lower in place of some
    /// functions' own.
    bodies: Option<&'p BTreeMap<hir::FuncId, hir::Body>>,
    out: Program,
}

/// How a value is held where an expression reads it (see
/// [`Builder::loan`]).
#[derive(Clone, Copy, PartialEq)]
enum Loan {
    /// Owned here, or not a place this code can name.
    No,
    /// A borrowed parameter itself, or a proc's or fiber's capture.
    Param,
    /// A part of something: an element, a getter's value, a field of a
    /// borrowed `self`, or a name for one.
    Part,
}

/// Which of a body's locals can keep a lent value as a view of it (SPEC §4,
///): those never changed, and given a value in one place, or in
/// several that never meet (`key = w[1]` in two branches, each using its
/// own; see [`apart`]). Any other needs a value of its own.
fn views(hir: &hir::Program, locals: usize, body: &hir::Expr, params: usize) -> Vec<bool> {
    /// The local a place expression starts from.
    fn root(hir: &hir::Program, e: &hir::Expr) -> Option<usize> {
        match &e.kind {
            HK::Local(id) => Some(id.0 as usize),
            HK::Field { recv, .. } => root(hir, recv),
            HK::Call {
                func,
                recv: Some(r),
                ..
            } if matches!(hir.func(*func).body, FuncBody::Getter(_))
                || hir.func(*func).name == "[]" =>
            {
                root(hir, r)
            }
            _ => None,
        }
    }
    fn walk(hir: &hir::Program, e: &hir::Expr, given: &mut [u32], changed: &mut [bool]) {
        let mut change = |e: &hir::Expr| {
            if let Some(id) = root(hir, e) {
                changed[id] = true;
            }
        };
        match &e.kind {
            HK::Assign(id, _) => given[id.0 as usize] += 1,
            HK::SetField { recv, .. } => change(recv),
            // What captures a value keeps it.
            HK::Proc { captures, .. } | HK::Detach { captures, .. } => {
                for c in captures {
                    changed[c.0 as usize] = true;
                }
            }
            HK::PointerOf(id) => changed[id.0 as usize] = true,
            HK::Yield(args, muts) => {
                for (a, _) in args.iter().zip(muts).filter(|(_, m)| **m) {
                    change(a);
                }
            }
            HK::ProcCall { recv, args, .. } => {
                if let hir::Ty::Proc(p) = recv.ty {
                    let muts = &hir.procs[p.0 as usize].muts;
                    for (a, _) in args.iter().zip(muts).filter(|(_, m)| **m) {
                        change(a);
                    }
                }
            }
            HK::Call {
                func,
                recv,
                args,
                block,
                ..
            } => {
                if let Some(r) = recv
                    && self_kind_of(hir, *func) == ParamKind::Mut
                {
                    change(r);
                }
                for (a, p) in args.iter().zip(&hir.func(*func).params) {
                    if let Some(a) = a
                        && param_kind(p.mode) == ParamKind::Mut
                    {
                        change(a);
                    }
                }
                // A block's `mut` parameter is the place it's lent: giving
                // it a value changes that place.
                for (p, u) in block.iter().flat_map(|b| b.params.iter().zip(&b.uses)) {
                    if *u == hir::BlockUse::Mut {
                        changed[p.0 as usize] = true;
                    }
                }
            }
            _ => {}
        }
        for c in e.children() {
            walk(hir, c, given, changed);
        }
    }
    let mut given = vec![0; locals];
    let mut changed = vec![false; locals];
    walk(hir, body, &mut given, &mut changed);
    (0..locals)
        .map(|i| {
            i >= params
                && !changed[i]
                && match given[i] {
                    0 => false,
                    1 => true,
                    _ => apart(body, i),
                }
        })
        .collect()
}

/// Whether each value local `i` is given is used only by the statements
/// after it in the same block, none of which gives it another: then no two
/// of its values meet, and each can be a view of its own.
fn apart(body: &hir::Expr, i: usize) -> bool {
    /// How many times `e` reads the local and gives it a value.
    fn uses(e: &hir::Expr, i: usize) -> (u32, u32) {
        let here = match &e.kind {
            HK::Local(id) if id.0 as usize == i => (1, 0),
            HK::Assign(id, _) if id.0 as usize == i => (0, 1),
            _ => (0, 0),
        };
        e.children().into_iter().fold(here, |(r, g), c| {
            let (r2, g2) = uses(c, i);
            (r + r2, g + g2)
        })
    }
    /// The same, counting only values given by a statement of a block with
    /// no other after it, and the reads after those. A block that has one
    /// is counted here whole; what's outside it is missed on purpose.
    fn own(e: &hir::Expr, i: usize) -> (u32, u32) {
        if let HK::Block(stmts) = &e.kind
            && let Some(k) = stmts
                .iter()
                .position(|s| matches!(&s.kind, HK::Assign(id, _) if id.0 as usize == i))
        {
            return stmts[k + 1..].iter().fold((0, 1), |(r, g), s| {
                let (r2, g2) = uses(s, i);
                // Another value given after it: never equal to the total.
                (r + r2, if g2 > 0 { u32::MAX / 2 } else { g })
            });
        }
        e.children().into_iter().fold((0, 0), |(r, g), c| {
            let (r2, g2) = own(c, i);
            (r + r2, g.saturating_add(g2))
        })
    }
    own(body, i) == uses(body, i)
}

fn prim(p: hir::Prim) -> Prim {
    match p {
        hir::Prim::Int32 => Prim::Int32,
        hir::Prim::Int64 => Prim::Int64,
        hir::Prim::Int8 => Prim::Int8,
        hir::Prim::Int16 => Prim::Int16,
        hir::Prim::UInt8 => Prim::UInt8,
        hir::Prim::UInt16 => Prim::UInt16,
        hir::Prim::UInt32 => Prim::UInt32,
        hir::Prim::UInt64 => Prim::UInt64,
        hir::Prim::Float32 => Prim::Float32,
        hir::Prim::Float64 => Prim::Float64,
        hir::Prim::Bool => Prim::Bool,
        hir::Prim::Char => Prim::Char,
        hir::Prim::Nil => Prim::Nil,
        hir::Prim::String => Prim::String,
        hir::Prim::Array
        | hir::Prim::StaticArray
        | hir::Prim::Shared
        | hir::Prim::Weak
        | hir::Prim::Atomic
        | hir::Prim::Arena
        | hir::Prim::Fiber
        | hir::Prim::Scope
        | hir::Prim::Scheduler
        | hir::Prim::Net
        | hir::Prim::Os
        | hir::Prim::Lock
        | hir::Prim::Pointer
        | hir::Prim::Void => {
            unreachable!("generic primitives are always applied")
        }
    }
}

impl<'p> Lowerer<'p> {
    fn nil(&self) -> LTy {
        LTy::Named(self.hir.prims[&hir::Prim::Nil])
    }

    /// A checked type as a concrete one.
    fn lty(&self, t: hir::Ty, env: &Env) -> LTy {
        match t {
            hir::Ty::Named(id) => LTy::Named(id),
            hir::Ty::App(a) => {
                let (id, args) = &self.hir.apps[a.0 as usize];
                LTy::App(*id, args.iter().map(|x| self.lty(*x, env)).collect())
            }
            hir::Ty::Union(_) => {
                let ms = self
                    .hir
                    .union_members(t)
                    .into_iter()
                    .map(|m| self.lty(m, env))
                    .collect();
                self.union(ms)
            }
            hir::Ty::Param(p) => env.get(&p).cloned().unwrap_or(LTy::Opaque(p)),
            hir::Ty::Proc(p) => {
                let t = &self.hir.procs[p.0 as usize];
                let all: Vec<LTy> = t.types().map(|x| self.lty(*x, env)).collect();
                LTy::Proc(all, t.muts.clone())
            }
            hir::Ty::Error | hir::Ty::Never => self.nil(),
            hir::Ty::Int(v) => LTy::Int(v),
        }
    }

    /// A union in canonical order (flattened, sorted by [`Self::order`],
    /// `Nil` last, no duplicates); a single member is that member.
    fn union(&self, members: Vec<LTy>) -> LTy {
        let nil = self.nil();
        let mut flat = Vec::new();
        for m in members {
            match m {
                LTy::Union(ms) => flat.extend(ms),
                m => flat.push(m),
            }
        }
        flat.sort_by(|a, b| (*a == nil).cmp(&(*b == nil)).then_with(|| self.order(a, b)));
        flat.dedup();
        if flat.len() == 1 {
            flat.pop().expect("one")
        } else {
            LTy::Union(flat)
        }
    }

    /// The order of a union's members: by what each type is (its drop's
    /// name, its name, then its type arguments in turn), never by its id.
    /// The order numbers the members' tags and spells the symbols of
    /// generic code instantiated with the union, and a dependency's
    /// library, keyed by its own files, is linked into every program that
    /// requires it; ids are numbered in the order a program loads its
    /// drops, so two programs gave one union two orders.
    /// Ids only break ties: two types
    /// of one drop with one name.
    fn order(&self, a: &LTy, b: &LTy) -> std::cmp::Ordering {
        fn rank(t: &LTy) -> u8 {
            match t {
                LTy::Named(_) => 0,
                LTy::App(..) => 1,
                LTy::Union(_) => 2,
                LTy::Opaque(_) => 3,
                LTy::Proc(..) => 4,
                LTy::Int(_) => 5,
            }
        }
        let named = |x: hir::TypeId, y: hir::TypeId| {
            let (tx, ty) = (self.hir.ty(x), self.hir.ty(y));
            (self.hir.drops[tx.drop].as_str(), tx.name.as_str())
                .cmp(&(self.hir.drops[ty.drop].as_str(), ty.name.as_str()))
                .then(x.cmp(&y))
        };
        let all = |xs: &[LTy], ys: &[LTy]| {
            xs.iter()
                .zip(ys)
                .map(|(x, y)| self.order(x, y))
                .find(|o| o.is_ne())
                .unwrap_or_else(|| xs.len().cmp(&ys.len()))
        };
        match (a, b) {
            (LTy::Named(x), LTy::Named(y)) => named(*x, *y),
            (LTy::App(x, xs), LTy::App(y, ys)) => named(*x, *y).then_with(|| all(xs, ys)),
            (LTy::Union(xs), LTy::Union(ys)) => all(xs, ys),
            (LTy::Proc(xs, m), LTy::Proc(ys, n)) => all(xs, ys).then_with(|| m.cmp(n)),
            (LTy::Opaque(x), LTy::Opaque(y)) => x.cmp(y),
            (LTy::Int(x), LTy::Int(y)) => x.cmp(y),
            _ => rank(a).cmp(&rank(b)),
        }
    }

    /// A type as Rain writes it: `Box(Int64)`, `String?`.
    /// A type's name in the program: a type of another drop than the main
    /// one (and not the core library) carries its drop's namespace, as
    /// source code would write it (`Http::Request`), so two drops' types of
    /// the same name stay apart (their drop and clone helpers are named
    /// after them). A second type of a name that's still
    /// taken, as when the main drop defines a `File`, is written with its
    /// drop's own name (`app::File`), as no source names it.
    fn type_name(&self, id: hir::TypeId) -> String {
        let name = plain_type_name(self.hir, id);
        if self.second_of_a_name.contains(&id) {
            return format!("{}::{name}", self.hir.drops[self.hir.ty(id).drop]);
        }
        name
    }

    fn lty_name(&self, t: &LTy) -> String {
        match t {
            LTy::Named(id) => self.type_name(*id),
            LTy::App(id, args) => format!(
                "{}({})",
                self.type_name(*id),
                args.iter()
                    .map(|a| self.lty_name(a))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            LTy::Union(ms) => {
                if ms.len() == 2 && ms[1] == self.nil() {
                    format!("{}?", self.lty_name(&ms[0]))
                } else {
                    ms.iter()
                        .map(|m| self.lty_name(m))
                        .collect::<Vec<_>>()
                        .join(" | ")
                }
            }
            LTy::Opaque(p) => self.hir.params[p.0 as usize].name.clone(),
            LTy::Int(v) => v.to_string(),
            LTy::Proc(all, muts) => {
                let (ret, ps) = all.split_last().expect("a return type");
                let ps: Vec<String> = ps
                    .iter()
                    .zip(muts)
                    .map(|(x, m)| format!("{}{}", if *m { "mut " } else { "" }, self.lty_name(x)))
                    .collect();
                format!("({}) -> {}", ps.join(", "), self.lty_name(ret))
            }
        }
    }

    /// The MIR type of a concrete type, creating struct instances as needed.
    fn mir_ty(&mut self, t: &LTy) -> Ty {
        match t {
            LTy::Named(id) => match self.hir.ty(*id).kind {
                hir::TypeKind::Primitive(hir::Prim::Arena) => Ty::Arena,
                hir::TypeKind::Primitive(hir::Prim::Scope) => Ty::Scope,
                hir::TypeKind::Primitive(hir::Prim::Lock) => Ty::Lock,
                hir::TypeKind::Primitive(hir::Prim::Void) => Ty::Prim(Prim::Nil),
                hir::TypeKind::Primitive(hir::Prim::Scheduler | hir::Prim::Net | hir::Prim::Os) => {
                    Ty::Prim(Prim::Nil)
                }
                hir::TypeKind::Primitive(p) => Ty::Prim(prim(p)),
                // An abstract class's values are its subclasses': interface
                // values (SPEC §3, §5).
                hir::TypeKind::Struct if self.hir.ty(*id).is_abstract => {
                    Ty::Dyn(self.dyn_index(*id, Vec::new()))
                }
                hir::TypeKind::Struct => Ty::Struct(self.struct_index(*id, Vec::new())),
                hir::TypeKind::Module => Ty::Dyn(self.dyn_index(*id, Vec::new())),
                // An enum is laid out as the union of its variants, in
                // declaration order (kept whole inside other unions).
                hir::TypeKind::Enum => {
                    let vs = self.hir.ty(*id).variants.clone();
                    Ty::Union(vs.iter().map(|v| self.mir_ty(&LTy::Named(*v))).collect())
                }
                _ => Ty::Prim(Prim::Nil),
            },
            LTy::App(id, args)
                if self.hir.ty(*id).kind == hir::TypeKind::Primitive(hir::Prim::Array) =>
            {
                Ty::Array(Box::new(self.mir_ty(&args[0])))
            }
            LTy::App(id, args)
                if self.hir.ty(*id).kind == hir::TypeKind::Primitive(hir::Prim::StaticArray) =>
            {
                let n = match args[1] {
                    LTy::Int(n) => Some(n as u64),
                    _ => None,
                };
                Ty::StaticArray(Box::new(self.mir_ty(&args[0])), n)
            }
            LTy::App(id, args)
                if self.hir.ty(*id).kind == hir::TypeKind::Primitive(hir::Prim::Shared) =>
            {
                Ty::Shared(Box::new(self.mir_ty(&args[0])))
            }
            LTy::App(id, args)
                if self.hir.ty(*id).kind == hir::TypeKind::Primitive(hir::Prim::Weak) =>
            {
                Ty::Weak(Box::new(self.mir_ty(&args[0])))
            }
            LTy::App(id, args)
                if self.hir.ty(*id).kind == hir::TypeKind::Primitive(hir::Prim::Atomic) =>
            {
                Ty::Atomic(Box::new(self.mir_ty(&args[0])))
            }
            LTy::App(id, args)
                if self.hir.ty(*id).kind == hir::TypeKind::Primitive(hir::Prim::Fiber) =>
            {
                Ty::Fiber(Box::new(self.mir_ty(&args[0])))
            }
            LTy::App(id, args)
                if self.hir.ty(*id).kind == hir::TypeKind::Primitive(hir::Prim::Pointer) =>
            {
                Ty::Ptr(Box::new(self.mir_ty(&args[0])))
            }
            LTy::App(id, args) if self.hir.ty(*id).kind == hir::TypeKind::Module => {
                Ty::Dyn(self.dyn_index(*id, args.clone()))
            }
            LTy::App(id, args) => Ty::Struct(self.struct_index(*id, args.clone())),
            LTy::Union(ms) => Ty::Union(ms.iter().map(|m| self.mir_ty(m)).collect()),
            LTy::Opaque(p) => Ty::Param(p.0),
            LTy::Proc(all, muts) => Ty::Dyn(self.proc_dyn(all.clone(), muts.clone())),
            // Never a value's type: integers are only type arguments.
            LTy::Int(_) => Ty::Prim(Prim::Nil),
        }
    }

    /// [`views`] of a body.
    fn views(
        &mut self,
        locals: &[hir::LocalDef],
        body: &'p hir::Expr,
        params: usize,
    ) -> Rc<Vec<bool>> {
        let hir = self.hir;
        self.views
            .entry(std::ptr::from_ref(body))
            .or_insert_with(|| Rc::new(views(hir, locals.len(), body, params)))
            .clone()
    }

    fn ty(&mut self, t: hir::Ty, env: &Env) -> Ty {
        let l = self.lty(t, env);
        self.mir_ty(&l)
    }

    /// The MIR struct for a struct with these type arguments.
    fn struct_index(&mut self, id: hir::TypeId, args: Vec<LTy>) -> u32 {
        let key = (id, args);
        if let Some(&i) = self.structs.get(&key) {
            return i;
        }
        let td = self.hir.ty(id);
        let name = if key.1.is_empty() {
            self.type_name(id)
        } else {
            self.lty_name(&LTy::App(id, key.1.clone()))
        };
        let idx = self.out.structs.len() as u32;
        self.structs.insert(key.clone(), idx);
        self.making_structs += 1;
        self.out.structs.push(StructDef {
            name,
            fields: Vec::new(),
            is_copy: false,
            finalize: None,
            needs_drop: td.class,
            heap: td.class,
        });
        let env: Env = td
            .params
            .iter()
            .copied()
            .zip(key.1.iter().cloned())
            .collect();
        let fields: Vec<(String, Ty)> = td
            .fields
            .iter()
            .map(|f| (f.name.clone(), self.ty(f.ty, &env)))
            .collect();
        // Its own `finalize`, or the nearest ancestor's (compiled for it).
        let mut fin = td.methods.get("finalize").and_then(|v| v.first().copied());
        let mut fin_inherited = false;
        let mut a = td.parent;
        while fin.is_none()
            && let Some(x) = a
        {
            fin = self
                .hir
                .ty(x)
                .methods
                .get("finalize")
                .and_then(|v| v.first().copied());
            fin_inherited = fin.is_some();
            a = self.hir.ty(x).parent;
        }
        let concrete = !key.1.iter().any(Self::has_opaque);
        let finalize = match fin {
            Some(f) if concrete && fin_inherited => Some(self.instance(f, vec![LTy::Named(id)])),
            Some(f) if concrete => Some(self.instance(f, key.1.clone())),
            _ => None,
        };
        let is_copy = !td.class && fin.is_none() && fields.iter().all(|(_, t)| self.out.is_copy(t));
        // A class's object is freed when it's dropped, whatever its fields.
        let needs_drop =
            td.class || fin.is_some() || fields.iter().any(|(_, t)| self.out.needs_drop(t));
        // `ArrayIterator`'s array is a lent copy of the one `Array#each`
        // was called on (SPEC §14, "Iterators"), and `DequeIterator`'s
        // deque of the one `Deque#each` was: they own nothing.
        let lent_copy = matches!(td.name.as_str(), "ArrayIterator" | "DequeIterator")
            && Some(td.drop) == self.hir.core_drop;
        let needs_drop = needs_drop && !lent_copy;
        let def = &mut self.out.structs[idx as usize];
        def.fields = fields;
        def.is_copy = is_copy;
        def.finalize = finalize;
        def.needs_drop = needs_drop;
        if !needs_drop && !lent_copy {
            self.unsettled.push(idx);
        }
        self.making_structs -= 1;
        if self.making_structs == 0 {
            self.settle_drops();
        }
        idx
    }

    /// A type that holds itself (`Map(value : Hash(String, Value))` in the
    /// enum `Value`) is looked at while the types inside it are still
    /// unfinished, and those say they need no drop: now that all are
    /// finished, each is asked again, until none changes.
    fn settle_drops(&mut self) {
        let mut left = std::mem::take(&mut self.unsettled);
        loop {
            let before = left.len();
            left.retain(|&i| {
                let owns = self.out.structs[i as usize]
                    .fields
                    .iter()
                    .any(|(_, t)| self.out.needs_drop(t));
                self.out.structs[i as usize].needs_drop = owns;
                !owns
            });
            if left.len() == before {
                return;
            }
        }
    }

    fn has_opaque(t: &LTy) -> bool {
        match t {
            LTy::Opaque(_) => true,
            LTy::Int(_) => false,
            LTy::App(_, a) | LTy::Union(a) | LTy::Proc(a, _) => a.iter().any(Self::has_opaque),
            LTy::Named(_) => false,
        }
    }

    /// The function for `func` with these type arguments, queued to be
    /// lowered the first time it's asked for.
    /// The interface standing for proc type `all` (parameters, then the
    /// return type): one slot, `call`, borrowing its arguments, those of
    /// its `mut` parameters for writing.
    fn proc_dyn(&mut self, all: Vec<LTy>, muts: Vec<bool>) -> u32 {
        let key = (all, muts);
        if let Some(&d) = self.proc_dyns.get(&key) {
            return d;
        }
        let idx = self.out.dyns.len() as u32;
        self.proc_dyns.insert(key.clone(), idx);
        let (all, muts) = key;
        let name = self.lty_name(&LTy::Proc(all.clone(), muts.clone()));
        self.out.dyns.push(DynDef {
            name,
            slots: Vec::new(),
        });
        self.dyn_slots.push(Vec::new());
        let (ret, ps) = all.split_last().expect("a return type");
        let slot = DynSlot {
            name: "call".into(),
            self_kind: ParamKind::Read,
            params: ps
                .iter()
                .zip(muts)
                .map(|(p, m)| {
                    let kind = if m { ParamKind::Mut } else { ParamKind::Read };
                    (self.mir_ty(p), kind)
                })
                .collect(),
            ret: self.mir_ty(ret),
        };
        self.out.dyns[idx as usize].slots = vec![slot];
        idx
    }

    /// Whether a concrete type is an interface value's.
    fn is_dyn(&self, t: &LTy) -> bool {
        matches!(t, LTy::Named(id) | LTy::App(id, _)
            if self.hir.ty(*id).kind == hir::TypeKind::Module || self.hir.ty(*id).is_abstract)
    }

    /// Whether a checked type is an abstract class.
    fn abstract_class(&self, t: hir::Ty) -> Option<hir::TypeId> {
        match t {
            hir::Ty::Named(id) if self.hir.ty(id).is_abstract => Some(id),
            _ => None,
        }
    }

    /// The MIR index of interface `id` (with type arguments `args`) as a
    /// value type, adding it on first use.
    fn dyn_index(&mut self, id: hir::TypeId, args: Vec<LTy>) -> u32 {
        let key = (id, args);
        if let Some(&i) = self.dyns.get(&key) {
            return i;
        }
        let idx = self.out.dyns.len() as u32;
        self.dyns.insert(key.clone(), idx);
        let td = self.hir.ty(id);
        let name = if key.1.is_empty() {
            self.type_name(id)
        } else {
            self.lty_name(&LTy::App(id, key.1.clone()))
        };
        self.out.dyns.push(DynDef {
            name,
            slots: Vec::new(),
        });
        // Reserved now: working out the slots' types can add other
        // interfaces (one named in a parameter or the return type), which
        // must land after this one in both lists.
        self.dyn_slots.push(Vec::new());
        let mut env: Env = td
            .params
            .iter()
            .copied()
            .zip(key.1.iter().cloned())
            .collect();
        let funcs: Vec<hir::FuncId> = if td.is_abstract {
            // An abstract class: every method a subclass may implement or
            // override, its own and its ancestors', and the getters of
            // fields a copy can be made of.
            if let Some(s) = td.self_param {
                env.insert(s, LTy::Named(id));
            }
            let mut out: Vec<hir::FuncId> = Vec::new();
            let mut a = Some(id);
            while let Some(x) = a {
                let mut own: Vec<hir::FuncId> =
                    self.hir.ty(x).methods.values().flatten().copied().collect();
                own.sort();
                for f in own {
                    let def = self.hir.func(f);
                    let slot = match def.body {
                        // A body `rain check`'s cache left out counts as
                        // there: the slots are what a full check makes.
                        FuncBody::Abstract | FuncBody::Code(_) | FuncBody::Missing => {
                            def.name != "finalize"
                        }
                        FuncBody::Getter(_) => {
                            let r = def.ret;
                            matches!(r, hir::Ty::Named(t) if self.hir.ty(t).is_copy)
                                || r == hir::Ty::Named(self.hir.prims[&hir::Prim::String])
                        }
                        _ => false,
                    };
                    let shadowed = out.iter().any(|g| {
                        let gd = self.hir.func(*g);
                        gd.name == def.name && gd.params.len() == def.params.len()
                    });
                    if slot && !shadowed {
                        out.push(f);
                    }
                }
                a = self.hir.ty(x).parent;
            }
            out
        } else {
            let mut v: Vec<hir::FuncId> = td
                .methods
                .values()
                .flatten()
                .copied()
                .filter(|f| {
                    matches!(self.hir.func(*f).body, FuncBody::Abstract)
                        || self.replaced.contains(f)
                })
                .collect();
            v.sort();
            v
        };
        let slots = funcs
            .iter()
            .map(|&f| {
                let def = self.hir.func(f);
                DynSlot {
                    name: def.name.clone(),
                    self_kind: self_kind_of(self.hir, f),
                    params: def
                        .params
                        .iter()
                        .map(|p| (self.ty(p.ty, &env), param_kind(p.mode)))
                        .collect(),
                    ret: self.ty(def.ret, &env),
                }
            })
            .collect();
        self.out.dyns[idx as usize].slots = slots;
        self.dyn_slots[idx as usize] = funcs;
        idx
    }

    /// Lowers every queued job.
    fn drain(&mut self) {
        while let Some(job) = self.queue.pop_front() {
            let child =
                self.proc_jobs.contains_key(&job.id.0) || self.spawn_jobs.contains_key(&job.id.0);
            let origin = if child {
                self.child_origins.remove(&job.id.0).flatten()
            } else {
                Some(job.func)
            };
            if let Some(o) = origin {
                self.origins.insert(job.id.0, o);
            }
            self.current = origin;
            let found = self.found;
            let f = self.function(&job);
            if self.found > found {
                self.out.diag_fns.push(job.id);
            }
            self.current = None;
            self.funcs[job.id.0 as usize] = Some(f);
        }
    }

    fn instance(&mut self, func: hir::FuncId, targs: Vec<LTy>) -> FnId {
        let key = (func, targs);
        if let Some(&id) = self.fns.get(&key) {
            return id;
        }
        let id = FnId(self.funcs.len() as u32);
        self.funcs.push(None);
        self.fns.insert(key.clone(), id);
        self.queue.push_back(Job {
            func: key.0,
            targs: key.1,
            id,
            check_only: false,
        });
        id
    }

    /// Abstract method `func` of `Clone`, `Equatable`, `Hashable` or
    /// `Inspectable` compiled for a union `Self` (in `targs`), adding it on
    /// first use (SPEC §5, decided 2026-10-30).
    fn union_instance(&mut self, func: hir::FuncId, targs: Vec<LTy>) -> FnId {
        let key = (func, targs);
        if let Some(&id) = self.fns.get(&key) {
            return id;
        }
        let id = FnId(self.funcs.len() as u32);
        self.funcs.push(None);
        self.fns.insert(key.clone(), id);
        self.union_jobs.insert(id.0);
        self.queue.push_back(Job {
            func: key.0,
            targs: key.1,
            id,
            check_only: false,
        });
        id
    }

    /// The core function a union's method calls for each member (std's
    /// `union_member_clone` and friends), compiled for that member.
    fn member_helper(&mut self, name: &str, member: LTy) -> FnId {
        let core = self.hir.core_drop.expect("the core library");
        let f = self.hir.free_funcs[core]
            .get(name)
            .and_then(|fs| fs.first())
            .copied()
            .unwrap_or_else(|| unreachable!("core defines `{name}`"));
        self.instance(f, vec![member])
    }

    /// The body of a union's `clone`, `==`, `hash(mut h)` or `inspect`: one
    /// branch per member, each running the member's own method on what the
    /// value holds. `==` is false for different members; `hash` mixes in
    /// the member's index first, then the member's hash.
    fn union_fn(&mut self, job: &Job) -> Function {
        let hir = self.hir;
        let f = hir.func(job.func);
        let Owner::Instance(t) = f.owner else {
            unreachable!("interface methods are instance methods")
        };
        let env: Env = hir
            .generic_params(job.func)
            .into_iter()
            .zip(job.targs.iter().cloned())
            .collect();
        let name = self.fn_name(f, &env);
        let st = self.self_lty(t, &env);
        let LTy::Union(members) = st.clone() else {
            unreachable!("a union's method on {st:?}")
        };
        let op = match (f.name.as_str(), f.params.len()) {
            ("clone", 0) => "clone",
            ("inspect", 0) => "inspect",
            ("hash", 1) => "hash",
            ("==", 1) => "eq",
            _ => unreachable!("no union method `{}`", f.name),
        };
        let span = f.span;
        let mut b = Builder::new(self, span, env.clone(), false);
        let uty = b.l.mir_ty(&st);
        let s = b.add_local(LocalDecl {
            name: Some("self".into()),
            span: Some(span),
            source: None,
            binding: false,
            ty: uty.clone(),
            kind: LocalKind::SelfParam(ParamKind::Read),
        });
        let other = (!f.params.is_empty()).then(|| {
            let p = &f.params[0];
            let ty = b.ty(p.ty);
            b.add_local(LocalDecl {
                name: Some(p.name.clone()),
                span: Some(span),
                source: None,
                binding: false,
                ty,
                kind: LocalKind::Param(param_kind(p.mode)),
            })
        });
        b.frames.push(Vec::new());
        let ret = b.ty(f.ret);
        let result = b.temp(ret.clone());
        let join = b.new_block(span);
        let n = members.len();
        for (k, m) in members.into_iter().enumerate() {
            let k32 = k as u32;
            if k + 1 < n {
                let is = b.temp(Ty::Prim(Prim::Bool));
                b.push(
                    Statement::Assign(
                        Place::local(is),
                        Rvalue::IsMember(Operand::Ref(Place::local(s)), vec![k32]),
                    ),
                    span,
                );
                let here = b.new_block(span);
                let next = b.new_block(span);
                b.set_term(
                    Terminator::If(Operand::Copy(Place::local(is)), here, next),
                    span,
                );
                b.switch_to(here);
                b.union_arm(op, m, k32, s, other, result, &uty, span);
                b.set_term(Terminator::Goto(join), span);
                b.switch_to(next);
            } else {
                b.union_arm(op, m, k32, s, other, result, &uty, span);
                b.set_term(Terminator::Goto(join), span);
            }
        }
        b.switch_to(join);
        let v = b.adapt(Val::Place(Place::local(result)), Use::Consume, span);
        b.ret(v, span);
        let (locals, blocks) = b.done();
        let params = 1 + f.params.len();
        Function {
            symbol: symbol(&hir.drops[f.drop], &name, params),
            name,
            params,
            ret,
            drop: f.drop,
            check_only: false,
            instance: true,
            skipped: false,
            parent: None,
            locals,
            blocks,
            span,
        }
    }

    /// The MIR index of C function `e` (declared by `f`), adding it on
    /// first use. Only called C functions end up in the program.
    fn extern_index(&mut self, e: usize, f: &hir::FuncDef) -> u32 {
        if let Some(&i) = self.externs.0.get(&e) {
            return i;
        }
        let env = Env::new();
        let params = f.params.iter().map(|p| self.ty(p.ty, &env)).collect();
        let ret = self.ty(f.ret, &env);
        let def = ExternFn {
            c_name: self.hir.externs[e].c_name.clone(),
            params,
            ret,
            span: f.span,
        };
        let i = self.externs.1.len() as u32;
        self.externs.1.push(def);
        self.externs.0.insert(e, i);
        i
    }

    /// The type `self` has in a method of `t`, for these arguments.
    fn self_lty(&self, t: hir::TypeId, env: &Env) -> LTy {
        let td = self.hir.ty(t);
        if let Some(s) = td.self_param {
            return env.get(&s).cloned().unwrap_or(LTy::Opaque(s));
        }
        if td.params.is_empty() {
            return LTy::Named(t);
        }
        LTy::App(
            t,
            td.params
                .iter()
                .map(|p| env.get(p).cloned().unwrap_or(LTy::Opaque(*p)))
                .collect(),
        )
    }

    /// The readable name of a function instance: `Point#plus`,
    /// `Box(Int64)#get`, `Version#>` (an interface method on Version),
    /// `max(Int64)`.
    fn fn_name(&self, f: &hir::FuncDef, env: &Env) -> String {
        let base = match f.owner {
            Owner::Free => f.name.clone(),
            // An interface's (or abstract class's) method compiled for a type
            // also says where it's from: `Square#describe@Shape`, unlike the
            // type's own `Square#describe`, which `super` may call it from.
            Owner::Instance(t) if self.hir.ty(t).self_param.is_some() => format!(
                "{}#{}@{}",
                self.lty_name(&self.self_lty(t, env)),
                f.name,
                self.hir.ty(t).name
            ),
            Owner::Instance(t) => format!("{}#{}", self.lty_name(&self.self_lty(t, env)), f.name),
            // A module's class methods (`Levenshtein.distance`) are named
            // after the module: its `Self` is only for its instance methods.
            // (Compiled for a type that includes the module, it's named
            // after that type, as below.)
            Owner::Class(t)
                if self.hir.ty(t).kind == hir::TypeKind::Module
                    && matches!(self.self_lty(t, env), LTy::Opaque(_)) =>
            {
                format!("{}.{}", self.hir.ty(t).name, f.name)
            }
            Owner::Class(t) => format!("{}.{}", self.lty_name(&self.self_lty(t, env)), f.name),
        };
        if f.type_params.is_empty() {
            return base;
        }
        let args: Vec<String> = f
            .type_params
            .iter()
            .map(|p| self.lty_name(&env.get(p).cloned().unwrap_or(LTy::Opaque(*p))))
            .collect();
        format!("{base}({})", args.join(", "))
    }

    /// A generic function instance whose type arguments nest deeper than
    /// any program writes: code that calls itself with a bigger type
    /// (`f([x])` inside `f(x : T)`) would need an instance for every depth,
    /// so lowering would never end. E0423 at the function, and a stub that
    /// calls nothing, so the worklist ends.
    fn endless_fn(&mut self, job: &Job, deep: LTy) -> Function {
        let hir = self.hir;
        let f = hir.func(job.func);
        let span = f.span;
        let shown = self.lty_name(&deep);
        let shown = if shown.chars().count() > 80 {
            let cut: String = shown.chars().take(60).collect();
            format!("{cut}...")
        } else {
            shown
        };
        let d = rain_diagnostics::Diagnostic::new(
            &rain_diagnostics::codes::E0423,
            format!(
                "`{}` is instantiated with ever bigger types, without end",
                f.name
            ),
        )
        .at(span)
        .label("each call makes a new instance")
        .note(format!(
            "it reached `{shown}`; no instance may nest types over {MAX_TYPE_DEPTH} deep or hold over {MAX_TYPE_SIZE}"
        ))
        .help("call it with the same type it was given (or a fixed one), or take an `Array(T)` and recurse over it");
        self.found += 1;
        if !self
            .out
            .diags
            .iter()
            .any(|x| x.span == d.span && x.code.id == d.code.id)
        {
            self.out.diags.push(d);
        }
        let env: Env = hir
            .generic_params(job.func)
            .into_iter()
            .zip(job.targs.iter().cloned())
            .collect();
        let name = self.fn_name(f, &env);
        let mut b = Builder::new(self, f.span, env, true);
        let ret = b.ty(f.ret);
        let params = f.params.len() + usize::from(matches!(f.owner, Owner::Instance(_)));
        Function {
            symbol: symbol(&hir.drops[f.drop], &name, params),
            name,
            params,
            ret,
            drop: f.drop,
            check_only: true,
            instance: false,
            skipped: true,
            parent: None,
            locals: Vec::new(),
            blocks: Vec::new(),
            span: f.span,
        }
    }

    fn function(&mut self, job: &Job) -> Function {
        if let Some(pj) = self.proc_jobs.remove(&job.id.0) {
            return self.proc_fn(job, pj);
        }
        if let Some(sj) = self.spawn_jobs.remove(&job.id.0) {
            return self.spawn_fn(job, sj);
        }
        if self.union_jobs.remove(&job.id.0) {
            return self.union_fn(job);
        }
        let hir = self.hir;
        let f = hir.func(job.func);
        if let Some(deep) = job.targs.iter().find(|t| too_big(t)) {
            return self.endless_fn(job, deep.clone());
        }
        if let FuncBody::Getter(i) = f.body {
            return self.getter_fn(job, i);
        }
        let outside = self.only.is_some_and(|o| !o.contains(&job.func))
            && job.targs.is_empty()
            && f.block.is_none()
            && matches!(f.body, FuncBody::Code(_));
        // Only the ownership checker reads a check-only copy, and it has
        // this one's result.
        let reused = self.stub_unchanged && job.check_only && hir.unchanged.contains(&job.func);
        if matches!(f.body, FuncBody::Missing) || outside || reused {
            // Generic code compiled for these arguments needs its body:
            // `rain check`'s cache left out one that code it checked
            // reaches other than by calling it (an interface's vtable, a
            // struct's `finalize`).
            if self.only.is_none() && !job.check_only && !job.targs.is_empty() {
                self.out.missing.push(job.func);
            }
            // Left unchecked by `rain check`'s cache: only its signature
            // matters to the code calling it.
            let env: Env = hir
                .generic_params(job.func)
                .into_iter()
                .zip(job.targs.iter().cloned())
                .collect();
            let name = self.fn_name(f, &env);
            let mut b = Builder::new(self, f.span, env, true);
            let ret = b.ty(f.ret);
            let params = f.params.len() + usize::from(matches!(f.owner, Owner::Instance(_)));
            return Function {
                symbol: symbol(&hir.drops[f.drop], &name, params),
                name,
                params,
                ret,
                drop: f.drop,
                check_only: true,
                instance: false,
                skipped: true,
                parent: None,
                locals: Vec::new(),
                blocks: Vec::new(),
                span: f.span,
            };
        }
        let Some(body) = self.code(job.func) else {
            unreachable!("only functions with bodies")
        };
        let env: Env = hir
            .generic_params(job.func)
            .into_iter()
            .zip(job.targs.iter().cloned())
            .collect();
        let name = self.fn_name(f, &env);
        let mut b = Builder::new(self, f.span, env.clone(), job.check_only);
        b.self_id = Some(job.id);
        let instance = matches!(f.owner, Owner::Instance(_));
        if let Owner::Instance(t) = f.owner {
            let st = b.l.self_lty(t, &env);
            let ty = b.l.mir_ty(&st);
            let s = b.add_local(LocalDecl {
                name: Some("self".into()),
                span: Some(f.span),
                source: None,
                binding: false,
                ty,
                kind: LocalKind::SelfParam(self_kind_of(hir, job.func)),
            });
            b.scopes[0].self_place = Some(Place::local(s));
        }
        b.scopes[0].hir_locals = &body.locals;
        b.scopes[0].views = b.l.views(&body.locals, &body.expr, f.params.len());
        b.scopes[0].params = f.params.iter().map(|p| param_kind(p.mode)).collect();
        b.scopes[0].self_kind = instance.then(|| self_kind_of(hir, job.func));
        b.returned(&body.expr);
        for (i, l) in body.locals.iter().enumerate() {
            let ty = b.ty(l.ty);
            let kind = if i < f.params.len() {
                LocalKind::Param(param_kind(f.params[i].mode))
            } else if l.name.starts_with('%') {
                LocalKind::Temp
            } else {
                LocalKind::Var
            };
            let local = b.add_local(LocalDecl {
                name: (!l.name.starts_with('%')).then(|| l.name.clone()),
                span: (!l.name.starts_with('%')).then_some(l.span),
                source: None,
                binding: l.binding,
                ty,
                kind,
            });
            b.scopes[0].map.push(Place::local(local));
        }
        b.contracts = body.contracts.as_deref();
        b.entry_contracts(f.span);
        b.frames.push(Vec::new());
        let v = b.operand(&body.expr, Use::Consume);
        b.ret(v, body.exit);
        let ret = b.ty(f.ret);
        let (locals, blocks) = b.done();
        let params = f.params.len() + usize::from(instance);
        Function {
            symbol: symbol(&hir.drops[f.drop], &name, params),
            name,
            params,
            ret,
            drop: f.drop,
            check_only: job.check_only,
            instance: !job.targs.is_empty() && !job.check_only,
            skipped: false,
            parent: None,
            locals,
            blocks,
            span: f.span,
        }
    }

    /// A proc's body as a function: `self` is its environment (captures,
    /// read-only), then its parameters.
    fn proc_fn(&mut self, job: &Job, pj: ProcJob<'p>) -> Function {
        let HK::Proc {
            params,
            uses,
            captures,
            locals,
            body,
            ..
        } = &pj.expr.kind
        else {
            unreachable!("a proc")
        };
        let span = pj.expr.span;
        let instance = !pj.env.is_empty() && !job.check_only;
        let mut b = Builder::new(self, span, pj.env.clone(), job.check_only);
        b.self_id = Some(job.id);
        let s = b.add_local(LocalDecl {
            name: Some("self".into()),
            span: Some(span),
            source: None,
            binding: false,
            ty: Ty::Struct(pj.env_struct),
            kind: LocalKind::SelfParam(ParamKind::Read),
        });
        b.scopes[0].hir_locals = pj.hir_locals;
        b.scopes[0].views = b.l.views(pj.hir_locals, body, 0);
        b.returned(body);
        let mut map = vec![Place::local(s); pj.hir_locals.len()];
        for (i, c) in captures.iter().enumerate() {
            map[c.0 as usize] = Place::local(s).field(i as u32);
        }
        for (k, (p, u)) in params.iter().zip(uses).enumerate() {
            // Given a value, a `mut` parameter changes what it's lent; it's
            // never a view of something else.
            Rc::make_mut(&mut b.scopes[0].views)[p.0 as usize] = false;
            let l = &pj.hir_locals[p.0 as usize];
            let ty = b.ty(l.ty);
            let local = b.add_local(LocalDecl {
                name: Some(l.name.clone()),
                span: Some(l.span),
                source: None,
                binding: false,
                ty,
                kind: LocalKind::Param(if *u == hir::BlockUse::Read {
                    ParamKind::Read
                } else {
                    ParamKind::Mut
                }),
            });
            let mut place = Place::local(local);
            if *u == hir::BlockUse::Offered {
                place.lent = true;
                place.hand = Some(Hand {
                    out: None,
                    param: k as u32,
                    depth: 0,
                    offered: Some(l.span),
                });
            }
            map[p.0 as usize] = place;
        }
        for i in locals.0..locals.1 {
            if params.iter().any(|p| p.0 == i) {
                continue;
            }
            let l = &pj.hir_locals[i as usize];
            let ty = b.ty(l.ty);
            let named = !l.name.starts_with('%');
            let local = b.add_local(LocalDecl {
                name: named.then(|| l.name.clone()),
                span: named.then_some(l.span),
                source: None,
                binding: l.binding,
                ty,
                kind: if named {
                    LocalKind::Var
                } else {
                    LocalKind::Temp
                },
            });
            map[i as usize] = Place::local(local);
        }
        b.scopes[0].map = map;
        b.frames.push(Vec::new());
        let v = b.operand(body, Use::Consume);
        b.ret(v, span);
        let ret = b.ty(body.ty);
        let (all, blocks) = b.done();
        let name = format!("proc{}", job.id.0);
        let nparams = params.len() + 1;
        Function {
            symbol: symbol(&self.hir.drops[pj.drop], &name, nparams),
            name,
            params: nparams,
            ret,
            drop: pj.drop,
            check_only: job.check_only,
            instance,
            skipped: false,
            parent: pj.parent,
            locals: all,
            blocks,
            span,
        }
    }

    /// A spawned block's body as a function: its captures (read in place,
    /// or copied), then its parameters (owned). A value that's one of its
    /// `Error` members fails the scope before it's returned.
    fn spawn_fn(&mut self, job: &Job, sj: SpawnJob<'p>) -> Function {
        // A detached fiber owns its captures; a spawned one reads them.
        let elem_param;
        let no_params = Vec::new();
        let no_errs = Vec::new();
        let (params, captures, locals, body, errs, owned) = match &sj.expr.kind {
            HK::Spawn {
                params,
                captures,
                locals,
                body,
                errs,
                ..
            } => (params, captures, locals, body, errs, false),
            HK::Detach {
                captures,
                locals,
                body,
            } => (&no_params, captures, locals, body, &no_errs, true),
            HK::ParMap {
                param,
                captures,
                locals,
                body,
                ..
            } => {
                elem_param = vec![*param];
                (&elem_param, captures, locals, body, &no_errs, false)
            }
            _ => unreachable!("a spawn"),
        };
        let par_map = matches!(sj.expr.kind, HK::ParMap { .. });
        let span = sj.expr.span;
        let instance = !sj.env.is_empty() && !job.check_only;
        let mut b = Builder::new(self, span, sj.env.clone(), job.check_only);
        b.self_id = Some(job.id);
        b.scopes[0].hir_locals = sj.hir_locals;
        b.scopes[0].views = b.l.views(sj.hir_locals, body, 0);
        let mut map = vec![Place::local(Local(0)); sj.hir_locals.len()];
        for c in captures {
            let l = &sj.hir_locals[c.0 as usize];
            let ty = b.ty(l.ty);
            let local = b.add_local(LocalDecl {
                name: Some(l.name.clone()),
                span: Some(l.span),
                source: None,
                binding: false,
                ty,
                kind: LocalKind::Param(if owned {
                    ParamKind::Own
                } else {
                    ParamKind::Read
                }),
            });
            map[c.0 as usize] = Place::local(local);
        }
        for p in params {
            let l = &sj.hir_locals[p.0 as usize];
            let ty = b.ty(l.ty);
            // `par_map`'s element is lent; values passed to `spawn` move in.
            let local = b.add_local(LocalDecl {
                name: Some(l.name.clone()),
                span: Some(l.span),
                source: None,
                binding: false,
                ty,
                kind: LocalKind::Param(if par_map {
                    ParamKind::Read
                } else {
                    ParamKind::Own
                }),
            });
            map[p.0 as usize] = Place::local(local);
        }
        for i in locals.0..locals.1 {
            if params.iter().any(|p| p.0 == i) {
                continue;
            }
            let l = &sj.hir_locals[i as usize];
            let ty = b.ty(l.ty);
            let named = !l.name.starts_with('%');
            let local = b.add_local(LocalDecl {
                name: named.then(|| l.name.clone()),
                span: named.then_some(l.span),
                source: None,
                binding: l.binding,
                ty,
                kind: if named {
                    LocalKind::Var
                } else {
                    LocalKind::Temp
                },
            });
            map[i as usize] = Place::local(local);
        }
        b.scopes[0].map = map;
        b.frames.push(Vec::new());
        if !errs.is_empty() {
            b.fiber_errs = Some((body.ty, errs.clone()));
        }
        let v = b.operand(body, Use::Consume);
        let op = if errs.is_empty() {
            v
        } else {
            let rty = b.ty(body.ty);
            let r = b.temp(rty);
            b.push(Statement::Assign(Place::local(r), Rvalue::Use(v)), span);
            b.fail_if_error(Place::local(r), body.ty, errs, span);
            Operand::Move(Place::local(r), span)
        };
        b.ret(op, span);
        let ret = b.ty(body.ty);
        let (all, blocks) = b.done();
        let nparams = captures.len() + params.len();
        Function {
            symbol: symbol(
                &self.hir.drops[sj.drop],
                &format!("spawn{}", job.id.0),
                nparams,
            ),
            name: if owned {
                "detached fiber".into()
            } else if par_map {
                "par_map block".into()
            } else {
                "spawned block".into()
            },
            params: nparams,
            ret,
            drop: sj.drop,
            check_only: job.check_only,
            instance,
            skipped: false,
            parent: sj.parent,
            locals: all,
            blocks,
            span,
        }
    }

    /// A getter as a function, for an interface's vtable: it returns a copy
    /// of its field (a clone, for a `String`) that the caller owns.
    fn getter_fn(&mut self, job: &Job, field: usize) -> Function {
        let hir = self.hir;
        let f = hir.func(job.func);
        let Owner::Instance(t) = f.owner else {
            unreachable!("getters are instance methods")
        };
        let env: Env = hir
            .generic_params(job.func)
            .into_iter()
            .zip(job.targs.iter().cloned())
            .collect();
        let name = self.fn_name(f, &env);
        let mut b = Builder::new(self, f.span, env.clone(), job.check_only);
        let st = b.l.self_lty(t, &env);
        let sty = b.l.mir_ty(&st);
        let s = b.add_local(LocalDecl {
            name: Some("self".into()),
            span: Some(f.span),
            source: None,
            binding: false,
            ty: sty,
            kind: LocalKind::SelfParam(ParamKind::Read),
        });
        b.frames.push(Vec::new());
        let mut p = Place::local(s).field(field as u32);
        p.lent = true;
        let v = b.owned_copy(Val::Place(p), f.ret, f.span);
        let op = b.adapt(v, Use::Consume, f.span);
        b.ret(op, f.span);
        let ret = b.ty(f.ret);
        let (locals, blocks) = b.done();
        Function {
            symbol: symbol(&hir.drops[f.drop], &name, 1),
            name,
            params: 1,
            ret,
            drop: f.drop,
            check_only: job.check_only,
            instance: !job.targs.is_empty() && !job.check_only,
            skipped: false,
            parent: None,
            locals,
            blocks,
            span: f.span,
        }
    }

    fn const_fn(
        &mut self,
        drop: usize,
        name: &str,
        ty: hir::Ty,
        value: &'p hir::Expr,
        span: rain_diagnostics::Span,
    ) -> Function {
        let hir = self.hir;
        let mut b = Builder::new(self, span, Env::new(), false);
        b.frames.push(Vec::new());
        let v = b.operand(value, Use::Consume);
        b.ret(v, span);
        let ret = b.ty(ty);
        let (locals, blocks) = b.done();
        Function {
            name: format!("const {name}"),
            symbol: symbol(&hir.drops[drop], &format!("const {name}"), 0),
            params: 0,
            ret,
            drop,
            check_only: false,
            instance: false,
            skipped: false,
            parent: None,
            locals,
            blocks,
            span,
        }
    }
}

/// How an expression's value is used.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Use {
    /// Moved (or copied) into a new owner.
    Consume,
    /// Read for the statement.
    Borrow,
    /// Lent for writing for the statement.
    Mutate,
}

/// A lowered value: a place or a constant.
enum Val {
    Place(Place),
    Const(Const),
}

/// A body being lowered: the function's own (scope 0), or a method body
/// inlined at a call that passes it a block.
struct Scope<'p> {
    /// The MIR place of each of the body's locals (borrowed parameters of
    /// an inlined method are the caller's places).
    map: Vec<Place>,
    /// The body's checked locals.
    hir_locals: &'p [hir::LocalDef],
    /// Which of them keep a lent value as a view of it (see [`views`]).
    views: Rc<Vec<bool>>,
    /// The storage of those that name a lent value now, for one given a
    /// value of its own later (in another branch).
    storage: BTreeMap<usize, Place>,
    /// How the function takes its parameters and `self`; no parameters for
    /// a proc or a fiber, whose captures the checker knows as borrowed. An
    /// inlined method's parameters are the caller's places, so their MIR
    /// locals don't tell.
    params: Vec<ParamKind>,
    self_kind: Option<ParamKind>,
    /// `self`, in a method.
    self_place: Option<Place>,
    /// What the body's generic parameters stand for.
    env: Env,
    /// The block its `yield`s run, for an inlined method.
    block: Option<Yieldee<'p>>,
    /// Where `return` goes in an inlined method: the call's result and the
    /// block after the call. `None` for the function itself.
    ret: Option<(Local, BlockId)>,
    /// Enclosing `while` loops: (condition, exit, how many of
    /// [`Builder::extended`] were live when its body started, so `break`
    /// and `next` drop the ones made since).
    loops: Vec<(BlockId, BlockId, usize)>,
    /// How many arena blocks were open when this body started: a `return`
    /// leaves the ones opened since.
    arena_base: u32,
}

/// The block an inlined method yields to.
#[derive(Clone)]
struct Yieldee<'p> {
    arg: &'p hir::BlockArg,
    /// The scope the block was written in.
    home: usize,
    /// The call's result and the block after it (for `break`), and the
    /// scope of the inlined method.
    call: (Local, BlockId, usize),
    /// The caller's places the method has lent `mut` (its `mut`
    /// parameters, a mutating `self`): the block can't change them while
    /// it runs (E0313), since the method may hold a narrowing of them
    /// across the `yield`.
    lent_mut: Vec<Place>,
    /// The method's name, for messages.
    method: &'p str,
}

/// A run of a block, while its body is lowered: where `next` goes.
struct Run {
    /// What the `yield` returns (`None` when the block's value is ignored),
    /// and the block after the `yield`.
    next: (Option<Local>, BlockId),
    /// The call the block was passed to: its result, the block after it,
    /// and its scope (for `break`).
    call: (Local, BlockId, usize),
    /// How many of [`Builder::extended`] were live when the run started:
    /// `next` drops the ones made since.
    extended: usize,
    /// The [`Statement::HandOut`] it started with, if it has `mut`
    /// parameters.
    hand: Option<u32>,
}

struct Builder<'l, 'p> {
    l: &'l mut Lowerer<'p>,
    /// Lowering the check-only copy of generic code.
    check: bool,
    locals: Vec<LocalDecl>,
    /// For each local: the depth of the scope stack when it was made (an
    /// inlined method's return drops the locals of its scope and deeper).
    depth: Vec<usize>,
    blocks: Vec<Block>,
    cur: usize,
    /// Bodies being lowered: the function's and inlined methods', outermost
    /// first.
    scopes: Vec<Scope<'p>>,
    /// The scope whose code is being lowered (a block's body is lowered in
    /// the scope it was written in).
    lex: usize,
    runs: Vec<Run>,
    /// How many [`Statement::HandOut`]s there are so far.
    hands: u32,
    /// The caller's places lent to the read-only parameters of the inlined
    /// methods being lowered, each with its anchor (a `Lent` local): a
    /// narrowed read of such a place holds its anchor, so nothing may change
    /// the place between the call's start and that read (E0313).
    inline_lent: Vec<(Local, Place, rain_diagnostics::Span)>,
    /// Temporaries created by each enclosing statement, innermost last.
    frames: Vec<Vec<Local>>,
    /// The temporaries a condition binding is lent from (SPEC §4, Q23a),
    /// as the bindings are lowered: a condition takes the ones made since
    /// it started.
    binding_roots: Vec<Local>,
    /// The frame (its index in `frames`) of the condition being lowered,
    /// if a statement lowered directly in it should hand such temporaries
    /// to it rather than drop them.
    cond_frame: Option<usize>,
    /// Temporaries of `if` and `while` conditions kept alive until the end
    /// of their statement because a binding is lent from them, innermost
    /// last: `break` and `next` drop the ones made inside their loop.
    extended: Vec<Local>,
    /// The expressions whose value a function or proc returns (see
    /// [`Builder::returned`]).
    returns: HashSet<*const hir::Expr>,
    /// `Lent` locals that name a whole borrowed parameter: a `String` one
    /// isn't copied where it's kept, as the parameter isn't.
    param_names: HashSet<u32>,
    /// Owned `String`s moved to a new owner, to copy instead where they're
    /// used again ([`crate::stored`]).
    stored: Vec<crate::stored::Stored>,
    /// Borrow guards and the `Shared` handle each borrows.
    guards: BTreeMap<u32, Place>,
    /// Arena blocks around the code being lowered (SPEC §10).
    arena_depth: u32,
    /// The arena depth new values are allocated at: the innermost block's,
    /// or shallower while computing a value kept beyond it.
    window: u32,
    /// For each local, the arena depth its value lives at: where a named
    /// variable is first assigned, or where a temporary is made.
    regions: Vec<u32>,
    /// Named variables assigned so far (the first assignment sets the
    /// region).
    assigned: BTreeSet<u32>,
    /// The function being lowered, and how many procs and spawned blocks
    /// it has made so far: their [`Function::parent`].
    self_id: Option<FnId>,
    children: u32,
    /// In a spawned fiber's function: its value's type and `Error`
    /// members, so a `return` of an error fails the scope as the block's
    /// last value does.
    fiber_errs: Option<(hir::Ty, Vec<usize>)>,
    /// Iterator chains being lowered, outermost first (SPEC §14,
    /// "Iterators"): what each borrows, read again where it's used up.
    chains: Vec<Vec<Operand>>,
    /// Blocks kept by an iterator chain that's used up in its expression:
    /// they borrow what they capture (SPEC §8).
    borrowing: BTreeSet<*const hir::Expr>,
    /// The function's contract (SPEC §3, "Contracts"): `expects` checked
    /// on entry, `ensures` and the type's invariant at every return.
    contracts: Option<&'p hir::Contracts>,
}

impl<'l, 'p> Builder<'l, 'p> {
    fn new(
        l: &'l mut Lowerer<'p>,
        span: rain_diagnostics::Span,
        env: Env,
        check: bool,
    ) -> Builder<'l, 'p> {
        Builder {
            l,
            check,
            locals: Vec::new(),
            depth: Vec::new(),
            blocks: vec![Block {
                stmts: Vec::new(),
                term: Terminator::Unreachable,
                term_span: span,
            }],
            cur: 0,
            scopes: vec![Scope {
                map: Vec::new(),
                hir_locals: &[],
                views: Rc::default(),
                storage: BTreeMap::new(),
                params: Vec::new(),
                self_kind: None,
                self_place: None,
                env,
                block: None,
                ret: None,
                loops: Vec::new(),
                arena_base: 0,
            }],
            lex: 0,
            runs: Vec::new(),
            hands: 0,
            inline_lent: Vec::new(),
            frames: Vec::new(),
            binding_roots: Vec::new(),
            cond_frame: None,
            extended: Vec::new(),
            returns: HashSet::new(),
            param_names: HashSet::new(),
            stored: Vec::new(),
            guards: BTreeMap::new(),
            arena_depth: 0,
            window: 0,
            regions: Vec::new(),
            assigned: BTreeSet::new(),
            self_id: None,
            children: 0,
            fiber_errs: None,
            chains: Vec::new(),
            borrowing: BTreeSet::new(),
            contracts: None,
        }
    }

    /// Checks one contract clause: panics with R0115 and the clause's
    /// report unless it holds. A `dev` clause runs only in dev builds.
    fn check_clause(&mut self, c: &'p hir::Clause) {
        self.in_dev(c.dev, c.span, |b| {
            b.frames.push(Vec::new());
            let ok = b.operand(&c.cond, Use::Borrow);
            b.push(
                Statement::Contract(ok, Operand::Const(Const::Str(c.report.clone()))),
                c.span,
            );
            b.drop_frame(c.span);
        });
    }

    /// Jumps to `no` unless clause `c` holds (a `dev` clause holds in
    /// release builds, which leave it out).
    fn test_clause(&mut self, c: &'p hir::Clause, no: BlockId) {
        self.in_dev(c.dev, c.span, |b| {
            // Marks the clause's span for the capability check (E0912).
            b.push(Statement::Hold(vec![contract_mark()]), c.span);
            b.frames.push(Vec::new());
            let ok = b.operand(&c.cond, Use::Borrow);
            let (yes, fail) = (b.new_block(c.span), b.new_block(c.span));
            b.set_term(Terminator::If(ok, yes, fail), c.span);
            b.switch_to(fail);
            let mut temps = b.frames.last().cloned().unwrap_or_default();
            temps.reverse();
            for t in temps {
                let ty = b.locals[t.0 as usize].ty.clone();
                if b.needs_drop(&ty) {
                    b.push(
                        Statement::Drop(Place::local(t), ty, DropReason::Temporary),
                        c.span,
                    );
                }
            }
            b.set_term(Terminator::Goto(no), c.span);
            b.switch_to(yes);
            b.drop_frame(c.span);
        });
    }

    /// Runs `f` only in dev builds when `dev` is set.
    fn in_dev(&mut self, dev: bool, span: rain_diagnostics::Span, f: impl FnOnce(&mut Self)) {
        if !dev {
            f(self);
            return;
        }
        let (yes, after) = (self.new_block(span), self.new_block(span));
        self.set_term(
            Terminator::If(Operand::Const(Const::DevBuild), yes, after),
            span,
        );
        self.switch_to(yes);
        f(self);
        self.set_term(Terminator::Goto(after), span);
        self.switch_to(after);
    }

    /// Ends the innermost frame of temporaries, dropping them.
    fn drop_frame(&mut self, span: rain_diagnostics::Span) {
        let temps = self.frames.pop().expect("frame");
        for t in temps.into_iter().rev() {
            let ty = self.locals[t.0 as usize].ty.clone();
            if self.needs_drop(&ty) {
                self.push(
                    Statement::Drop(Place::local(t), ty, DropReason::Temporary),
                    span,
                );
            }
        }
    }

    /// The contract's entry checks: one `expects` group must hold (each
    /// group before the last only tested, the last checked clause by
    /// clause), then the `old(...)` values are kept.
    fn entry_contracts(&mut self, span: rain_diagnostics::Span) {
        let Some(c) = self.contracts else { return };
        if let Some((last, rest)) = c.expects.split_last() {
            let done = self.new_block(span);
            for g in rest {
                let next = self.new_block(span);
                for cl in g {
                    self.test_clause(cl, next);
                }
                self.set_term(Terminator::Goto(done), span);
                self.switch_to(next);
            }
            for cl in last {
                self.check_clause(cl);
            }
            self.set_term(Terminator::Goto(done), span);
            self.switch_to(done);
        }
        for (id, e) in &c.olds {
            self.frames.push(Vec::new());
            let v = self.operand(e, Use::Consume);
            let place = self.local(*id);
            self.push(Statement::Assign(place, Rvalue::Use(v)), e.span);
            self.drop_frame(e.span);
        }
    }

    /// The contract's checks at a return of the value in `r`: each
    /// `ensures` clause (`result` is `r`), then the type's invariant.
    fn exit_contracts(&mut self, r: Local, span: rain_diagnostics::Span) {
        let Some(c) = self.contracts else { return };
        if let Some(res) = c.result {
            self.scopes[0].map[res.0 as usize] = Place::local(r);
        }
        for cl in &c.ensures {
            self.check_clause(cl);
        }
        if let (Some(inv), Some(s)) = (c.invariant, self.scopes[0].self_place.clone()) {
            self.call_invariant(inv, None, s, span);
        }
    }

    /// Calls a type's hidden invariant method on the value at `place`,
    /// with the type's arguments `targs` (`None`: this function's).
    fn call_invariant(
        &mut self,
        inv: hir::FuncId,
        targs: Option<Vec<LTy>>,
        place: Place,
        span: rain_diagnostics::Span,
    ) {
        let hir = self.l.hir;
        let callee = if self.check {
            Callee::Check
        } else {
            let targs = targs.unwrap_or_else(|| {
                let env = &self.scopes[0].env;
                hir.generic_params(inv)
                    .iter()
                    .map(|p| {
                        env.get(p)
                            .cloned()
                            .expect("the type's parameters are known")
                    })
                    .collect()
            });
            Callee::Fn(self.l.instance(inv, targs))
        };
        let nil = hir.prim(hir::Prim::Nil);
        let _ = self.temp_of(Rvalue::Call(callee, vec![Operand::Ref(place)]), nil, span);
    }

    /// The next child's place in this function ([`Function::parent`]).
    fn next_child(&mut self) -> Option<(FnId, u32)> {
        let id = self.self_id?;
        let n = self.children;
        self.children += 1;
        Some((id, n))
    }

    fn new_block(&mut self, span: rain_diagnostics::Span) -> BlockId {
        self.blocks.push(Block {
            stmts: Vec::new(),
            term: Terminator::Unreachable,
            term_span: span,
        });
        BlockId(self.blocks.len() as u32 - 1)
    }

    fn push(&mut self, s: Statement, span: rain_diagnostics::Span) {
        self.blocks[self.cur].stmts.push((s, span));
    }

    fn set_term(&mut self, t: Terminator, span: rain_diagnostics::Span) {
        self.blocks[self.cur].term = t;
        self.blocks[self.cur].term_span = span;
    }

    /// Ends the current block and continues in a fresh (unreachable) one.
    fn terminate(&mut self, t: Terminator, span: rain_diagnostics::Span) {
        self.set_term(t, span);
        let next = self.new_block(span);
        self.cur = next.0 as usize;
    }

    fn switch_to(&mut self, b: BlockId) {
        self.cur = b.0 as usize;
    }

    /// Adds a local, remembering the scope depth it belongs to.
    fn add_local(&mut self, d: LocalDecl) -> Local {
        self.locals.push(d);
        self.regions.push(self.window);
        self.depth.push(self.scopes.len() - 1);
        Local(self.locals.len() as u32 - 1)
    }

    fn temp(&mut self, ty: Ty) -> Local {
        let l = self.add_local(LocalDecl {
            name: None,
            span: None,
            source: None,
            binding: false,
            ty,
            kind: LocalKind::Temp,
        });
        if let Some(f) = self.frames.last_mut() {
            f.push(l);
        }
        l
    }

    /// A checked type in the code being lowered, as MIR.
    fn ty(&mut self, t: hir::Ty) -> Ty {
        let env = std::mem::take(&mut self.scopes[self.lex].env);
        let ty = self.l.ty(t, &env);
        self.scopes[self.lex].env = env;
        ty
    }

    fn lty(&self, t: hir::Ty) -> LTy {
        self.l.lty(t, &self.scopes[self.lex].env)
    }

    /// Whether a local of the body being lowered is bound in a condition.
    fn pattern(&self, id: hir::LocalId) -> bool {
        self.scopes[self.lex]
            .hir_locals
            .get(id.0 as usize)
            .is_some_and(|l| l.pattern)
    }

    /// Whether a local is a borrowed parameter or `self`.
    fn borrowed(&self, l: Local) -> bool {
        matches!(
            self.locals[l.0 as usize].kind,
            LocalKind::Param(ParamKind::Read | ParamKind::Mut)
                | LocalKind::SelfParam(ParamKind::Read | ParamKind::Mut)
        )
    }

    /// Whether a checked type's concrete form has several members: a union,
    /// or an enum.
    fn several(&self, t: hir::Ty) -> bool {
        match self.lty(t) {
            LTy::Union(_) => true,
            LTy::Named(id) => self.l.hir.ty(id).kind == hir::TypeKind::Enum,
            _ => false,
        }
    }

    fn binding(&self, id: hir::LocalId) -> bool {
        self.scopes[self.lex]
            .hir_locals
            .get(id.0 as usize)
            .is_some_and(|l| l.binding)
    }

    /// The place of a local of the body being lowered.
    fn local(&self, id: hir::LocalId) -> Place {
        self.scopes[self.lex].map[id.0 as usize].clone()
    }

    fn place_ty(&self, p: &Place) -> Ty {
        let mut ty = self.locals[p.local.0 as usize].ty.clone();
        for &i in &p.fields {
            ty = self.l.out.field_ty(&ty, i);
        }
        ty
    }

    fn is_copy(&self, ty: &Ty) -> bool {
        self.l.out.is_copy(ty)
    }

    fn needs_drop(&self, ty: &Ty) -> bool {
        self.l.out.needs_drop(ty)
    }

    /// `place = rvalue`, finalizing the old value first if its type needs it.
    fn assign(&mut self, place: Place, rv: Rvalue, span: rain_diagnostics::Span) {
        let ty = self.place_ty(&place);
        if self.needs_drop(&ty) {
            let t = self.temp(ty.clone());
            self.push(Statement::Assign(Place::local(t), rv), span);
            self.push(
                Statement::Drop(place.clone(), ty, DropReason::Overwrite),
                span,
            );
            self.push(
                Statement::Assign(place, Rvalue::Use(Operand::Move(Place::local(t), span))),
                span,
            );
        } else {
            self.push(Statement::Assign(place, rv), span);
        }
    }

    /// A temporary holding an rvalue.
    fn temp_of(&mut self, rv: Rvalue, ty: hir::Ty, span: rain_diagnostics::Span) -> Val {
        let ty = self.ty(ty);
        let t = self.temp(ty);
        self.push(Statement::Assign(Place::local(t), rv), span);
        Val::Place(Place::local(t))
    }

    fn adapt(&self, v: Val, u: Use, span: rain_diagnostics::Span) -> Operand {
        match v {
            Val::Const(c) => Operand::Const(c),
            Val::Place(p) => {
                let ty = self.place_ty(&p);
                match u {
                    Use::Mutate => Operand::RefMut(p),
                    _ if self.is_copy(&ty) => Operand::Copy(p),
                    Use::Consume => Operand::Move(p, span),
                    Use::Borrow => Operand::Ref(p),
                }
            }
        }
    }

    fn operand(&mut self, e: &'p hir::Expr, u: Use) -> Operand {
        // A value borrowed as an interface value is lent, not boxed
        // (SPEC §5): the result points at its place.
        if let HK::Dyn(inner) = &e.kind
            && !matches!(u, Use::Consume)
            && !self.check
        {
            let ity = self.ty(inner.ty);
            self.dyn_check(&ity, e.span);
            let p = self.place_or_temp(inner);
            let vt = self.vtable(inner.ty, e.ty);
            let ty = self.ty(e.ty);
            let t = self.add_local(LocalDecl {
                name: None,
                span: None,
                source: Some(p.clone()),
                binding: false,
                ty,
                kind: LocalKind::Lent,
            });
            let (from, to) = match u {
                Use::Mutate => (Operand::RefMut(p), Operand::RefMut(Place::local(t))),
                _ => (Operand::Ref(p), Operand::Ref(Place::local(t))),
            };
            self.push(
                Statement::Assign(Place::local(t), Rvalue::Dyn(vt, from)),
                e.span,
            );
            return to;
        }
        // A place passed to a borrowing parameter whose type is a union it
        // fits in is lent, not moved (SPEC §5, decided 2026-10-30): the
        // union made for the call points at the place and owns nothing.
        if let HK::Convert(inner) = &e.kind
            && matches!(u, Use::Borrow)
            && let Some(op) = self.lend_convert(inner, e.ty, e.span)
        {
            return op;
        }
        // A `String` constant, or an `Array` of `Clone` values, that's kept
        // is copied with its `clone` (SPEC §3, Q18).
        if let HK::Const(c) = &e.kind
            && matches!(u, Use::Consume)
            && !self.l.hir.consts[c.0 as usize].hidden
            && let Some(clone) = self.l.hir.consts[c.0 as usize].keep_by
        {
            let ltargs: Vec<LTy> = match self.l.hir.head(e.ty) {
                Some((_, targs)) => targs.iter().map(|t| self.lty(*t)).collect(),
                None => Vec::new(),
            };
            self.l.out.copies.insert(value_span(e), None);
            let v = self.call_resolved(clone, ltargs, Some(e), &[], e.ty, e.span);
            return self.adapt(v, Use::Consume, value_span(e));
        }
        // A hidden constant (a regex literal) that's kept is copied.
        if let HK::Const(c) = &e.kind
            && matches!(u, Use::Consume)
            && !self.check
            && let Some(clone) = self.l.hir.consts[c.0 as usize].keep_by
        {
            let v = self.value(e);
            let lent = self.adapt(v, Use::Borrow, value_span(e));
            let f = self.l.instance(clone, Vec::new());
            let ty = self.ty(e.ty);
            let t = self.temp(ty);
            self.push(
                Statement::Assign(Place::local(t), Rvalue::Call(Callee::Fn(f), vec![lent])),
                e.span,
            );
            return Operand::Move(Place::local(t), value_span(e));
        }
        let mut v = self.value(e);
        if matches!(u, Use::Consume) && self.copied_where_kept(e, &v) {
            // `.clone`, as if it had been written (SPEC §1).
            self.l.out.copies.insert(value_span(e), None);
            v = self.owned_copy(v, e.ty, e.span);
        }
        let op = self.adapt(v, u, value_span(e));
        self.check_escape(&op, value_span(e));
        if let Operand::Move(p, span) = &op
            && self.is_stored(e, p)
        {
            self.stored.push(crate::stored::Stored {
                block: self.cur,
                stmt: self.blocks[self.cur].stmts.len(),
                place: p.clone(),
                span: *span,
                window: self.window,
            });
        }
        op
    }

    /// Whether `e`, moved out of place `p`, is a `String` that one of this
    /// code's own variables owns. What a proc captures doesn't come here:
    /// using it again stays E0301.
    fn is_stored(&self, e: &hir::Expr, p: &Place) -> bool {
        let mut at = e;
        while let HK::Field { recv, .. } = &at.kind
            && self.l.hir.is_union(recv.ty)
        {
            at = recv;
        }
        let HK::Local(id) = &at.kind else {
            return false;
        };
        let scope = &self.scopes[self.lex];
        e.ty == self.l.hir.prim(hir::Prim::String)
            && !p.lent
            && match self.locals[p.local.0 as usize].kind {
                LocalKind::Var | LocalKind::Param(ParamKind::Own) => true,
                // An inlined method's `own` parameter holds the argument.
                LocalKind::Temp => scope.params.get(id.0 as usize) == Some(&ParamKind::Own),
                _ => false,
            }
            && scope
                .hir_locals
                .get(id.0 as usize)
                .is_some_and(|l| !l.name.starts_with('%'))
            && self.loan(e).0 == Loan::No
    }

    /// What's been lowered: the function's locals and blocks.
    fn done(self) -> (Vec<LocalDecl>, Vec<Block>) {
        let (mut locals, mut blocks) = (self.locals, self.blocks);
        for span in crate::stored::copies(&mut locals, &mut blocks, &self.stored) {
            self.l.out.copies.insert(span, None);
        }
        (locals, blocks)
    }

    /// Whether `v`, the value of `e` that something is about to keep, is a
    /// `String` that's only lent here, so that a copy is kept instead: an
    /// element, a getter's value, a part of `self` or of a parameter, or a
    /// name for one. Not a borrowed parameter itself (`own` would move it),
    /// a proc's capture, or a value being returned: those stay errors
    /// (SPEC §1). Generic code is judged by its own types, so a
    /// `T` that happens to be `String` isn't copied.
    fn copied_where_kept(&self, e: &hir::Expr, v: &Val) -> bool {
        let Val::Place(p) = v else { return false };
        e.ty == self.l.hir.prim(hir::Prim::String)
            && !self.returns.contains(&std::ptr::from_ref(e))
            && match self.loan(e).0 {
                Loan::Part => true,
                Loan::Param => false,
                Loan::No => p.lent,
            }
    }

    /// How `e` is held where it's read, and whether a name can keep it as a
    /// view: it's lent from something that lives past this expression, so
    /// not from a call's result or through `borrow`.
    fn loan(&self, e: &hir::Expr) -> (Loan, bool) {
        let scope = &self.scopes[self.lex];
        let mut part = false;
        let mut at = e;
        loop {
            let (place, kind) = match &at.kind {
                HK::Local(id) => {
                    let i = id.0 as usize;
                    (scope.map.get(i), scope.params.get(i).copied())
                }
                HK::SelfRef => (scope.self_place.as_ref(), scope.self_kind),
                // A narrowed union is the same value; a field is a part.
                HK::Field { recv, .. } if self.l.abstract_class(recv.ty).is_none() => {
                    part |= !self.l.hir.is_union(recv.ty);
                    at = recv;
                    continue;
                }
                HK::Call { recv: Some(r), .. } if self.lends(at) => {
                    // A getter lends even from what's owned here, if that
                    // outlives the expression.
                    let (l, view) = self.loan(r);
                    let named = matches!(l, Loan::Part | Loan::Param) || self.owned_here(r);
                    return (Loan::Part, named && (view || l == Loan::No));
                }
                _ => return (Loan::No, false),
            };
            let Some(p) = place else {
                return (Loan::No, false);
            };
            let d = &self.locals[p.local.0 as usize];
            let view = !p.fields.contains(&crate::DEREF);
            if self.param_names.contains(&p.local.0) {
                return (if part { Loan::Part } else { Loan::Param }, view);
            }
            if p.lent || d.kind == LocalKind::Lent {
                return (Loan::Part, view);
            }
            let borrowed = match kind {
                Some(k) => k != ParamKind::Own,
                None => self.borrowed(p.local),
            };
            return match (borrowed, part) {
                (false, _) => (Loan::No, false),
                (true, true) => (Loan::Part, view),
                (true, false) => (Loan::Param, view),
            };
        }
    }

    /// Whether `func` is `[]?` of an `Array`, `StaticArray`, `Hash` or
    /// `Deque`, which lends as `[]` does.
    fn is_lookup(&self, func: hir::FuncId) -> bool {
        ["Array", "StaticArray", "Hash", "Deque"]
            .iter()
            .any(|t| self.core_intrinsic(func, t, "[]?"))
    }

    /// Whether `e` is a variable, parameter or `self` of the code being
    /// lowered, or a field of one, that owns its value.
    fn owned_here(&self, e: &hir::Expr) -> bool {
        match &e.kind {
            HK::Local(id) => self.scopes[self.lex]
                .hir_locals
                .get(id.0 as usize)
                .is_some_and(|l| !l.name.starts_with('%')),
            HK::SelfRef => true,
            HK::Field { recv, .. } => {
                self.l.abstract_class(recv.ty).is_none() && self.owned_here(recv)
            }
            _ => false,
        }
    }

    /// Local `id`, at `place`, moved into what captures it: a copy, if it's
    /// a `String` that's only lent (a block's parameter, say), as anywhere
    /// one is kept.
    fn capture(&mut self, id: hir::LocalId, place: Place, span: rain_diagnostics::Span) -> Operand {
        let ty = self.scopes[self.lex].hir_locals[id.0 as usize].ty;
        let lent = place.lent || self.locals[place.local.0 as usize].kind == LocalKind::Lent;
        let mut v = Val::Place(place.clone());
        if lent
            && ty == self.l.hir.prim(hir::Prim::String)
            && !self.param_names.contains(&place.local.0)
        {
            let name = self.scopes[self.lex].hir_locals[id.0 as usize].name.clone();
            self.l.out.copies.insert(span, Some(name));
            v = self.owned_copy(v, ty, span);
        }
        self.adapt(v, Use::Consume, span)
    }

    /// Notes the expressions whose value `e`, a body or a `return`'s value,
    /// returns: they aren't copied to be returned.
    fn returned(&mut self, e: &'p hir::Expr) {
        self.returns.insert(std::ptr::from_ref(e));
        match &e.kind {
            HK::Block(items) => {
                if let Some(x) = items.last() {
                    self.returned(x);
                }
            }
            HK::If { then, els, .. } => {
                self.returned(then);
                if let Some(x) = els {
                    self.returned(x);
                }
            }
            HK::Convert(x) => self.returned(x),
            _ => {}
        }
    }

    /// The view local `id` becomes when it's given `v`, if it does: its
    /// scope allows one ([`views`]) and `v` is a value that's only lent (an
    /// element, a getter's value, another view), a borrowed parameter or a
    /// part of one. Nothing is copied; the checker keeps what it's lent
    /// from unchanged while the name is used (E0313), as for a name bound
    /// in a condition. `None`, adding nothing, leaves `v` to be moved or
    /// copied as any value is.
    fn view(
        &mut self,
        id: hir::LocalId,
        v: &'p hir::Expr,
        span: rain_diagnostics::Span,
    ) -> Option<Place> {
        let i = id.0 as usize;
        if !self.scopes[self.lex].views.get(i).copied().unwrap_or(false) {
            return None;
        }
        let ty = self.ty(v.ty);
        if self.is_copy(&ty) {
            return None;
        }
        if let Some((setup, cond, some, leave)) = or_leave(v)
            && let HK::Assign(tmp, from) = &setup.kind
            && self.scopes[self.lex].views[tmp.0 as usize]
            && self.loan(from).1
        {
            // `u = users[id]? || return nil`: a view of what's there.
            self.statement(setup);
            let c = self.operand(cond, Use::Borrow);
            let (some_b, none_b) = (self.new_block(span), self.new_block(span));
            self.set_term(Terminator::If(c, some_b, none_b), span);
            self.switch_to(none_b);
            self.statement(leave);
            self.set_term(Terminator::Unreachable, span);
            self.switch_to(some_b);
            return self.view_of(id, some, span);
        }
        self.view_of(id, v, span)
    }

    /// [`Self::view`], for a value with no `|| return` after it.
    fn view_of(
        &mut self,
        id: hir::LocalId,
        v: &'p hir::Expr,
        span: rain_diagnostics::Span,
    ) -> Option<Place> {
        let (loan, view) = self.loan(v);
        if loan == Loan::No || !view {
            return None;
        }
        let p = self.lend_name(id, v, span);
        if loan == Loan::Param {
            self.param_names.insert(p.local.0);
        }
        Some(p)
    }

    /// Makes local `id` a view of `v`, which is lent.
    fn lend_name(
        &mut self,
        id: hir::LocalId,
        v: &'p hir::Expr,
        span: rain_diagnostics::Span,
    ) -> Place {
        let i = id.0 as usize;
        let name = self.scopes[self.lex].hir_locals[i].name.clone();
        let name = (!name.starts_with('%')).then_some(name);
        let p = if self.is_index(v) {
            self.index_snapshot(v)
        } else if let Some(p) = self.place_of(v) {
            p
        } else {
            // `[]?`: its value, lent.
            match self.value(v) {
                Val::Place(p) => p,
                Val::Const(_) => unreachable!("a lookup is a place"),
            }
        };
        let p = self.lend_binding(p, name.clone(), span);
        let d = &mut self.locals[p.local.0 as usize];
        if d.span.is_none() {
            // Where the value it names was read, for a fix that copies it.
            d.span = Some(value_span(v));
        }
        d.name = d.name.take().or(name);
        let scope = &mut self.scopes[self.lex];
        let own = std::mem::replace(&mut scope.map[i], p.clone());
        scope.storage.entry(i).or_insert(own);
        p
    }

    /// Whether `e` is a call that lends a part of its receiver: a getter,
    /// `[]` or `[]?`.
    fn lends(&self, e: &hir::Expr) -> bool {
        matches!(&e.kind, HK::Call { func, recv: Some(r), .. }
            if self.is_index(e)
                || self.is_lookup(*func)
                || (matches!(self.l.hir.func(*func).body, FuncBody::Getter(_))
                    && self.l.abstract_class(r.ty).is_none()))
    }

    /// Whether `e` is lent from a call's result (`line.split(" ")[1]?`),
    /// which lives to the end of the statement.
    fn lent_by_call(&self, e: &hir::Expr) -> bool {
        let HK::Call {
            func,
            recv: Some(r),
            ..
        } = &e.kind
        else {
            return false;
        };
        if !self.lends(e) {
            // The call itself: not `borrow`, whose value is held only as
            // long as its guard.
            return !self.core_intrinsic(*func, "Shared", "borrow")
                && !self.core_intrinsic(*func, "Shared", "borrow_mut");
        }
        self.lent_by_call(r)
    }

    /// Pushes `stmt` if the value at `place` (of HIR type `ty`) is one of
    /// the members `errs`; always, if it isn't a union.
    fn when_member(
        &mut self,
        place: Place,
        ty: hir::Ty,
        errs: &[usize],
        stmt: Statement,
        span: rain_diagnostics::Span,
    ) {
        if !self.l.hir.is_union(ty) {
            self.push(stmt, span);
            return;
        }
        let ms: Vec<u32> = errs.iter().filter_map(|&m| self.member(ty, m)).collect();
        let c = self.temp(Ty::Prim(Prim::Bool));
        self.push(
            Statement::Assign(Place::local(c), Rvalue::IsMember(Operand::Ref(place), ms)),
            span,
        );
        let yes = self.new_block(span);
        let join = self.new_block(span);
        self.set_term(
            Terminator::If(Operand::Copy(Place::local(c)), yes, join),
            span,
        );
        self.switch_to(yes);
        self.push(stmt, span);
        self.set_term(Terminator::Goto(join), span);
        self.switch_to(join);
    }

    /// In a spawned fiber's function: fail the scope if the value is an
    /// error.
    fn fail_if_error(
        &mut self,
        place: Place,
        ty: hir::Ty,
        errs: &[usize],
        span: rain_diagnostics::Span,
    ) {
        self.when_member(place, ty, errs, Statement::FiberFail, span);
    }

    /// The body of `scope do |s| ... end` (SPEC §9): starts the scope, runs
    /// the block (an error as its value cancels the fibers), then waits for
    /// the fibers and records the outcome.
    fn scope_block(&mut self, e: &'p hir::Expr, span: rain_diagnostics::Span) -> Val {
        let HK::Scope {
            timeout,
            parallel,
            scope,
            body,
            status,
            failed,
            errs,
        } = &e.kind
        else {
            unreachable!("a scope")
        };
        let t = timeout.as_deref().map(|t| {
            let p = self.place_or_temp(t);
            Operand::Copy(p.field(0))
        });
        let sp = self.local(*scope);
        self.push(Statement::ScopeEnter(sp.clone(), t, *parallel), span);
        let rty = self.ty(body.ty);
        let result = self.temp(rty);
        let v = self.operand(body, Use::Consume);
        self.push(
            Statement::Assign(Place::local(result), Rvalue::Use(v)),
            span,
        );
        if !errs.is_empty() {
            let stmt = Statement::ScopeCancel(Operand::Copy(sp.clone()));
            self.when_member(Place::local(result), body.ty, errs, stmt, span);
        }
        let status = self.local(*status);
        let failed: Vec<Option<Place>> = failed.iter().map(|f| f.map(|l| self.local(l))).collect();
        // A handle left from an earlier run of this code (in a loop).
        for p in failed.iter().flatten() {
            let ty = self.place_ty(p);
            self.push(Statement::Drop(p.clone(), ty, DropReason::Overwrite), span);
        }
        self.push(
            Statement::ScopeLeave {
                scope: Operand::Copy(sp),
                status,
                failed,
            },
            span,
        );
        Val::Place(Place::local(result))
    }

    /// `s.spawn(args) { ... }`: the fiber's captures are lent to it (copied,
    /// for copy types) until the scope ends; `args` move in.
    fn spawn_value(&mut self, e: &'p hir::Expr, span: rain_diagnostics::Span) -> Val {
        let HK::Spawn {
            scope,
            parallel,
            site,
            args,
            captures,
            ..
        } = &e.kind
        else {
            unreachable!("a spawn")
        };
        // A parallel fiber's value moves to the thread that waits for it.
        if *parallel && let Ty::Fiber(v) = self.ty(e.ty) {
            self.thread_check(
                true,
                &v,
                "a parallel scope's fiber can't return this",
                "its value moves to the thread that waits for it; return what it holds instead, or use a plain `scope`",
                span,
            );
        }
        let hir_locals = self.scopes[self.lex].hir_locals;
        let mut ops = Vec::new();
        for c in captures {
            let place = self.local(*c);
            let ty = self.place_ty(&place);
            let name = hir_locals[c.0 as usize].name.clone();
            self.thread_check(
                false,
                &ty,
                &format!("fibers can't share `{name}`"),
                "read it before the scope, or give the fibers what it holds instead",
                span,
            );
            ops.push(self.adapt(Val::Place(place), Use::Borrow, span));
        }
        // What moves into the fiber lives as long as its scope: allocated
        // there, and nothing from an arena block inside the scope (E0701).
        let region = self.region_of(&self.local(*scope));
        self.at_region(region, span, |b| {
            for a in args {
                let ty = b.ty(a.ty);
                b.thread_check(
                    true,
                    &ty,
                    "can't move this into a fiber",
                    "make it inside the fiber instead",
                    a.span,
                );
                ops.push(b.operand(a, Use::Consume));
            }
        });
        let _ = hir_locals;
        let id = self.queue_fiber_fn(e, span);
        let s = Operand::Copy(self.local(*scope));
        self.temp_of(Rvalue::Spawn(s, id, ops, *site as u32), e.ty, span)
    }

    /// An interface value may end up on any thread: what goes in must be
    /// `Send` (E0705).
    fn dyn_check(&mut self, ty: &Ty, span: rain_diagnostics::Span) {
        let name = self.l.out.ty_name(ty);
        self.thread_check(
            true,
            ty,
            &format!("{name} can't become an interface value"),
            "interface values may go to any thread; keep this value concrete",
            span,
        );
    }

    /// E0705 (`send`) or E0706 unless values of `ty` may move to (or be
    /// read from) another thread; `what` starts the message.
    fn thread_check(
        &mut self,
        send: bool,
        ty: &Ty,
        what: &str,
        help: &str,
        span: rain_diagnostics::Span,
    ) {
        if self.check {
            return;
        }
        let p = &self.l.out;
        let Some(inner) = (if send { p.not_send(ty) } else { p.not_sync(ty) }) else {
            return;
        };
        let (code, trait_name) = if send {
            (&rain_diagnostics::codes::E0705, "Send")
        } else {
            (&rain_diagnostics::codes::E0706, "Sync")
        };
        let outer = p.ty_name(ty);
        let why = if outer == inner {
            format!("{outer} isn't {trait_name}")
        } else {
            format!("{outer} isn't {trait_name}: it holds {inner}")
        };
        let d = rain_diagnostics::Diagnostic::new(code, format!("{what}: {why}"))
            .at(span)
            .help(format!("{help} (SPEC §9)"));
        self.l.found += 1;
        let out = &mut self.l.out.diags;
        if !out
            .iter()
            .any(|x| x.span == d.span && x.code.id == d.code.id)
        {
            out.push(d);
        }
    }

    /// Queues a spawned or detached block's body to be lowered as a
    /// function; its id.
    fn queue_fiber_fn(&mut self, e: &'p hir::Expr, span: rain_diagnostics::Span) -> FnId {
        let id = FnId(self.l.funcs.len() as u32);
        self.l.funcs.push(None);
        let drop = self
            .l
            .hir
            .drop_files
            .iter()
            .position(|fs| fs.contains(&span.file))
            .unwrap_or(0);
        let parent = self.next_child();
        let origin = self.l.current;
        self.l.child_origins.insert(id.0, origin);
        self.l.spawn_jobs.insert(
            id.0,
            SpawnJob {
                expr: e,
                hir_locals: self.scopes[self.lex].hir_locals,
                env: self.scopes[self.lex].env.clone(),
                drop,
                parent,
            },
        );
        self.l.queue.push_back(Job {
            func: hir::FuncId(0),
            targs: Vec::new(),
            id,
            check_only: self.check,
        });
        id
    }

    /// `arena do ... end` / `a.use do ... end`: the body's values are made
    /// in an arena, except its last value, kept beyond it; the body's own
    /// variables are dropped when it ends, before the arena goes.
    fn arena_block(
        &mut self,
        arena: Option<&'p hir::Expr>,
        body: &'p hir::Expr,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let outer = self.window;
        let a = arena.map(|x| self.operand(x, Use::Borrow));
        let rty = self.ty(ty);
        let result = self.temp(rty);
        self.push(Statement::ArenaEnter(a), span);
        self.arena_depth += 1;
        let depth = self.arena_depth;
        self.window = depth;
        let (last, rest): (Option<&'p hir::Expr>, &'p [hir::Expr]) = match &body.kind {
            HK::Block(stmts) => match stmts.split_last() {
                Some((l, r)) => (Some(l), r),
                None => (None, &[]),
            },
            _ => (Some(body), &[]),
        };
        for s in rest {
            self.statement(s);
        }
        if let Some(l) = last {
            self.frames.push(Vec::new());
            let op = self.at_region(outer, span, |b| b.operand(l, Use::Consume));
            self.push(
                Statement::Assign(Place::local(result), Rvalue::Use(op)),
                span,
            );
            let temps = self.frames.pop().expect("frame");
            for t in temps.into_iter().rev() {
                let tty = self.locals[t.0 as usize].ty.clone();
                if self.needs_drop(&tty) {
                    self.push(
                        Statement::Drop(Place::local(t), tty, DropReason::Temporary),
                        span,
                    );
                }
            }
        }
        for i in (0..self.locals.len()).rev() {
            let d = &self.locals[i];
            if self.regions[i] == depth
                && i != result.0 as usize
                && matches!(d.kind, LocalKind::Var | LocalKind::Temp)
                && self.needs_drop(&d.ty)
            {
                let t = d.ty.clone();
                self.push(
                    Statement::Drop(Place::local(Local(i as u32)), t, DropReason::Arena),
                    span,
                );
            }
        }
        self.push(Statement::ArenaLeave, span);
        self.arena_depth -= 1;
        self.window = outer;
        Val::Place(Place::local(result))
    }

    /// A move of a value that lives in a deeper arena than where it's
    /// going would outlive its arena (E0701).
    fn check_escape(&mut self, op: &Operand, span: rain_diagnostics::Span) {
        let Operand::Move(p, _) = op else { return };
        // Moving a lent value is its own error (E0306).
        if p.lent || self.locals[p.local.0 as usize].kind == LocalKind::Lent {
            return;
        }
        let r = self.regions[p.local.0 as usize];
        if r <= self.window || self.check {
            return;
        }
        let what = match &self.locals[p.local.0 as usize].name {
            Some(n) => format!("`{n}`"),
            None => "this value".into(),
        };
        self.l.found += 1;
        self.l.out.diags.push(
            rain_diagnostics::Diagnostic::new(
                &rain_diagnostics::codes::E0701,
                format!("{what} was allocated in an arena block and would outlive it"),
            )
            .at(span)
            .label("moved out of the arena here")
            .fix(
                "keep a copy instead",
                rain_diagnostics::Span::at(span.file, span.end as usize),
                ".clone",
                rain_diagnostics::Applicability::Suggestion,
            ),
        );
    }

    /// Lowers `f` allocating at arena depth `region` (when that's shallower
    /// than now): for a value kept beyond the inner arena blocks.
    fn at_region<T>(
        &mut self,
        region: u32,
        span: rain_diagnostics::Span,
        f: impl FnOnce(&mut Self) -> T,
    ) -> T {
        if region >= self.window {
            return f(self);
        }
        let saved = self.window;
        self.window = region;
        self.push(Statement::AllocAt(region), span);
        let out = f(self);
        self.push(Statement::AllocAt(saved), span);
        self.window = saved;
        out
    }

    /// The arena depth of the value at the root of a place. The value a
    /// `Shared` handle points at may live outside every arena block of this
    /// function whatever the handle's own depth (`h = outer.share` inside
    /// one), so what's stored through a handle is made at the function's
    /// own level, depth 0.
    fn region_of(&self, p: &Place) -> u32 {
        if p.fields.contains(&DEREF) {
            return 0;
        }
        self.regions.get(p.local.0 as usize).copied().unwrap_or(0)
    }

    /// The arena depth of a `mut` argument's root, worked out without
    /// lowering it; 0 (the function's own level, which outlives its arena
    /// blocks) when it isn't a variable, `self` or a part of one.
    fn arg_region(&self, e: &hir::Expr) -> u32 {
        match &e.kind {
            HK::Local(id) => self.region_of(&self.local(*id)),
            HK::SelfRef => self.scopes[self.lex]
                .self_place
                .as_ref()
                .map_or(0, |p| self.region_of(p)),
            HK::Field { recv, .. } => self.arg_region(recv),
            HK::Call {
                func,
                recv: Some(r),
                ..
            } if matches!(self.l.hir.func(*func).body, FuncBody::Getter(_))
                || self.is_index_fn(*func) =>
            {
                self.arg_region(r)
            }
            _ => 0,
        }
    }

    /// A proc value: its captures moved into an environment struct, boxed
    /// with a vtable whose one method is the proc's body.
    fn proc_value(
        &mut self,
        e: &'p hir::Expr,
        captures: &[hir::LocalId],
        span: rain_diagnostics::Span,
    ) -> Val {
        let hir_locals = self.scopes[self.lex].hir_locals;
        // Kept by a chain used up in its expression: it borrows (SPEC §8).
        let borrows = self.borrowing.contains(&(e as *const hir::Expr));
        let mut fields = Vec::new();
        let mut ops = Vec::new();
        for c in captures {
            let place = self.local(*c);
            let ty = self.ty(hir_locals[c.0 as usize].ty);
            let name = hir_locals[c.0 as usize].name.clone();
            self.thread_check(
                true,
                &ty,
                &format!("a proc can't capture `{name}`"),
                "procs may run on any thread; make it inside the proc instead",
                span,
            );
            fields.push((hir_locals[c.0 as usize].name.clone(), ty.clone()));
            // A value changed where it is (an `Atomic`, a `Lock`) can't be
            // lent as a copy: such a capture moves, as a kept block's does.
            let op = if borrows && !self.is_copy(&ty) && !self.l.out.changed_in_place(&ty) {
                // A lent copy, kept unchanged until the chain is used up.
                self.chain_lend(&place, span);
                Operand::Ref(place)
            } else {
                self.capture(*c, place, span)
            };
            ops.push(op);
        }
        let id = FnId(self.l.funcs.len() as u32);
        self.l.funcs.push(None);
        let is_copy = false;
        // A borrowing proc's environment holds lent copies: nothing to drop.
        let needs_drop = !borrows && fields.iter().any(|(_, t)| self.l.out.needs_drop(t));
        let env_struct = self.l.out.structs.len() as u32;
        if let hir::ExprKind::Proc {
            kept_by, copy_fix, ..
        } = &e.kind
        {
            self.l.out.proc_notes.push(ProcNote {
                span,
                env_struct,
                kept_by: kept_by.as_deref().cloned(),
                copy_fix: copy_fix.as_deref().cloned(),
            });
        }
        self.l.out.structs.push(StructDef {
            name: format!("proc{} env", id.0),
            fields,
            is_copy,
            finalize: None,
            needs_drop,
            heap: false,
        });
        let drop = self
            .l
            .hir
            .drop_files
            .iter()
            .position(|fs| fs.contains(&span.file))
            .unwrap_or(0);
        let parent = self.next_child();
        let origin = self.l.current;
        self.l.child_origins.insert(id.0, origin);
        self.l.proc_jobs.insert(
            id.0,
            ProcJob {
                expr: e,
                hir_locals,
                env: self.scopes[self.lex].env.clone(),
                env_struct,
                drop,
                parent,
            },
        );
        self.l.queue.push_back(Job {
            func: hir::FuncId(0),
            targs: Vec::new(),
            id,
            check_only: self.check,
        });
        let Ty::Dyn(d) = self.ty(e.ty) else {
            unreachable!("a proc is an interface value")
        };
        let vt = self.l.out.vtables.len() as u32;
        self.l.out.vtables.push(VTable {
            dyn_: d,
            ty: Ty::Struct(env_struct),
            methods: vec![id],
        });
        let env_val = self.temp(Ty::Struct(env_struct));
        self.push(
            Statement::Assign(Place::local(env_val), Rvalue::Struct(env_struct, ops)),
            span,
        );
        let env_op = Operand::Move(Place::local(env_val), span);
        self.temp_of(Rvalue::Dyn(vt, env_op), e.ty, span)
    }

    /// Subclass `index` of the abstract class `recv` is (flow typing proved
    /// it): a lent copy of the object pointer inside, read-only.
    fn inner(
        &mut self,
        recv: &'p hir::Expr,
        index: usize,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let _ = index;
        let base = self.place_or_temp(recv);
        let rty = self.ty(ty);
        let t = self.add_local(LocalDecl {
            name: None,
            span: None,
            source: Some(base.clone()),
            binding: false,
            ty: rty,
            kind: LocalKind::Lent,
        });
        self.push(
            Statement::Assign(Place::local(t), Rvalue::Inner(Operand::Ref(base))),
            span,
        );
        let mut p = Place::local(t);
        p.lent = true;
        Val::Place(p)
    }

    /// The vtable slot `func` has when called on its `Self`, if `Self` is an
    /// abstract class (or interface) value that dispatches it.
    fn dyn_slot(&mut self, func: hir::FuncId, ltargs: &[LTy]) -> Option<(u32, u32)> {
        let hir = self.l.hir;
        let Owner::Instance(owner) = hir.func(func).owner else {
            return None;
        };
        let s = hir.ty(owner).self_param?;
        let pos = hir.generic_params(func).iter().position(|p| *p == s)?;
        let st = ltargs.get(pos)?.clone();
        if !self.l.is_dyn(&st) {
            return None;
        }
        let Ty::Dyn(d) = self.l.mir_ty(&st) else {
            return None;
        };
        let slot = self.l.dyn_slots[d as usize]
            .iter()
            .position(|g| *g == func)?;
        Some((d, slot as u32))
    }

    /// The vtable slot of `func` for a receiver of checked type `recv`, if
    /// that's an abstract class value.
    fn dyn_slot_on(&mut self, func: hir::FuncId, recv: hir::Ty) -> Option<(u32, u32)> {
        self.l.abstract_class(recv)?;
        let lt = self.lty(recv);
        let Ty::Dyn(d) = self.l.mir_ty(&lt) else {
            return None;
        };
        let slot = self.l.dyn_slots[d as usize]
            .iter()
            .position(|g| *g == func)?;
        Some((d, slot as u32))
    }

    /// The MIR index of the implementation of interface type `iface` by
    /// type `ty`, adding it (and instances of its methods) on first use.
    fn vtable(&mut self, ty: hir::Ty, iface: hir::Ty) -> u32 {
        let lt = self.lty(ty);
        let li = self.lty(iface);
        let Ty::Dyn(d) = self.l.mir_ty(&li) else {
            unreachable!("not an interface: {li:?}")
        };
        if let Some(&v) = self.l.vtables.get(&(lt.clone(), d)) {
            return v;
        }
        let idx = self.l.out.vtables.len() as u32;
        self.l.vtables.insert((lt.clone(), d), idx);
        let concrete = self.l.mir_ty(&lt);
        self.l.out.vtables.push(VTable {
            dyn_: d,
            ty: concrete,
            methods: Vec::new(),
        });
        let mut methods = Vec::new();
        for f in self.l.dyn_slots[d as usize].clone() {
            let def = self.l.hir.func(f);
            let (name, arity) = (def.name.clone(), def.params.len());
            let (g, targs) = match self.dispatch(&lt, &name, arity, f) {
                Some(x) => x,
                // An abstract class's method the type doesn't override, or
                // an interface's default it doesn't replace: that one,
                // compiled for this type (its `Self`).
                None => {
                    let mut targs = vec![lt.clone()];
                    if let LTy::App(_, a) = &li {
                        targs.extend(a.iter().cloned());
                    }
                    (f, targs)
                }
            };
            methods.push(self.l.instance(g, targs));
        }
        self.l.out.vtables[idx as usize].methods = methods;
        idx
    }

    /// The place an expression denotes, if it is one (variables, `self`,
    /// fields, and fields lent by getters).
    fn place_of(&mut self, e: &'p hir::Expr) -> Option<Place> {
        match &e.kind {
            HK::Local(id) => Some(self.local(*id)),
            HK::SelfRef => self.scopes[self.lex].self_place.clone(),
            HK::Field { recv, .. } if self.l.abstract_class(recv.ty).is_some() => None,
            HK::Field { recv, index } => {
                let base = self.place_of(recv)?;
                Some(self.field_place(base, recv.ty, *index))
            }
            HK::Call {
                func,
                recv: Some(r),
                args,
                ..
            } => match self.l.hir.func(*func).body {
                // Through an abstract class's value: its type's getter.
                FuncBody::Getter(_) if self.l.abstract_class(r.ty).is_some() => None,
                FuncBody::Intrinsic
                    if matches!(
                        self.l.hir.func(*func).name.as_str(),
                        "borrow" | "borrow_mut"
                    ) && matches!(self.l.hir.func(*func).owner, Owner::Instance(t)
                            if self.l.hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Shared)) =>
                {
                    let w = self.l.hir.func(*func).name == "borrow_mut";
                    Some(self.shared_borrow(r, w, e.span))
                }
                FuncBody::Getter(i) => {
                    let base = self.place_or_temp(r);
                    let mut p = base.field(i as u32);
                    p.lent = true;
                    p.writable = self.is_property(*func, i);
                    Some(p)
                }
                _ if self.is_index_fn(*func) => {
                    Some(self.index_place(r, args[0].as_ref().expect("index"), e.span))
                }
                // `h[k]` and `d[i]` used in place within a statement, lent
                // for writing as `Array#[]` is (SPEC §4, Q16).
                FuncBody::Intrinsic if self.core_intrinsic(*func, "Hash", "[]") => {
                    let HK::Call { targs, .. } = &e.kind else {
                        unreachable!("a call")
                    };
                    let ltargs: Vec<LTy> = targs.iter().map(|t| self.lty(*t)).collect();
                    let f = self.l.hir.func(*func);
                    Some(self.hash_place(f, r, args, ltargs, e.span))
                }
                FuncBody::Intrinsic if self.core_intrinsic(*func, "Deque", "[]") => {
                    let HK::Call { targs, .. } = &e.kind else {
                        unreachable!("a call")
                    };
                    let ltargs: Vec<LTy> = targs.iter().map(|t| self.lty(*t)).collect();
                    let f = self.l.hir.func(*func);
                    self.deque_place(f, r, args, ltargs, e.ty, e.span)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether `func` is the core library's `name` method of type `ty`.
    fn core_intrinsic(&self, func: hir::FuncId, ty: &str, name: &str) -> bool {
        let hir = self.l.hir;
        let f = hir.func(func);
        f.name == name
            && matches!(f.owner, Owner::Instance(t)
                if hir.ty(t).name == ty && Some(hir.ty(t).drop) == hir.core_drop)
    }

    /// Field `index` of a place of checked type `ty`: a struct field, or a
    /// union member (remapped to the concrete union's order).
    fn field_place(&mut self, base: Place, ty: hir::Ty, index: usize) -> Place {
        if self.l.hir.is_union(ty) {
            match self.member(ty, index) {
                Some(i) => {
                    // A narrowed read of a place lent to an inlined method:
                    // it mustn't have changed since the call began.
                    let held: Vec<(Operand, rain_diagnostics::Span)> = self
                        .inline_lent
                        .iter()
                        .filter(|(_, src, _)| src.overlaps(&base))
                        .map(|(a, _, sp)| (Operand::Ref(Place::local(*a)), *sp))
                        .collect();
                    if let Some((_, sp)) = held.first() {
                        let sp = *sp;
                        let ops = held.into_iter().map(|(o, _)| o).collect();
                        self.push(Statement::Hold(ops), sp);
                    }
                    base.field(i)
                }
                None => base,
            }
        } else {
            base.field(index as u32)
        }
    }

    /// Whether `func` is `Array#[]` or `StaticArray#[]`.
    fn is_index_fn(&self, func: hir::FuncId) -> bool {
        let f = self.l.hir.func(func);
        f.name == "[]"
            && matches!(f.body, FuncBody::Intrinsic)
            && matches!(f.owner, Owner::Instance(t)
                if matches!(self.l.hir.ty(t).kind,
                    hir::TypeKind::Primitive(hir::Prim::Array | hir::Prim::StaticArray)))
    }

    /// Whether an expression is `array[i]`, or `h[k]` or `d[i]` (whose
    /// value is a place too, SPEC §4).
    fn is_index(&self, e: &hir::Expr) -> bool {
        matches!(&e.kind, HK::Call { func, .. } if self.is_index_fn(*func)
            || self.core_intrinsic(*func, "Hash", "[]")
            || self.core_intrinsic(*func, "Deque", "[]"))
    }

    /// `array[i]` used in place within a statement: the element itself,
    /// bounds-checked, lent for reading and (if the array may change) for
    /// writing, like Rust's `IndexMut` (SPEC §4).
    fn index_place(
        &mut self,
        recv: &'p hir::Expr,
        index: &'p hir::Expr,
        span: rain_diagnostics::Span,
    ) -> Place {
        let base = self.place_or_temp(recv);
        let iop = self.operand(index, Use::Borrow);
        let il = self.temp(Ty::Prim(Prim::Int64));
        self.push(
            Statement::Assign(Place::local(il), Rvalue::Use(iop)),
            index.span,
        );
        self.push(
            Statement::CheckIndex(Operand::Ref(base.clone()), Operand::Copy(Place::local(il))),
            span,
        );
        let mut p = base.index(il);
        p.writable = !base.lent || base.writable;
        p.lent = true;
        p
    }

    /// `array[i]` whose value outlives the statement (passed to a block,
    /// bound in a condition): a lent snapshot that remembers its array, so
    /// the array can't change while it's used (E0313).
    fn index_snapshot(&mut self, e: &'p hir::Expr) -> Place {
        let HK::Call {
            func,
            recv: Some(r),
            args,
            targs,
            ..
        } = &e.kind
        else {
            unreachable!("not an index")
        };
        let f = self.l.hir.func(*func);
        let v = if self.is_index_fn(*func) {
            self.array_op(f, r, args, e.ty, e.span)
        } else {
            let ltargs: Vec<LTy> = targs.iter().map(|t| self.lty(*t)).collect();
            if self.core_intrinsic(*func, "Hash", "[]") {
                self.hash_index(f, r, args, ltargs, e.ty, e.span)
            } else {
                self.deque_op(f, r, args, ltargs, e.ty, e.span)
            }
        };
        match v {
            Val::Place(p) => p,
            Val::Const(_) => unreachable!("an element is a place"),
        }
    }

    /// A name bound by a `case` pattern or a condition to a lent part of a
    /// value (SPEC §4, §6): a read-only snapshot of that place. A copy type
    /// is copied; anything else is a `Lent` local whose source is the place,
    /// so the place can't change while the name is still used (E0313).
    /// Before, the name was the place itself, so reassigning the matched
    /// value left it reading whatever replaced it (security review
    /// 2026-10-30). An element or constant that is already lent stays as it
    /// is: it has its own source, or can't change.
    fn lend_binding(
        &mut self,
        p: Place,
        name: Option<String>,
        span: rain_diagnostics::Span,
    ) -> Place {
        if self.locals[p.local.0 as usize].kind == LocalKind::Lent {
            let mut p = p;
            p.lent = true;
            p.writable = false;
            return p;
        }
        let ty = self.place_ty(&p);
        let t = if self.is_copy(&ty) {
            let t = self.temp(ty);
            self.push(
                Statement::Assign(Place::local(t), Rvalue::Use(Operand::Copy(p))),
                span,
            );
            t
        } else {
            let mut src = p.clone();
            src.lent = false;
            src.writable = false;
            // Marks the source as a binding's, for messages.
            src.pattern = true;
            let t = self.add_local(LocalDecl {
                binding: name.is_some(),
                name,
                span: None,
                source: Some(src),
                ty,
                kind: LocalKind::Lent,
            });
            self.push(
                Statement::Assign(Place::local(t), Rvalue::Use(Operand::Ref(p))),
                span,
            );
            t
        };
        let mut out = Place::local(t);
        out.lent = true;
        out.writable = false;
        out
    }

    /// Whether a getter's field is a `property`, so lending it for writing is allowed.
    fn is_property(&self, getter: hir::FuncId, field: usize) -> bool {
        match self.l.hir.func(getter).owner {
            Owner::Instance(t) => {
                self.l.hir.ty(t).fields[field].accessor
                    == Some(rain_syntax::ast::AccessorKind::Property)
            }
            _ => false,
        }
    }

    /// Whether `e` is a variable or `self` that holds a lent value.
    fn only_lent(&mut self, e: &'p hir::Expr) -> bool {
        matches!(e.kind, HK::Local(_) | HK::SelfRef)
            && self.place_of(e).is_some_and(|p| {
                p.lent
                    || self.borrowed(p.local)
                    || self.locals[p.local.0 as usize].kind == LocalKind::Lent
            })
    }

    fn place_or_temp(&mut self, e: &'p hir::Expr) -> Place {
        if let Some(p) = self.place_of(e) {
            return p;
        }
        // A lent value narrowed to a type parameter that stands for a union
        // (`x` in `if x = xs[i]?`): lent on, as to a union parameter.
        if let HK::Convert(inner) = &e.kind
            && self.only_lent(inner)
            && let Some(Operand::Ref(p)) = self.lend_convert(inner, e.ty, e.span)
        {
            return p;
        }
        match self.value(e) {
            Val::Place(p) => p,
            Val::Const(c) => {
                let ty = self.ty(e.ty);
                let t = self.temp(ty);
                self.push(
                    Statement::Assign(Place::local(t), Rvalue::Use(Operand::Const(c))),
                    e.span,
                );
                Place::local(t)
            }
        }
    }

    /// A condition's value, its temporaries dropped before the branches
    /// (or the loop body) run: a `Shared` borrow in `if s.borrow.ready?`
    /// ends there, as does one per `while` iteration. A temporary that a
    /// binding is lent from is kept instead (SPEC §4, Q23a) and returned:
    /// the caller drops it at the end of the statement.
    fn condition(&mut self, cond: &'p hir::Expr) -> (Operand, Vec<Local>) {
        let (roots, outer) = self.start_condition();
        let c = self.operand(cond, Use::Borrow);
        let (dropped, kept) = self.end_condition(roots, outer);
        if dropped.is_empty() {
            return (c, kept);
        }
        let b = self.temp(Ty::Prim(Prim::Bool));
        self.push(
            Statement::Assign(Place::local(b), Rvalue::Use(c)),
            cond.span,
        );
        for t in dropped.into_iter().rev() {
            let ty = self.locals[t.0 as usize].ty.clone();
            self.push(
                Statement::Drop(Place::local(t), ty, DropReason::Temporary),
                cond.span,
            );
        }
        (Operand::Copy(Place::local(b)), kept)
    }

    /// Starts a condition's frame: where its binding roots start, and the
    /// enclosing condition's frame, to restore.
    fn start_condition(&mut self) -> (usize, Option<usize>) {
        self.frames.push(Vec::new());
        let outer = self.cond_frame.replace(self.frames.len() - 1);
        (self.binding_roots.len(), outer)
    }

    /// Ends a condition's frame: its temporaries that need dropping, apart
    /// from those a binding is lent from (kept to the end of the
    /// statement); the rest go to the enclosing frame when none need
    /// dropping, as before.
    fn end_condition(&mut self, roots: usize, outer: Option<usize>) -> (Vec<Local>, Vec<Local>) {
        self.cond_frame = outer;
        let temps = self.frames.pop().expect("frame");
        let bound: Vec<Local> = self.binding_roots.split_off(roots);
        let mut dropped = Vec::new();
        let mut kept = Vec::new();
        for &t in &temps {
            if !self.needs_drop(&self.locals[t.0 as usize].ty) {
                continue;
            }
            if bound.contains(&t) {
                kept.push(t);
            } else {
                dropped.push(t);
            }
        }
        if dropped.is_empty()
            && let Some(f) = self.frames.last_mut()
        {
            f.extend(temps.into_iter().filter(|t| !kept.contains(t)));
        }
        (dropped, kept)
    }

    /// Drops temporaries kept by conditions (SPEC §4, Q23a), last first.
    fn drop_kept(&mut self, kept: &[Local], span: rain_diagnostics::Span) {
        for &t in kept.iter().rev() {
            let ty = self.locals[t.0 as usize].ty.clone();
            self.push(
                Statement::Drop(Place::local(t), ty, DropReason::Temporary),
                span,
            );
        }
    }

    /// The temporary a binding's place is lent from, following lent
    /// locals to their sources, if it's one.
    fn lent_root(&self, p: &Place) -> Option<Local> {
        let mut l = p.local;
        let mut steps = 0;
        while self.locals[l.0 as usize].kind == LocalKind::Lent && steps < self.locals.len() {
            l = self.locals[l.0 as usize].source.as_ref()?.local;
            steps += 1;
        }
        (self.locals[l.0 as usize].kind == LocalKind::Temp).then_some(l)
    }

    /// Branches on a condition with `&&` or `||` in it (through `!`):
    /// each operand jumps on its own, so a name bound in one has a value
    /// wherever the operands after it run, and in the branch taken when
    /// the whole `&&` is true (SPEC §4). The condition's temporaries are
    /// dropped on both edges, before `yes` or `no` runs, except those a
    /// binding is lent from, which are returned for the caller to drop at
    /// the end of the statement (SPEC §4, Q23a). Returns `None`, adding
    /// nothing, for any other condition.
    fn condition_jumps(
        &mut self,
        cond: &'p hir::Expr,
        yes: BlockId,
        no: BlockId,
        span: rain_diagnostics::Span,
    ) -> Option<Vec<Local>> {
        if !short_circuits(cond) {
            return None;
        }
        let (roots, outer) = self.start_condition();
        let y = self.new_block(span);
        let n = self.new_block(span);
        self.jump_on(cond, y, n);
        let (dropped, kept) = self.end_condition(roots, outer);
        for (edge, to) in [(y, yes), (n, no)] {
            self.switch_to(edge);
            for &t in dropped.iter().rev() {
                let ty = self.locals[t.0 as usize].ty.clone();
                self.push(
                    Statement::Drop(Place::local(t), ty, DropReason::Temporary),
                    cond.span,
                );
            }
            self.set_term(Terminator::Goto(to), span);
        }
        Some(kept)
    }

    /// Jumps to `yes` when `e` is true and to `no` when it's false,
    /// short-circuiting `&&` and `||` (see [`Self::condition_jumps`]).
    fn jump_on(&mut self, e: &'p hir::Expr, yes: BlockId, no: BlockId) {
        match &e.kind {
            HK::And(a, b) => {
                let mid = self.new_block(e.span);
                self.jump_on(a, mid, no);
                self.switch_to(mid);
                self.jump_on(b, yes, no);
            }
            HK::Or(a, b) => {
                let mid = self.new_block(e.span);
                self.jump_on(a, yes, mid);
                self.switch_to(mid);
                self.jump_on(b, yes, no);
            }
            HK::Not(x) => self.jump_on(x, no, yes),
            HK::Block(stmts) if stmts.len() > 1 && e.ty == stmts[stmts.len() - 1].ty => {
                let (last, rest) = stmts.split_last().expect("non-empty");
                for s in rest {
                    self.statement(s);
                }
                self.jump_on(last, yes, no);
            }
            _ => {
                let c = self.operand(e, Use::Borrow);
                self.set_term(Terminator::If(c, yes, no), e.span);
            }
        }
    }

    fn statement(&mut self, e: &'p hir::Expr) {
        self.frames.push(Vec::new());
        let _ = self.value(e);
        let mut temps = self.frames.pop().expect("frame");
        // A binding in a condition (`if p = r.query["path"]?`, lowered as
        // a statement of the condition) is lent from a temporary: the
        // condition keeps it (SPEC §4, Q23a).
        if self.cond_frame == Some(self.frames.len().wrapping_sub(1)) {
            let (kept, rest): (Vec<Local>, Vec<Local>) = temps
                .into_iter()
                .partition(|t| self.binding_roots.contains(t));
            if let Some(f) = self.frames.last_mut() {
                f.extend(kept);
            }
            temps = rest;
        }
        for t in temps.into_iter().rev() {
            let ty = self.locals[t.0 as usize].ty.clone();
            if self.needs_drop(&ty) {
                self.push(
                    Statement::Drop(Place::local(t), ty, DropReason::Temporary),
                    e.span,
                );
            }
        }
    }

    /// Returns `value`: finalizes every owned local that still holds a
    /// value, in reverse order of declaration, then returns.
    fn ret(&mut self, value: Operand, span: rain_diagnostics::Span) {
        self.hand_back(self.lex + 1, span);
        // In an inlined method: the call's result, then after the call.
        if let Some((res, after)) = self.scopes[self.lex].ret {
            self.push(
                Statement::Assign(Place::local(res), Rvalue::Use(value)),
                span,
            );
            self.drop_from(self.lex, DropReason::Exit, span);
            self.terminate(Terminator::Goto(after), span);
            return;
        }
        let ty = match &value {
            Operand::Const(Const::Int(_, p)) => Ty::Prim(*p),
            Operand::Const(Const::Float(_, p)) => Ty::Prim(*p),
            Operand::Const(Const::Bool(_)) => Ty::Prim(Prim::Bool),
            Operand::Const(Const::Char(_)) => Ty::Prim(Prim::Char),
            Operand::Const(Const::Str(_)) => Ty::Prim(Prim::String),
            Operand::Const(Const::Nil) => Ty::Prim(Prim::Nil),
            other => self.place_ty(other.place().expect("place operand")),
        };
        let r = self.add_local(LocalDecl {
            name: None,
            span: None,
            source: None,
            binding: false,
            ty,
            kind: LocalKind::Return,
        });
        self.push(Statement::Assign(Place::local(r), Rvalue::Use(value)), span);
        self.exit_contracts(r, span);
        for i in (0..self.locals.len()).rev() {
            let d = &self.locals[i];
            let owned = matches!(
                d.kind,
                LocalKind::Var
                    | LocalKind::Temp
                    | LocalKind::Param(ParamKind::Own)
                    | LocalKind::SelfParam(ParamKind::Own)
            );
            if !owned {
                continue;
            }
            let ty = d.ty.clone();
            if self.needs_drop(&ty) {
                self.push(
                    Statement::Drop(Place::local(Local(i as u32)), ty, DropReason::Exit),
                    span,
                );
            }
        }
        let rty = self.locals[r.0 as usize].ty.clone();
        let op = if self.is_copy(&rty) {
            Operand::Copy(Place::local(r))
        } else {
            Operand::Move(Place::local(r), span)
        };
        self.terminate(Terminator::Return(op), span);
    }

    /// Drops the owned locals made at scope depth `from` or deeper, in
    /// reverse order: what leaving an inlined method (or a block's call)
    /// ends.
    fn drop_from(&mut self, from: usize, reason: DropReason, span: rain_diagnostics::Span) {
        for i in (0..self.locals.len()).rev() {
            if self.depth[i] < from {
                continue;
            }
            let d = &self.locals[i];
            let owned = matches!(
                d.kind,
                LocalKind::Var
                    | LocalKind::Temp
                    | LocalKind::Param(ParamKind::Own)
                    | LocalKind::SelfParam(ParamKind::Own)
            );
            let ty = d.ty.clone();
            if owned && self.needs_drop(&ty) {
                self.push(
                    Statement::Drop(Place::local(Local(i as u32)), ty, reason),
                    span,
                );
            }
        }
    }

    /// `yield args` in an inlined method: binds the block's parameters to
    /// the values (lent, or copied for copy types) and lowers the block's
    /// body where it was written. In a check-only copy there is no block:
    /// it's a call that borrows the values.
    fn yield_to(
        &mut self,
        args: &'p [hir::Expr],
        muts: &[bool],
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let Some(y) = self.scopes[self.lex].block.clone() else {
            let ops = args
                .iter()
                .zip(muts)
                .map(|(a, m)| self.operand(a, if *m { Use::Mutate } else { Use::Borrow }))
                .collect();
            return self.temp_of(Rvalue::Call(Callee::Check, ops), ty, span);
        };
        let places: Vec<Place> = args
            .iter()
            .zip(muts)
            .map(|(a, m)| {
                if *m {
                    // The place itself, as a `mut` argument is.
                    match self.operand(a, Use::Mutate) {
                        Operand::RefMut(p) => p,
                        _ => self.place_or_temp(a),
                    }
                } else if self.is_index(a) {
                    self.index_snapshot(a)
                } else {
                    self.place_or_temp(a)
                }
            })
            .collect();
        self.yield_places(y, places, ty, span)
    }

    /// The rest of [`Self::yield_to`], once the values are in `places`.
    fn yield_places(
        &mut self,
        y: Yieldee<'p>,
        places: Vec<Place>,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let nil = self.l.hir.prim(hir::Prim::Nil);
        let res = if ty != nil {
            let t = self.ty(ty);
            Some(self.temp(t))
        } else {
            None
        };
        let after = self.new_block(span);
        let home = y.home;
        let saved: Vec<Place> = y
            .arg
            .params
            .iter()
            .map(|p| self.scopes[home].map[p.0 as usize].clone())
            .collect();
        // A block with a `mut` parameter: while it runs, only its
        // parameters reach what they're lent, and what the caller lent the
        // method `mut` (see `Statement::HandOut`).
        let hand = y.arg.uses.contains(&hir::BlockUse::Mut).then(|| {
            self.hands += 1;
            self.hands - 1
        });
        let mut handed = Vec::new();
        for (k, (pid, u)) in y.arg.params.iter().zip(&y.arg.uses).enumerate() {
            let Some(arg) = places.get(k).cloned() else {
                continue;
            };
            let aty = self.place_ty(&arg);
            if *u == hir::BlockUse::Read && self.is_copy(&aty) {
                self.push(
                    Statement::Assign(saved[k].clone(), Rvalue::Use(Operand::Copy(arg))),
                    span,
                );
            } else {
                handed.push(if *u == hir::BlockUse::Mut {
                    Operand::RefMut(arg.clone())
                } else {
                    Operand::Ref(arg.clone())
                });
                let mut lent = arg;
                lent.lent = true;
                lent.writable = *u == hir::BlockUse::Mut;
                let offered = (*u == hir::BlockUse::Offered)
                    .then(|| self.scopes[home].hir_locals[pid.0 as usize].span);
                if hand.is_some() || offered.is_some() {
                    lent.hand = Some(Hand {
                        out: hand,
                        param: k as u32,
                        depth: lent.fields.len() as u32,
                        offered,
                    });
                }
                self.scopes[home].map[pid.0 as usize] = lent;
            }
        }
        self.runs.push(Run {
            next: (res, after),
            call: y.call,
            extended: self.extended.len(),
            hand,
        });
        // What the method has lent `mut` can't change while the block runs.
        let mut anchors = Vec::new();
        if let Some(id) = hand {
            let names = y
                .arg
                .params
                .iter()
                .map(|p| self.scopes[home].hir_locals[p.0 as usize].name.clone())
                .collect();
            self.push(
                Statement::HandOut {
                    id,
                    method: y.method.to_string(),
                    names,
                    ops: handed,
                    lent: y.lent_mut.clone(),
                },
                y.arg.span,
            );
        } else {
            for p in &y.lent_mut {
                let a = self.anchor(p, span);
                anchors.push(Operand::Ref(Place::local(a)));
            }
        }
        let outer = self.lex;
        self.lex = home;
        let loops = std::mem::take(&mut self.scopes[home].loops);
        match res {
            Some(r) => {
                let op = self.operand(&y.arg.body, Use::Consume);
                self.push(Statement::Assign(Place::local(r), Rvalue::Use(op)), span);
            }
            None => self.statement(&y.arg.body),
        }
        self.set_term(Terminator::Goto(after), span);
        self.scopes[home].loops = loops;
        self.lex = outer;
        for (k, pid) in y.arg.params.iter().enumerate() {
            self.scopes[home].map[pid.0 as usize] = saved[k].clone();
        }
        self.runs.pop();
        self.switch_to(after);
        if let Some(id) = hand {
            self.push(Statement::HandBack(id), span);
        }
        if !anchors.is_empty() {
            self.push(Statement::Hold(anchors), span);
        }
        match res {
            Some(r) => Val::Place(Place::local(r)),
            None => Val::Const(Const::Nil),
        }
    }

    /// Leaving the blocks that methods in scope `from` and deeper yield to:
    /// what they were handed ends.
    fn hand_back(&mut self, from: usize, span: rain_diagnostics::Span) {
        let ids: Vec<u32> = self
            .runs
            .iter()
            .rev()
            .filter(|r| r.call.2 >= from)
            .filter_map(|r| r.hand)
            .collect();
        for id in ids {
            self.push(Statement::HandBack(id), span);
        }
    }

    /// A call to a method that yields, with its block: the method's body
    /// is lowered here, its borrowed
    /// parameters being the caller's places, so the block's body sees the
    /// caller's variables directly and `next`, `break` and `return` work
    /// as jumps.
    #[allow(clippy::too_many_arguments)]
    fn inline(
        &mut self,
        func: hir::FuncId,
        ltargs: Vec<LTy>,
        recv: Option<&'p hir::Expr>,
        args: &'p [Option<hir::Expr>],
        block: &'p hir::BlockArg,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let hir = self.l.hir;
        let f = hir.func(func);
        let Some(body) = self.l.code(func) else {
            // An interface's abstract method, in generic code checked once
            // for every type (its `Self` isn't known): see `yield_unknown`.
            return self.yield_unknown(func, ltargs, recv, args, block, ty, span);
        };
        assert!(
            self.scopes.len() < 64,
            "blocks nested or recursive past 64 levels"
        );
        let env: Env = hir.generic_params(func).into_iter().zip(ltargs).collect();
        let rty = self.ty(ty);
        let result = self.temp(rty);
        let after = self.new_block(span);
        // The receiver and arguments, in the caller's scope.
        let self_kind = recv.map(|_| self_kind_of(hir, func));
        let mut self_place = recv.map(|r| match self_kind_of(hir, func) {
            ParamKind::Own => {
                let op = self.operand(r, Use::Consume);
                let t = self.place_ty_of_operand(&op);
                let l = self.temp(t);
                self.push(Statement::Assign(Place::local(l), Rvalue::Use(op)), span);
                Place::local(l)
            }
            _ => self.place_or_temp(r),
        });
        let mut params = Vec::new();
        let mut read = Vec::new();
        for (i, a) in args.iter().enumerate() {
            let arg = a.as_ref().or(f.params[i].default.as_ref());
            let kind = param_kind(f.params[i].mode);
            let p = match (kind, arg) {
                (ParamKind::Own, Some(x)) => {
                    let op = self.operand(x, Use::Consume);
                    let t = self.place_ty_of_operand(&op);
                    let l = self.temp(t);
                    self.push(Statement::Assign(Place::local(l), Rvalue::Use(op)), span);
                    Place::local(l)
                }
                // A place passed to a read-only union parameter it fits in
                // is lent as a view of the caller's place, as a call that
                // isn't inlined lends it (`lend_convert`), not moved into
                // a temporary: the caller still has it after the call.
                // The view is a `Lent` local
                // whose source is that place, so the place can't change
                // while the method still uses it (E0313), as L-1 needs.
                (ParamKind::Read, Some(x)) => match &x.kind {
                    HK::Convert(inner) => match self.lend_convert(inner, x.ty, x.span) {
                        Some(Operand::Ref(view)) => {
                            // Changing the place is then E0313 as for the
                            // other arguments of a method that yields.
                            self.locals[view.local.0 as usize].name = Some("%inlined".into());
                            view
                        }
                        _ => self.place_or_temp(x),
                    },
                    _ => self.place_or_temp(x),
                },
                (_, Some(x)) => self.place_or_temp(x),
                (_, None) => {
                    let l = self.temp(Ty::Prim(Prim::Nil));
                    Place::local(l)
                }
            };
            if kind == ParamKind::Read && arg.is_some() {
                read.push(params.len());
            }
            params.push(p);
        }
        // Nothing is lent for writing twice in one call, though the method's
        // body is lowered here: to it, the two would be different values.
        // For a block that changes what it's given, nor lent for writing and
        // reading.
        let changes = block.uses.contains(&hir::BlockUse::Mut);
        let mut ops = Vec::new();
        let kinds = self_kind.iter().map(|k| (*k, &self_place));
        let mut lend = |k: ParamKind, p: &Place, copy: bool| match k {
            ParamKind::Mut => ops.push(Operand::RefMut(p.clone())),
            ParamKind::Read if changes && !copy => ops.push(Operand::Ref(p.clone())),
            _ => {}
        };
        for (k, p) in kinds {
            if let Some(p) = p {
                let t = self.place_ty(p);
                lend(k, p, self.is_copy(&t));
            }
        }
        for (i, p) in params.iter().enumerate() {
            let t = self.place_ty(p);
            lend(param_kind(f.params[i].mode), p, self.is_copy(&t));
        }
        if ops.len() > 1 && ops.iter().any(|o| matches!(o, Operand::RefMut(_))) {
            self.push(Statement::Hold(ops), span);
        }
        // Read-only parameters (and `self`) are the caller's places, not
        // copies, and the block runs inside the call. A block that replaced
        // the caller's value, or another argument of the same call lent
        // `mut`, made the method read a narrowed field of it as the wrong
        // type. So once every argument
        // is evaluated, each is anchored, and the method's narrowed reads
        // of it hold the anchor: nothing may change the place before them
        // (E0313). A copy-type value is copied instead, as a call passes
        // one.
        let lent_base = self.inline_lent.len();
        let mut lent = Vec::new();
        if self_kind == Some(ParamKind::Read)
            && let Some(p) = self_place.take()
        {
            self_place = Some(self.lend_to_inlined(p, &mut lent, span));
        }
        for i in read {
            let p = params[i].clone();
            params[i] = self.lend_to_inlined(p, &mut lent, span);
        }
        self.inline_lent.extend(lent);
        let mut lent_mut: Vec<Place> = args
            .iter()
            .enumerate()
            .filter(|(i, a)| a.is_some() && param_kind(f.params[*i].mode) == ParamKind::Mut)
            .map(|(i, _)| params[i].clone())
            .collect();
        if self_kind == Some(ParamKind::Mut)
            && let Some(p) = &self_place
        {
            lent_mut.push(p.clone());
        }
        let depth = self.scopes.len();
        let views = self.l.views(&body.locals, &body.expr, f.params.len());
        self.returned(&body.expr);
        self.scopes.push(Scope {
            map: params,
            hir_locals: &body.locals,
            views,
            storage: BTreeMap::new(),
            params: f.params.iter().map(|p| param_kind(p.mode)).collect(),
            self_kind,
            self_place,
            env: env.clone(),
            block: Some(Yieldee {
                arg: block,
                home: self.lex,
                call: (result, after, depth),
                lent_mut,
                method: &f.name,
            }),
            ret: Some((result, after)),
            loops: Vec::new(),
            arena_base: self.arena_depth,
        });
        // The method's other locals, owned by its scope.
        for l in &body.locals[f.params.len()..] {
            let t = self.l.ty(l.ty, &env);
            let kind = if l.name.starts_with('%') {
                LocalKind::Temp
            } else {
                LocalKind::Var
            };
            let local = self.add_local(LocalDecl {
                name: (!l.name.starts_with('%')).then(|| l.name.clone()),
                span: (!l.name.starts_with('%')).then_some(l.span),
                source: None,
                binding: l.binding,
                ty: t,
                kind,
            });
            self.scopes[depth].map.push(Place::local(local));
        }
        let outer = self.lex;
        self.lex = depth;
        self.frames.push(Vec::new());
        let v = self.operand(&body.expr, Use::Consume);
        self.frames.pop();
        self.ret(v, body.exit);
        self.lex = outer;
        self.scopes.pop();
        self.inline_lent.truncate(lent_base);
        self.switch_to(after);
        Val::Place(Place::local(result))
    }

    /// A read-only argument `p` of an inlined method (see `inline`): a
    /// copy-type value copied into a temporary, or else `p` itself,
    /// anchored (the anchor and `p` pushed on `lent`).
    fn lend_to_inlined(
        &mut self,
        p: Place,
        lent: &mut Vec<(Local, Place, rain_diagnostics::Span)>,
        span: rain_diagnostics::Span,
    ) -> Place {
        let ty = self.place_ty(&p);
        if self.is_copy(&ty) {
            let l = self.temp(ty);
            self.push(
                Statement::Assign(Place::local(l), Rvalue::Use(Operand::Copy(p))),
                span,
            );
            return Place::local(l);
        }
        let a = self.anchor(&p, span);
        lent.push((a, p.clone(), span));
        p
    }

    /// A lent local whose source is `p`, assigned here: while a later
    /// statement holds it (`Statement::Hold`), `p` can't change (E0313).
    fn anchor(&mut self, p: &Place, span: rain_diagnostics::Span) -> Local {
        let mut src = p.clone();
        src.lent = false;
        src.writable = false;
        let anchor = self.add_local(LocalDecl {
            name: Some("%inlined".into()),
            span: None,
            source: Some(src),
            binding: false,
            ty: Ty::Prim(Prim::Nil),
            kind: LocalKind::Lent,
        });
        self.push(
            Statement::Assign(
                Place::local(anchor),
                Rvalue::Use(Operand::Const(Const::Nil)),
            ),
            span,
        );
        anchor
    }

    /// A call with a block to an interface's abstract method whose `Self`
    /// isn't known, which only a check-only copy of generic code makes
    /// (once `Self` is known, the type's own method is inlined). Its body
    /// is unknown, so the check assumes what any body could do: borrow the
    /// receiver and arguments (or take the `own` ones), run the block any
    /// number of times with values it lends, and return a value.
    #[allow(clippy::too_many_arguments)]
    fn yield_unknown(
        &mut self,
        func: hir::FuncId,
        ltargs: Vec<LTy>,
        recv: Option<&'p hir::Expr>,
        args: &'p [Option<hir::Expr>],
        block: &'p hir::BlockArg,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let hir = self.l.hir;
        let f = hir.func(func);
        let sig = f.block.clone().expect("a method that yields has a block");
        let env: Env = hir.generic_params(func).into_iter().zip(ltargs).collect();
        let mut ops = Vec::new();
        // What the values it yields are lent from: the receiver, unless the
        // method takes it.
        let mut from = None;
        let mut lent_mut = Vec::new();
        if let Some(r) = recv {
            match self_kind_of(hir, func) {
                ParamKind::Own => ops.push(self.operand(r, Use::Consume)),
                kind => {
                    let place = self.place_or_temp(r);
                    let u = if kind == ParamKind::Mut {
                        Use::Mutate
                    } else {
                        Use::Borrow
                    };
                    ops.push(self.adapt(Val::Place(place.clone()), u, span));
                    if kind == ParamKind::Mut {
                        lent_mut.push(place.clone());
                    }
                    from = Some(place);
                }
            }
        }
        for (i, a) in args.iter().enumerate() {
            if let Some(x) = a.as_ref().or(f.params[i].default.as_ref()) {
                let u = match param_kind(f.params[i].mode) {
                    ParamKind::Own => Use::Consume,
                    ParamKind::Mut => Use::Mutate,
                    ParamKind::Read => Use::Borrow,
                };
                let op = self.operand(x, u);
                if let Operand::RefMut(p) = &op {
                    lent_mut.push(p.clone());
                }
                ops.push(op);
            }
        }
        // As before for a block that changes nothing it's lent.
        if !block.uses.contains(&hir::BlockUse::Mut) {
            lent_mut.clear();
        }
        let nil = hir.prim(hir::Prim::Nil);
        self.temp_of(Rvalue::Call(Callee::Check, ops), nil, span);
        let rty = self.ty(ty);
        let result = self.temp(rty);
        let after = self.new_block(span);
        let depth = self.scopes.len();
        let y = Yieldee {
            arg: block,
            home: self.lex,
            call: (result, after, depth),
            lent_mut,
            method: &f.name,
        };
        self.scopes.push(Scope {
            map: Vec::new(),
            hir_locals: &[],
            views: Rc::default(),
            storage: BTreeMap::new(),
            params: Vec::new(),
            self_kind: None,
            self_place: None,
            env,
            block: Some(y.clone()),
            ret: Some((result, after)),
            loops: Vec::new(),
            arena_base: self.arena_depth,
        });
        let outer = self.lex;
        self.lex = depth;
        let head = self.new_block(span);
        self.set_term(Terminator::Goto(head), span);
        self.switch_to(head);
        let bool_ty = hir.prim(hir::Prim::Bool);
        let more = self.temp_of(Rvalue::Call(Callee::Check, Vec::new()), bool_ty, span);
        let more = self.adapt(more, Use::Borrow, span);
        let (body_b, exit_b) = (self.new_block(span), self.new_block(span));
        self.set_term(Terminator::If(more, body_b, exit_b), span);
        self.switch_to(body_b);
        let mut places = Vec::new();
        for (t, m) in sig.params.iter().zip(&sig.muts) {
            let lt = self.ty(*t);
            let local = if *m || self.is_copy(&lt) || from.is_none() {
                self.temp(lt)
            } else {
                // Lent from the receiver, as an element is from its array.
                self.add_local(LocalDecl {
                    name: None,
                    span: None,
                    source: from.clone(),
                    binding: false,
                    ty: lt,
                    kind: LocalKind::Lent,
                })
            };
            self.push(
                Statement::Assign(Place::local(local), Rvalue::Call(Callee::Check, Vec::new())),
                span,
            );
            places.push(Place::local(local));
        }
        self.yield_places(y, places, sig.ret, span);
        self.set_term(Terminator::Goto(head), span);
        self.switch_to(exit_b);
        let v = self.temp_of(Rvalue::Call(Callee::Check, Vec::new()), ty, span);
        let v = self.adapt(v, Use::Consume, span);
        self.ret(v, span);
        self.lex = outer;
        self.scopes.pop();
        self.switch_to(after);
        Val::Place(Place::local(result))
    }

    /// An `Array` intrinsic. Indexing gives a lent shallow copy of the
    /// element, remembering the array (E0313); mutators borrow the array
    /// for writing and take ownership of values.
    fn array_op(
        &mut self,
        f: &'p hir::FuncDef,
        recv: &'p hir::Expr,
        args: &'p [Option<hir::Expr>],
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let name = f.name.as_str();
        if name == "each" && args.is_empty() {
            // `xs.each`: an `ArrayIterator` holding a lent copy of the
            // array, which can't change until the chain is used up.
            let base = self.place_or_temp(recv);
            self.chain_lend(&base, span);
            let Ty::Struct(sid) = self.ty(ty) else {
                unreachable!("ArrayIterator is a struct")
            };
            let ops = vec![
                Operand::Ref(base),
                Operand::Const(Const::Int(0, Prim::Int64)),
            ];
            return self.temp_of(Rvalue::Struct(sid, ops), ty, span);
        }
        if name == "plain_elements?" {
            // Known here: `if` on it lowers the taken branch alone.
            let plain = self.plain_elements(recv);
            return Val::Const(Const::Bool(plain));
        }
        if name == "element_copy" {
            // An element's bytes as a value of its own: only where
            // `plain_elements?` holds, which a check-only copy can't tell.
            assert!(
                self.check || self.plain_elements(recv),
                "`element_copy` of elements that move"
            );
            let base = self.place_or_temp(recv);
            let idx = self.operand(args[0].as_ref().expect("index"), Use::Borrow);
            return self.temp_of(
                Rvalue::Index(Operand::Ref(base), idx, false, None),
                ty,
                span,
            );
        }
        if matches!(name, "[]" | "[]?") {
            let base = self.place_or_temp(recv);
            let idx = self.operand(args[0].as_ref().expect("index"), Use::Borrow);
            let rty = self.ty(ty);
            let rv = Rvalue::Index(Operand::Ref(base.clone()), idx, name == "[]?", None);
            if self.is_copy(&rty) {
                let t = self.temp(rty);
                self.push(Statement::Assign(Place::local(t), rv), span);
                return Val::Place(Place::local(t));
            }
            let t = self.add_local(LocalDecl {
                name: None,
                span: None,
                source: Some(base),
                binding: false,
                ty: rty,
                kind: LocalKind::Lent,
            });
            self.push(Statement::Assign(Place::local(t), rv), span);
            let mut p = Place::local(t);
            p.lent = true;
            return Val::Place(p);
        }
        let op = match name {
            "size" => "size",
            "[]=" => "[]=",
            "push!" => "push!",
            "pop!" => "pop!",
            "insert!" => "insert!",
            "delete_at!" => "delete_at!",
            "swap!" => "swap!",
            "clear!" => "clear!",
            "resize!" => "resize!",
            "wipe!" => "wipe!",
            "concat!" => "concat!",
            "append_copies!" => "append_copies!",
            other => unreachable!("unknown Array intrinsic {other}"),
        };
        if op == "wipe!" && !self.check {
            // Zero bytes are a value only for these, and they own nothing.
            if let Ty::Array(elem) = self.ty(recv.ty)
                && !matches!(*elem, Ty::Prim(p) if !matches!(p, Prim::Nil | Prim::String))
            {
                let name = self.l.out.ty_name(&elem);
                self.l.found += 1;
                self.l.out.diags.push(
                    rain_diagnostics::Diagnostic::new(
                        &rain_diagnostics::codes::E0315,
                        format!(
                            "`wipe!` sets every byte to zero, and {name} isn't a number, `Bool` or `Char`"
                        ),
                    )
                    .at(span)
                    .help("keep the secret as bytes (`Array(UInt8)`) and wipe those"),
                );
            }
        }
        if op == "resize!" && !self.check {
            // New slots are copies of the value: only for copy types.
            if let Ty::Array(elem) = self.ty(recv.ty)
                && !self.is_copy(&elem)
            {
                let name = self.l.out.ty_name(&elem);
                self.l.found += 1;
                self.l.out.diags.push(
                    rain_diagnostics::Diagnostic::new(
                        &rain_diagnostics::codes::E0314,
                        format!("`resize!` copies its value, and {name} isn't a copy type"),
                    )
                    .at(span)
                    .help("push the new elements one by one instead (SPEC §12)"),
                );
            }
        }
        let mut ops = Vec::new();
        let u = if self_kind(name) == ParamKind::Mut {
            Use::Mutate
        } else {
            Use::Borrow
        };
        let r = self.operand(recv, u);
        // Values stored into an array live where it does.
        let region = r.place().map_or(self.window, |p| self.region_of(p));
        ops.push(r);
        // The array grows where it lives too: the call runs in the window.
        self.at_region(region, span, |b| {
            for (i, a) in args.iter().enumerate() {
                let u = match param_kind(f.params[i].mode) {
                    ParamKind::Own => Use::Consume,
                    _ => Use::Borrow,
                };
                ops.push(b.operand(a.as_ref().expect("array arguments"), u));
            }
            b.temp_of(Rvalue::Call(Callee::Array(op), ops), ty, span)
        })
    }

    /// Whether an array's elements are copy types (SPEC §1.2).
    fn plain_elements(&mut self, array: &hir::Expr) -> bool {
        matches!(self.ty(array.ty), Ty::Array(elem) if self.is_copy(&elem))
    }

    /// The branch of an `if` on `plain_elements?`, which is known for an
    /// instance's elements: the other one, which may not even be right for
    /// them, isn't lowered. `None` for any other condition, and in a
    /// check-only copy, where both are checked.
    fn known_condition(&mut self, cond: &hir::Expr) -> Option<bool> {
        if self.check {
            return None;
        }
        let HK::Call { func, recv, .. } = &cond.kind else {
            return None;
        };
        let f = self.l.hir.func(*func);
        if !matches!(f.body, FuncBody::Intrinsic) || f.name != "plain_elements?" {
            return None;
        }
        Some(self.plain_elements(recv.as_ref()?))
    }

    /// A `StaticArray` intrinsic (SPEC §4). Indexing reads as `Array`'s
    /// does; `[]=` checks the index, then drops the old element and moves
    /// the value into its place; `swap!` and `zeroed` are the backend's.
    fn static_array_op(
        &mut self,
        f: &'p hir::FuncDef,
        recv: Option<&'p hir::Expr>,
        args: &'p [Option<hir::Expr>],
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        match f.name.as_str() {
            "[]" | "[]?" => self.array_op(f, recv.expect("a receiver"), args, ty, span),
            "[]=" => {
                let recv = recv.expect("a receiver");
                let value = self.operand(args[1].as_ref().expect("a value"), Use::Consume);
                let place = self.index_place(recv, args[0].as_ref().expect("an index"), span);
                let mut place = place;
                // Written through `[]=`, so not a lent read.
                place.lent = false;
                self.assign(place, Rvalue::Use(value), span);
                Val::Const(Const::Nil)
            }
            "zeroed" => self.temp_of(
                Rvalue::Call(Callee::StaticArray("zeroed"), Vec::new()),
                ty,
                span,
            ),
            "swap!" => {
                let r = self.operand(recv.expect("a receiver"), Use::Mutate);
                let mut ops = vec![r];
                for a in args.iter().flatten() {
                    ops.push(self.operand(a, Use::Borrow));
                }
                self.temp_of(Rvalue::Call(Callee::StaticArray("swap!"), ops), ty, span)
            }
            other => unreachable!("unknown StaticArray intrinsic {other}"),
        }
    }

    /// `Shared` and `Weak` methods: the value inside lent through a guard
    /// for `borrow`/`borrow_mut`, the rest calls on the control block.
    fn shared_op(
        &mut self,
        f: &'p hir::FuncDef,
        recv: Option<&'p hir::Expr>,
        args: &'p [Option<hir::Expr>],
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        match f.name.as_str() {
            "borrow" | "borrow_mut" => Val::Place(self.shared_borrow(
                recv.expect("a handle"),
                f.name == "borrow_mut",
                span,
            )),
            "new" => {
                let op = self.operand(args[0].as_ref().expect("a value"), Use::Consume);
                self.temp_of(Rvalue::Call(Callee::Shared("new"), vec![op]), ty, span)
            }
            "same?" => {
                let a = self.operand(recv.expect("a handle"), Use::Borrow);
                let b = self.operand(args[0].as_ref().expect("a handle"), Use::Borrow);
                self.temp_of(Rvalue::Call(Callee::Shared("same?"), vec![a, b]), ty, span)
            }
            name => {
                let op = self.operand(recv.expect("a handle"), Use::Borrow);
                let source = op.place().map_or(self.window, |p| self.region_of(p));
                let name = match name {
                    "share" => "share",
                    "weak" => "weak",
                    "upgrade" => "upgrade",
                    "poisoned?" => "poisoned?",
                    "clear_poison" => "clear_poison",
                    other => unreachable!("unknown Shared method {other}"),
                };
                // Another handle to the same block lives where it does.
                let v = self.temp_of(Rvalue::Call(Callee::Shared(name), vec![op]), ty, span);
                if let Val::Place(p) = &v {
                    let r = self.region_of(p).max(source);
                    self.regions[p.local.0 as usize] = r;
                }
                v
            }
        }
    }

    /// The value a `Shared` handle points at, lent for the rest of the
    /// statement: a guard records the borrow (checked at run time, R0109)
    /// and releases it when the statement's temporaries are dropped.
    fn shared_borrow(
        &mut self,
        recv: &'p hir::Expr,
        writable: bool,
        span: rain_diagnostics::Span,
    ) -> Place {
        let base = self.place_or_temp(recv);
        // One guard per handle per statement: a second borrow of the same
        // place (`s.borrow_mut.n += 1` reads it again) reuses it, since the
        // static checker already keeps uses of one place apart.
        let again = self.frames.last().is_some_and(|f| {
            f.iter()
                .any(|g| self.guards.get(&g.0).is_some_and(|b| *b == base))
        });
        if !self.check && !again {
            let g = self.temp(Ty::Guard);
            self.guards.insert(g.0, base.clone());
            self.push(
                Statement::Assign(
                    Place::local(g),
                    Rvalue::Guard(Operand::Ref(base.clone()), writable),
                ),
                span,
            );
        }
        let mut p = base.field(DEREF);
        p.lent = true;
        p.writable = writable;
        p
    }

    /// `Hash#[]` and `Hash#[]?`: the slot from the hash's own `index`
    /// method, then the value in that element of its `@entries`, lent like
    /// `Array#[]`'s (R0108 if `[]` finds no key; nil for `[]?`).
    fn hash_index(
        &mut self,
        f: &'p hir::FuncDef,
        recv: &'p hir::Expr,
        args: &'p [Option<hir::Expr>],
        ltargs: Vec<LTy>,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let nilable = f.name == "[]?";
        let (base, idx, ei, vi) = self.hash_lookup(f, recv, args, ltargs, nilable, span);
        let values = base.field(ei);
        let rty = self.ty(ty);
        let rv = Rvalue::Index(
            Operand::Ref(values.clone()),
            Operand::Copy(Place::local(idx)),
            nilable,
            Some(vi),
        );
        // Lent for reading whatever its type: a copy-type value too, so
        // `h[k].x = 5` is E0307 rather than a change to a copy the hash
        // never sees.
        let r = self.add_local(LocalDecl {
            name: None,
            span: None,
            source: Some(values),
            binding: false,
            ty: rty,
            kind: LocalKind::Lent,
        });
        self.push(Statement::Assign(Place::local(r), rv), span);
        let mut p = Place::local(r);
        p.lent = true;
        p.writable = false;
        Val::Place(p)
    }

    /// The slot of `h[k]`'s key, from the hash's own `index` method
    /// (checked unless `nilable`): the hash's place, the slot's local, and
    /// the indices of the hash's `@entries` and of an entry's `@value`.
    fn hash_lookup(
        &mut self,
        f: &'p hir::FuncDef,
        recv: &'p hir::Expr,
        args: &'p [Option<hir::Expr>],
        ltargs: Vec<LTy>,
        nilable: bool,
        span: rain_diagnostics::Span,
    ) -> (Place, Local, u32, u32) {
        let hir = self.l.hir;
        let Owner::Instance(t) = f.owner else {
            unreachable!("Hash#[] is an instance method")
        };
        let base = self.place_or_temp(recv);
        let key = self.operand(args[0].as_ref().expect("a key"), Use::Borrow);
        let callee = if self.check {
            Callee::Check
        } else {
            let find = hir.ty(t).methods["index"][0];
            Callee::Fn(self.l.instance(find, ltargs))
        };
        let idx = self.temp(Ty::Prim(Prim::Int64));
        self.push(
            Statement::Assign(
                Place::local(idx),
                Rvalue::Call(callee, vec![Operand::Ref(base.clone()), key]),
            ),
            span,
        );
        if !nilable {
            self.push(Statement::CheckKey(Operand::Copy(Place::local(idx))), span);
        }
        let ei = hir
            .ty(t)
            .fields
            .iter()
            .position(|x| x.name == "entries")
            .expect("Hash has @entries") as u32;
        let entry = hir
            .types
            .iter()
            .find(|x| x.name == "HashEntry" && x.drop == hir.ty(t).drop)
            .expect("core has HashEntry");
        let vi = entry
            .fields
            .iter()
            .position(|x| x.name == "value")
            .expect("HashEntry has @value") as u32;
        (base, idx, ei, vi)
    }

    /// `h[k]` used in place within a statement (`h[k] << x`, `h[k].x = 5`):
    /// the value in the hash itself, lent for reading and, if the hash may
    /// change, for writing, as `Array#[]` lends an element (SPEC §4, Q16).
    /// A missing key panics (R0108).
    fn hash_place(
        &mut self,
        f: &'p hir::FuncDef,
        recv: &'p hir::Expr,
        args: &'p [Option<hir::Expr>],
        ltargs: Vec<LTy>,
        span: rain_diagnostics::Span,
    ) -> Place {
        let (base, idx, ei, vi) = self.hash_lookup(f, recv, args, ltargs, false, span);
        let mut p = base.field(ei).index(idx).field(vi);
        p.writable = !base.lent || base.writable;
        p.lent = true;
        p
    }

    /// `d[i]` used in place within a statement: the element in the deque's
    /// slot itself, lent for writing as [`Self::hash_place`] lends a value.
    /// `None` when `T` is a union other than the slot's (`Int64 | String`),
    /// which is read as a copy: changes through it stay E0307.
    fn deque_place(
        &mut self,
        f: &'p hir::FuncDef,
        recv: &'p hir::Expr,
        args: &'p [Option<hir::Expr>],
        ltargs: Vec<LTy>,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Option<Place> {
        let hir = self.l.hir;
        let Owner::Instance(t) = f.owner else {
            unreachable!("Deque's intrinsics are instance methods")
        };
        let bi = hir
            .ty(t)
            .fields
            .iter()
            .position(|x| x.name == "buf")
            .expect("Deque has @buf") as u32;
        let rty = self.ty(ty);
        // A union `T` without nil isn't one member of the slot's union.
        if matches!(&rty, Ty::Union(ms) if !ms.contains(&Ty::Prim(Prim::Nil))) {
            return None;
        }
        let base = self.place_or_temp(recv);
        let buf = base.field(bi);
        let Ty::Array(elem) = self.place_ty(&buf) else {
            unreachable!("Deque's @buf is an array")
        };
        let elem = *elem;
        let Ty::Union(members) = elem.clone() else {
            unreachable!("a slot is a union with nil")
        };
        let member = members.iter().position(|m| *m == rty);
        let arg = self.operand(args[0].as_ref().expect("an index"), Use::Borrow);
        let slot = self.temp(Ty::Prim(Prim::Int64));
        let callee = if self.check {
            Callee::Check
        } else {
            let find = hir.ty(t).methods["slot_at"][0];
            Callee::Fn(self.l.instance(find, ltargs))
        };
        self.push(
            Statement::Assign(
                Place::local(slot),
                Rvalue::Call(callee, vec![Operand::Ref(base.clone()), arg]),
            ),
            span,
        );
        let mut p = buf.index(slot);
        if let (false, Some(k)) = (rty == elem, member) {
            // The slot must hold an element (a bug in std/alloc/deque.rn
            // otherwise), as `deque_element` checks.
            let is = self.temp(Ty::Prim(Prim::Bool));
            self.push(
                Statement::Assign(
                    Place::local(is),
                    Rvalue::IsMember(Operand::Ref(p.clone()), vec![k as u32]),
                ),
                span,
            );
            let (yes, no) = (self.new_block(span), self.new_block(span));
            self.set_term(
                Terminator::If(Operand::Copy(Place::local(is)), yes, no),
                span,
            );
            self.switch_to(no);
            self.push(
                Statement::Panic(Operand::Const(Const::Str(
                    "a Deque's slot for an element is empty (a bug in std/alloc/deque.rn)".into(),
                ))),
                span,
            );
            self.set_term(Terminator::Unreachable, span);
            self.switch_to(yes);
            p = p.field(k as u32);
        }
        p.writable = !base.lent || base.writable;
        p.lent = true;
        Some(p)
    }

    /// `Deque`'s intrinsics (std/alloc/deque.rn). The deque is a ring of
    /// `T?` slots, nil when free. `d[i]` and `d[i]?` find element `i`'s
    /// slot with the deque's own `slot_at` and `find_slot` methods, then
    /// lend the element there as `Array#[]` lends one: remembering the
    /// deque (E0313) and refusing changes through it (E0307). `[]` reads
    /// the `T` inside the slot. `take_slot!(slot)` moves the `T` out of a
    /// slot, leaving nil. `d.each` without a block is a `DequeIterator`
    /// holding a lent copy of the deque, as `Array#each` makes an
    /// `ArrayIterator`.
    fn deque_op(
        &mut self,
        f: &'p hir::FuncDef,
        recv: &'p hir::Expr,
        args: &'p [Option<hir::Expr>],
        ltargs: Vec<LTy>,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let hir = self.l.hir;
        let Owner::Instance(t) = f.owner else {
            unreachable!("Deque's intrinsics are instance methods")
        };
        let base = self.place_or_temp(recv);
        if f.name == "each" {
            self.chain_lend(&base, span);
            let Ty::Struct(sid) = self.ty(ty) else {
                unreachable!("DequeIterator is a struct")
            };
            let ops = vec![
                Operand::Ref(base),
                Operand::Const(Const::Int(0, Prim::Int64)),
            ];
            return self.temp_of(Rvalue::Struct(sid, ops), ty, span);
        }
        let bi = hir
            .ty(t)
            .fields
            .iter()
            .position(|x| x.name == "buf")
            .expect("Deque has @buf") as u32;
        let buf = base.field(bi);
        let Ty::Array(elem) = self.place_ty(&buf) else {
            unreachable!("Deque's @buf is an array")
        };
        let elem = *elem;
        let Ty::Union(members) = elem.clone() else {
            unreachable!("a slot is a union with nil")
        };
        let rty = self.ty(ty);
        let arg = self.operand(args[0].as_ref().expect("an index"), Use::Borrow);
        let slot = self.temp(Ty::Prim(Prim::Int64));
        if f.name == "take_slot!" {
            self.push(
                Statement::Assign(Place::local(slot), Rvalue::Use(arg)),
                span,
            );
            self.push(
                Statement::CheckIndex(Operand::Ref(buf.clone()), Operand::Copy(Place::local(slot))),
                span,
            );
            let nil = members
                .iter()
                .position(|m| *m == Ty::Prim(Prim::Nil))
                .expect("a slot can be nil") as u32;
            let empty = self.temp(elem.clone());
            self.push(
                Statement::Assign(
                    Place::local(empty),
                    Rvalue::Variant(elem.clone(), nil, Operand::Const(Const::Nil)),
                ),
                span,
            );
            let s = self.temp(elem.clone());
            self.push(
                Statement::Assign(
                    Place::local(s),
                    Rvalue::Call(
                        Callee::Replace,
                        vec![
                            Operand::RefMut(buf.index(slot)),
                            Operand::Move(Place::local(empty), span),
                        ],
                    ),
                ),
                span,
            );
            if rty == elem {
                return Val::Place(Place::local(s));
            }
            return self.deque_element(s, &members, rty, None, span);
        }
        let nilable = match f.name.as_str() {
            "[]" => false,
            "[]?" => true,
            other => unreachable!("unknown Deque intrinsic {other}"),
        };
        let callee = if self.check {
            Callee::Check
        } else {
            let find = hir.ty(t).methods[if nilable { "find_slot" } else { "slot_at" }][0];
            Callee::Fn(self.l.instance(find, ltargs))
        };
        self.push(
            Statement::Assign(
                Place::local(slot),
                Rvalue::Call(callee, vec![Operand::Ref(base.clone()), arg]),
            ),
            span,
        );
        let rv = Rvalue::Index(
            Operand::Ref(buf),
            Operand::Copy(Place::local(slot)),
            nilable,
            None,
        );
        // `[]?`'s `T?` is the slot's type; so is `[]`'s `T` when it includes
        // nil (an `Int64?`).
        let whole = nilable || rty == elem;
        // The slot, lent (a shallow copy that's never dropped), from the
        // deque as a whole: it can't change while the element is used.
        let s = self.add_local(LocalDecl {
            name: None,
            span: None,
            source: Some(base.clone()),
            binding: false,
            ty: if whole { rty.clone() } else { elem.clone() },
            kind: LocalKind::Lent,
        });
        self.push(Statement::Assign(Place::local(s), rv), span);
        let p = if whole {
            Place::local(s)
        } else {
            match self.deque_element(s, &members, rty, Some(&base), span) {
                Val::Place(p) => p,
                Val::Const(_) => unreachable!("an element is a place"),
            }
        };
        let mut p = p;
        p.lent = true;
        p.writable = false;
        Val::Place(p)
    }

    /// The `T` in deque slot `s` (a `T?` whose members are `members`), for
    /// `Deque#[]` (lent from `lent_from`) or `take_slot!` (`None`: moved
    /// out of `s`, which the caller owns). The slot must hold an element: a
    /// nil one would be a bug in std/alloc/deque.rn, and reading it as a
    /// `T` unsafe, so it panics.
    fn deque_element(
        &mut self,
        s: Local,
        members: &[Ty],
        rty: Ty,
        lent_from: Option<&Place>,
        span: rain_diagnostics::Span,
    ) -> Val {
        let check = |b: &mut Self, k: Vec<u32>| {
            let is = b.temp(Ty::Prim(Prim::Bool));
            b.push(
                Statement::Assign(
                    Place::local(is),
                    Rvalue::IsMember(Operand::Ref(Place::local(s)), k),
                ),
                span,
            );
            let (yes, no) = (b.new_block(span), b.new_block(span));
            b.set_term(
                Terminator::If(Operand::Copy(Place::local(is)), yes, no),
                span,
            );
            b.switch_to(no);
            b.push(
                Statement::Panic(Operand::Const(Const::Str(
                    "a Deque's slot for an element is empty (a bug in std/alloc/deque.rn)".into(),
                ))),
                span,
            );
            b.set_term(Terminator::Unreachable, span);
            b.switch_to(yes);
        };
        if let Some(k) = members.iter().position(|m| *m == rty) {
            // `T` is one member of the slot's union: it's read in place.
            check(self, vec![k as u32]);
            return Val::Place(Place::local(s).field(k as u32));
        }
        let Ty::Union(targets) = rty.clone() else {
            unreachable!("a deque's element type is a member of its slot's")
        };
        // `T` is a union itself (`Int64 | String`): the member the slot
        // holds, as a `T`.
        let pairs: Vec<(u32, u32)> = targets
            .iter()
            .enumerate()
            .map(|(j, m)| {
                let i = members
                    .iter()
                    .position(|x| x == m)
                    .expect("each of T's members is one of T?'s");
                (i as u32, j as u32)
            })
            .collect();
        check(self, pairs.iter().map(|(i, _)| *i).collect());
        // A copy-type `T` (`Int64 | Float64`) is built from copies of the
        // slot's bytes, independent of the deque, so it isn't lent: the
        // deque may change while it's used, as an `Array`'s copy-type
        // element (`d.push!(d[0])`).
        let lent_from = lent_from.filter(|_| !self.is_copy(&rty));
        let r = match lent_from {
            Some(from) => self.add_local(LocalDecl {
                name: None,
                span: None,
                source: Some(from.clone()),
                binding: false,
                ty: rty.clone(),
                kind: LocalKind::Lent,
            }),
            None => self.temp(rty.clone()),
        };
        let join = self.new_block(span);
        for (n, &(i, j)) in pairs.iter().enumerate() {
            let next = (n + 1 < pairs.len()).then(|| self.new_block(span));
            if let Some(next) = next {
                let is = self.temp(Ty::Prim(Prim::Bool));
                self.push(
                    Statement::Assign(
                        Place::local(is),
                        Rvalue::IsMember(Operand::Ref(Place::local(s)), vec![i]),
                    ),
                    span,
                );
                let here = self.new_block(span);
                self.set_term(
                    Terminator::If(Operand::Copy(Place::local(is)), here, next),
                    span,
                );
                self.switch_to(here);
            }
            let part = Place::local(s).field(i);
            let op = if self.is_copy(&targets[j as usize]) {
                Operand::Copy(part)
            } else if lent_from.is_some() {
                Operand::Ref(part)
            } else {
                Operand::Move(part, span)
            };
            self.push(
                Statement::Assign(Place::local(r), Rvalue::Variant(rty.clone(), j, op)),
                span,
            );
            self.set_term(Terminator::Goto(join), span);
            if let Some(next) = next {
                self.switch_to(next);
            }
        }
        self.switch_to(join);
        Val::Place(Place::local(r))
    }

    fn place_ty_of_operand(&self, op: &Operand) -> Ty {
        match op {
            Operand::Const(c) => Ty::Prim(match c {
                Const::Int(_, p) => *p,
                Const::Float(_, p) => *p,
                Const::Bool(_) => Prim::Bool,
                Const::Char(_) => Prim::Char,
                Const::Nil => Prim::Nil,
                Const::Str(_) => Prim::String,
                Const::DevBuild => Prim::Bool,
            }),
            other => self.place_ty(other.place().expect("place")),
        }
    }

    fn value(&mut self, e: &'p hir::Expr) -> Val {
        let span = e.span;
        if let Some(p) = self.place_of(e) {
            return Val::Place(p);
        }
        match &e.kind {
            // `N`: its number in this instance; in a check-only copy, some
            // `Int64` (SPEC §5).
            HK::IntParam(p) => match self.scopes[self.lex].env.get(p) {
                Some(LTy::Int(v)) => Val::Const(Const::Int(i128::from(*v), Prim::Int64)),
                _ => self.temp_of(Rvalue::Call(Callee::Check, Vec::new()), e.ty, span),
            },
            HK::Int(v) => {
                let p = match self.ty(e.ty) {
                    Ty::Prim(p) => p,
                    _ => Prim::Int64,
                };
                Val::Const(Const::Int(*v, p))
            }
            HK::Float(v) => {
                let p = match self.ty(e.ty) {
                    Ty::Prim(p) => p,
                    _ => Prim::Float64,
                };
                Val::Const(Const::Float(*v, p))
            }
            HK::Bool(b) => Val::Const(Const::Bool(*b)),
            HK::Char(c) => Val::Const(Const::Char(*c)),
            HK::Nil | HK::Error => Val::Const(Const::Nil),
            HK::Str(s) => Val::Const(Const::Str(s.clone())),
            HK::Interp(parts) => {
                let ops = parts.iter().map(|p| self.operand(p, Use::Borrow)).collect();
                self.temp_of(Rvalue::Concat(ops), e.ty, span)
            }
            HK::Local(_) | HK::SelfRef => Val::Const(Const::Nil),
            HK::Assign(id, v) => {
                // A name bound by a `case` pattern is a lent part of the
                // matched value: it names that place (SPEC §6).
                if self.pattern(*id)
                    && let Val::Place(p) = self.value(v)
                {
                    let whole = self.loan(v).0 == Loan::Param;
                    let mut p = self.lend_binding(p, None, span);
                    if whole {
                        self.param_names.insert(p.local.0);
                    }
                    p.pattern = true;
                    self.scopes[self.lex].map[id.0 as usize] = p.clone();
                    return Val::Place(p);
                }
                // A variable bound in a condition to a lent value is lent
                // too: it names the same place (SPEC §4).
                let bound = if self.binding(*id) && self.is_index(v) {
                    Some(Val::Place(self.index_snapshot(v)))
                } else if self.binding(*id) {
                    Some(self.value(v))
                } else {
                    None
                };
                let op = match bound {
                    // A copy type is copied into the name itself, so the
                    // name is the one messages and `rain dev` show.
                    Some(Val::Place(p))
                        if (p.lent || self.borrowed(p.local) || is_place_expr(v))
                            && self.locals[p.local.0 as usize].kind != LocalKind::Lent
                            && self.is_copy(&self.place_ty(&p)) =>
                    {
                        Operand::Copy(p)
                    }
                    // Any other place is lent: a variable, a parameter or
                    // `self` (owned or borrowed), a part of one, or a value
                    // that's lent already. Only a temporary, such as a
                    // call's result, is moved into the name (SPEC §4,
                    // decided 2026-10-30).
                    Some(Val::Place(p)) if p.lent || self.borrowed(p.local) || is_place_expr(v) => {
                        let name = self.scopes[self.lex].hir_locals[id.0 as usize].name.clone();
                        let whole = self.loan(v).0 == Loan::Param;
                        let p = self.lend_binding(p, Some(name), span);
                        if whole {
                            self.param_names.insert(p.local.0);
                        }
                        self.scopes[self.lex].map[id.0 as usize] = p.clone();
                        // Lent from a temporary the condition made: it lives
                        // to the end of the statement (SPEC §4, Q23a). A
                        // copy-type value is already a copy.
                        if !self.is_copy(&self.place_ty(&p))
                            && let Some(root) = self.lent_root(&p)
                        {
                            self.binding_roots.push(root);
                        }
                        return Val::Place(p);
                    }
                    Some(val) => self.adapt(val, Use::Consume, value_span(v)),
                    // A name for a lent value, or for a borrowed parameter
                    // or a part of one: a view of it (SPEC §4).
                    None if let Some(p) = self.view(*id, v, span) => return Val::Place(p),
                    None => {
                        // Named a lent value in another branch: this one
                        // goes in its own storage, never in that value.
                        let scope = &mut self.scopes[self.lex];
                        if let Some(own) = scope.storage.remove(&(id.0 as usize)) {
                            scope.map[id.0 as usize] = own;
                        }
                        // A variable lives at the arena depth of its first
                        // assignment; a value assigned to it later is made
                        // there (SPEC §10).
                        let target = self.local(*id);
                        let l = target.local.0;
                        if self.assigned.insert(l)
                            && target.fields.is_empty()
                            && self.locals[l as usize].kind == LocalKind::Var
                        {
                            self.regions[l as usize] = self.arena_depth;
                        }
                        let r = self.region_of(&target);
                        self.at_region(r, span, |b| b.operand(v, Use::Consume))
                    }
                };
                let place = self.local(*id);
                self.assign(place.clone(), Rvalue::Use(op), span);
                Val::Place(place)
            }
            HK::Field { recv, index } if self.l.abstract_class(recv.ty).is_some() => {
                self.inner(recv, *index, e.ty, span)
            }
            HK::Field { recv, index } => {
                let p = self.place_or_temp(recv);
                Val::Place(self.field_place(p, recv.ty, *index))
            }
            HK::SetField { recv, index, value } => {
                let p = self.place_or_temp(recv).field(*index as u32);
                let r = self.region_of(&p);
                let v = self.at_region(r, span, |b| b.operand(value, Use::Consume));
                self.assign(p.clone(), Rvalue::Use(v), span);
                Val::Place(p)
            }
            HK::Call {
                func,
                recv,
                args,
                targs,
                block,
            } => self.call(
                *func,
                recv.as_deref(),
                args,
                targs,
                block.as_deref(),
                e.ty,
                span,
            ),
            HK::Puts(arg) => {
                let op = match arg {
                    Some(a) => self.operand(a, Use::Borrow),
                    None => Operand::Const(Const::Str(String::new())),
                };
                self.push(Statement::Puts(op), span);
                Val::Const(Const::Nil)
            }
            HK::Panic(msg) => {
                let op = self.operand(msg, Use::Borrow);
                self.push(Statement::Panic(op), span);
                self.terminate(Terminator::Unreachable, span);
                Val::Const(Const::Nil)
            }
            HK::Assert(cond) => {
                let op = self.operand(cond, Use::Borrow);
                self.push(Statement::Assert(op), span);
                Val::Const(Const::Nil)
            }
            HK::AssertEq {
                cond,
                actual,
                expected,
                quote,
            } => {
                let c = self.operand(cond, Use::Borrow);
                let a = self.operand(actual, Use::Borrow);
                let x = self.operand(expected, Use::Borrow);
                self.push(
                    Statement::AssertEq {
                        cond: c,
                        actual: a,
                        expected: x,
                        quote: *quote,
                    },
                    span,
                );
                Val::Const(Const::Nil)
            }
            HK::IsMember { value, members } if self.l.abstract_class(value.ty).is_some() => {
                // Which subclass: the value's vtable is one of theirs.
                let all = self.l.hir.union_members(value.ty);
                let vts: Vec<u32> = members
                    .iter()
                    .map(|&m| self.vtable(all[m], value.ty))
                    .collect();
                let op = self.operand(value, Use::Borrow);
                self.temp_of(Rvalue::IsMember(op, vts), e.ty, span)
            }
            HK::IsMember { value, members } => {
                let Some(ms) = self.tested(value.ty, members) else {
                    // Its members became one type: always that member,
                    // but for a nil, which is `T?`'s `Nil`, not its `T`.
                    let _ = self.value(value);
                    let is = !members.is_empty() && !self.only_nil(value.ty, members);
                    return Val::Const(Const::Bool(is));
                };
                let op = self.operand(value, Use::Borrow);
                self.temp_of(Rvalue::IsMember(op, ms), e.ty, span)
            }
            HK::Convert(inner) => self.convert(inner, e.ty, span),
            HK::Proc { captures, .. } => self.proc_value(e, captures, span),
            HK::Scope { .. } => self.scope_block(e, span),
            HK::Spawn { .. } => self.spawn_value(e, span),
            HK::SizeOf(t) => {
                let ty = self.ty(*t);
                let (size, _) = self.l.out.c_size_align(&ty);
                Val::Const(Const::Int(i128::from(size), Prim::Int64))
            }
            HK::PointerOf(_) | HK::ArrayPointer(_) => {
                unreachable!("only an argument of a C call")
            }
            HK::ParMap {
                array, captures, ..
            } => {
                let hir_locals = self.scopes[self.lex].hir_locals;
                let mut ops = Vec::new();
                for c in captures {
                    let place = self.local(*c);
                    let ty = self.place_ty(&place);
                    let name = hir_locals[c.0 as usize].name.clone();
                    self.thread_check(
                        false,
                        &ty,
                        &format!("`par_map`'s block can't share `{name}`"),
                        "read it before the call, or give the block what it holds instead",
                        span,
                    );
                    ops.push(self.adapt(Val::Place(place), Use::Borrow, span));
                }
                let aty = self.ty(array.ty);
                if let Ty::Array(elem) = &aty {
                    self.thread_check(
                        false,
                        elem,
                        "`par_map` can't share the elements",
                        "the block reads them from several threads",
                        span,
                    );
                }
                let rty = self.ty(e.ty);
                if let Ty::Array(r) = &rty {
                    self.thread_check(
                        true,
                        r,
                        "`par_map`'s block can't return this",
                        "its values move to the calling fiber",
                        span,
                    );
                }
                let a = self.operand(array, Use::Borrow);
                let id = self.queue_fiber_fn(e, span);
                self.temp_of(Rvalue::ParMap(id, ops, a), e.ty, span)
            }
            HK::Detach { captures, .. } => {
                let hir_locals = self.scopes[self.lex].hir_locals;
                let mut ops = Vec::new();
                // Moved in, and kept on the heap: the fiber outlives arenas.
                self.at_region(0, span, |b| {
                    for c in captures {
                        let place = b.local(*c);
                        let ty = b.place_ty(&place);
                        let name = hir_locals[c.0 as usize].name.clone();
                        b.thread_check(
                            true,
                            &ty,
                            &format!("can't move `{name}` into a detached fiber"),
                            "make it inside the fiber instead",
                            span,
                        );
                        let op = b.capture(*c, place, span);
                        b.check_escape(&op, span);
                        ops.push(op);
                    }
                });
                let id = self.queue_fiber_fn(e, span);
                self.push(Statement::Detach(id, ops), span);
                Val::Const(Const::Nil)
            }
            HK::Wait(h) => {
                let op = self.operand(h, Use::Consume);
                self.temp_of(Rvalue::Wait(op), e.ty, span)
            }
            HK::Join(h) => {
                let op = self.operand(h, Use::Borrow);
                self.temp_of(Rvalue::Call(Callee::Sched("join"), vec![op]), e.ty, span)
            }
            HK::Super(call) => {
                // The parent's method itself: no dispatch.
                let HK::Call {
                    func,
                    recv,
                    args,
                    targs,
                    ..
                } = &call.kind
                else {
                    return self.value(call);
                };
                let ltargs: Vec<LTy> = targs.iter().map(|t| self.lty(*t)).collect();
                self.call_resolved(*func, ltargs, recv.as_deref(), args, call.ty, span)
            }
            HK::ProcCall {
                recv,
                args,
                catching,
            } => {
                let Ty::Dyn(d) = self.ty(recv.ty) else {
                    unreachable!("a proc is an interface value")
                };
                let hir::Ty::Proc(p) = recv.ty else {
                    unreachable!("a proc")
                };
                let muts = &self.l.hir.procs[p.0 as usize].muts;
                let mut ops = vec![self.operand(recv, Use::Borrow)];
                let callee = if self.check {
                    Callee::Check
                } else if *catching {
                    // The value is the proc's or a `Panic` (SPEC §7).
                    let Ty::Union(ms) = self.ty(e.ty) else {
                        unreachable!("`call_catching`'s value is a union")
                    };
                    let panic = ms
                        .iter()
                        .find_map(|m| match m {
                            Ty::Struct(s) if self.l.out.structs[*s as usize].name == "Panic" => {
                                Some(*s)
                            }
                            _ => None,
                        })
                        .expect("`call_catching`'s value includes `Panic`");
                    Callee::DynCatch(d, panic)
                } else {
                    Callee::Dyn(d, 0)
                };
                // A proc may keep what it's given where its captures live,
                // outside any arena block here (see `may_share`).
                self.at_region(0, span, |b| {
                    for (a, m) in args.iter().zip(muts) {
                        let u = if *m { Use::Mutate } else { Use::Borrow };
                        ops.push(b.operand(a, u));
                    }
                    b.temp_of(Rvalue::Call(callee, ops), e.ty, span)
                })
            }
            HK::Dyn(inner) if self.check => self.value(inner),
            HK::Dyn(inner) => {
                // Kept: moved into a box.
                let ity = self.ty(inner.ty);
                self.dyn_check(&ity, span);
                let op = self.operand(inner, Use::Consume);
                let vt = self.vtable(inner.ty, e.ty);
                self.temp_of(Rvalue::Dyn(vt, op), e.ty, span)
            }
            HK::ArrayLit(values) if matches!(self.ty(e.ty), Ty::StaticArray(..)) => {
                let ops = values
                    .iter()
                    .map(|v| self.operand(v, Use::Consume))
                    .collect();
                self.temp_of(Rvalue::StaticArray(ops), e.ty, span)
            }
            HK::ArrayLit(values) => {
                let elem = match self.ty(e.ty) {
                    Ty::Array(t) => *t,
                    other => other,
                };
                let ops = values
                    .iter()
                    .map(|v| self.operand(v, Use::Consume))
                    .collect();
                self.temp_of(Rvalue::Array(elem, ops), e.ty, span)
            }
            HK::Const(c) => {
                // Lent, not owned: not dropped, and keeping it needs `.clone`.
                let ty = self.ty(e.ty);
                let t = self.add_local(LocalDecl {
                    name: Some(self.l.hir.consts[c.0 as usize].name.clone()),
                    span: None,
                    source: None,
                    binding: false,
                    ty,
                    kind: LocalKind::Lent,
                });
                self.push(
                    Statement::Assign(Place::local(t), Rvalue::Global(c.0)),
                    span,
                );
                let mut p = Place::local(t);
                p.lent = true;
                Val::Place(p)
            }
            HK::If { cond, then, els } => {
                if let Some(yes) = self.known_condition(cond) {
                    return match (yes, els) {
                        (true, _) => self.value(then),
                        (false, Some(x)) => self.value(x),
                        (false, None) => Val::Const(Const::Nil),
                    };
                }
                let ty = self.ty(e.ty);
                let result = self.temp(ty);
                let base = self.extended.len();
                let c = (!short_circuits(cond)).then(|| self.condition(cond));
                let then_b = self.new_block(span);
                let else_b = self.new_block(span);
                let join = self.new_block(span);
                let kept = match c {
                    Some((c, kept)) => {
                        self.set_term(Terminator::If(c, then_b, else_b), span);
                        kept
                    }
                    None => self
                        .condition_jumps(cond, then_b, else_b, span)
                        .unwrap_or_default(),
                };
                self.extended.extend(kept);
                self.switch_to(then_b);
                let v = self.operand(then, Use::Consume);
                self.push(
                    Statement::Assign(Place::local(result), Rvalue::Use(v)),
                    then.span,
                );
                self.set_term(Terminator::Goto(join), span);
                self.switch_to(else_b);
                let v = match els {
                    Some(x) => self.operand(x, Use::Consume),
                    None => Operand::Const(Const::Nil),
                };
                self.push(
                    Statement::Assign(Place::local(result), Rvalue::Use(v)),
                    span,
                );
                self.set_term(Terminator::Goto(join), span);
                self.switch_to(join);
                // The condition's kept temporaries end with the statement:
                // after every branch, an `elsif`'s too (SPEC §4, Q23a).
                let kept = self.extended.split_off(base);
                self.drop_kept(&kept, cond.span);
                Val::Place(Place::local(result))
            }
            HK::While { cond, body } => {
                let header = self.new_block(span);
                let body_b = self.new_block(span);
                let exit = self.new_block(span);
                self.set_term(Terminator::Goto(header), span);
                self.switch_to(header);
                let kept = match self.condition_jumps(cond, body_b, exit, span) {
                    Some(kept) => kept,
                    None => {
                        let (c, kept) = self.condition(cond);
                        self.set_term(Terminator::If(c, body_b, exit), span);
                        kept
                    }
                };
                // Temporaries a binding is lent from live through each pass
                // (SPEC §4, Q23a): dropped where the pass ends (the end of
                // the body and `next` go through `latch`) and after the loop.
                let cont = if kept.is_empty() {
                    header
                } else {
                    self.new_block(span)
                };
                self.switch_to(body_b);
                let base = self.extended.len();
                self.scopes[self.lex].loops.push((cont, exit, base));
                self.statement(body);
                self.scopes[self.lex].loops.pop();
                self.set_term(Terminator::Goto(cont), span);
                if !kept.is_empty() {
                    self.switch_to(cont);
                    self.drop_kept(&kept, cond.span);
                    self.set_term(Terminator::Goto(header), span);
                }
                self.switch_to(exit);
                self.drop_kept(&kept, cond.span);
                Val::Const(Const::Nil)
            }
            HK::Block(stmts) => {
                let Some((last, rest)) = stmts.split_last() else {
                    return Val::Const(Const::Nil);
                };
                // `line.split(" ")[1]? || ""`: the value is copied while
                // the call's result it's lent from is still there, so that
                // result is dropped with the statement this is part of.
                let string = self.l.hir.prim(hir::Prim::String);
                if let ([setup], HK::If { then, .. }) = (rest, &last.kind)
                    && then.ty == string
                    && let HK::Assign(tmp, from) = &setup.kind
                    && self.scopes[self.lex].hir_locals[tmp.0 as usize]
                        .name
                        .starts_with('%')
                    && self.scopes[self.lex].views[tmp.0 as usize]
                    && self.lends(from)
                    && self.lent_by_call(from)
                {
                    self.lend_name(*tmp, from, setup.span);
                    return self.value(last);
                }
                for s in rest {
                    self.statement(s);
                }
                // A block whose value is discarded is Nil, whatever its last
                // statement's type.
                let nil = self.l.hir.prim(hir::Prim::Nil);
                if e.ty == nil && last.ty != nil {
                    self.statement(last);
                    return Val::Const(Const::Nil);
                }
                self.value(last)
            }
            HK::And(a, b) | HK::Or(a, b) => {
                let is_and = matches!(e.kind, HK::And(..));
                let result = self.temp(Ty::Prim(Prim::Bool));
                let l = self.operand(a, Use::Borrow);
                self.push(
                    Statement::Assign(Place::local(result), Rvalue::Use(l)),
                    a.span,
                );
                let rhs_b = self.new_block(span);
                let join = self.new_block(span);
                let cond = Operand::Copy(Place::local(result));
                self.set_term(
                    if is_and {
                        Terminator::If(cond, rhs_b, join)
                    } else {
                        Terminator::If(cond, join, rhs_b)
                    },
                    span,
                );
                self.switch_to(rhs_b);
                let r = self.operand(b, Use::Borrow);
                self.push(
                    Statement::Assign(Place::local(result), Rvalue::Use(r)),
                    b.span,
                );
                self.set_term(Terminator::Goto(join), span);
                self.switch_to(join);
                Val::Place(Place::local(result))
            }
            HK::Not(x) => {
                let v = self.operand(x, Use::Borrow);
                self.temp_of(Rvalue::Not(v), e.ty, span)
            }
            HK::Return(v) => {
                if let Some(x) = v {
                    self.returned(x);
                }
                // Returned values outlive every arena block in this body.
                let base = self.scopes[self.lex].arena_base;
                let op = match v {
                    Some(x) => self.at_region(base, span, |b| b.operand(x, Use::Consume)),
                    None => Operand::Const(Const::Nil),
                };
                for _ in base..self.arena_depth {
                    self.push(Statement::ArenaLeave, span);
                }
                let op = match self.fiber_errs.clone() {
                    Some((ty, errs)) if self.scopes[self.lex].ret.is_none() => {
                        let rty = self.ty(ty);
                        let r = self.temp(rty);
                        self.push(Statement::Assign(Place::local(r), Rvalue::Use(op)), span);
                        self.fail_if_error(Place::local(r), ty, &errs, span);
                        Operand::Move(Place::local(r), span)
                    }
                    _ => op,
                };
                self.ret(op, span);
                Val::Const(Const::Nil)
            }
            HK::Arena { arena, body } => self.arena_block(arena.as_deref(), body, e.ty, span),
            HK::Break {
                value: _,
                block: false,
            }
            | HK::Next {
                value: _,
                block: false,
            } => {
                let (cont, brk, base) = *self.scopes[self.lex]
                    .loops
                    .last()
                    .expect("checked: inside a loop");
                let target = if matches!(e.kind, HK::Break { .. }) {
                    brk
                } else {
                    cont
                };
                // Leaving `if` statements inside the loop: their kept
                // temporaries end here (SPEC §4, Q23a).
                let kept = self.extended[base.min(self.extended.len())..].to_vec();
                self.drop_kept(&kept, span);
                self.terminate(Terminator::Goto(target), span);
                Val::Const(Const::Nil)
            }
            HK::Next { value, block: true } => {
                let run = self.runs.last().expect("checked: inside a block");
                let ((res, after), base) = (run.next, run.extended);
                match (value, res) {
                    (Some(v), Some(r)) => {
                        let op = self.operand(v, Use::Consume);
                        self.push(Statement::Assign(Place::local(r), Rvalue::Use(op)), span);
                    }
                    (Some(v), None) => self.statement(v),
                    (None, _) => {}
                }
                let kept = self.extended[base.min(self.extended.len())..].to_vec();
                self.drop_kept(&kept, span);
                self.terminate(Terminator::Goto(after), span);
                Val::Const(Const::Nil)
            }
            HK::Break { value, block: true } => {
                let (res, after, scope) = self.runs.last().expect("checked: inside a block").call;
                let op = match value {
                    Some(v) => self.operand(v, Use::Consume),
                    None => Operand::Const(Const::Nil),
                };
                self.push(Statement::Assign(Place::local(res), Rvalue::Use(op)), span);
                self.hand_back(scope, span);
                self.drop_from(scope, DropReason::Exit, span);
                self.terminate(Terminator::Goto(after), span);
                Val::Const(Const::Nil)
            }
            HK::Yield(args, muts) => self.yield_to(args, muts, e.ty, span),
        }
    }

    /// A value converted to a union type: a member is wrapped; a union is
    /// re-tagged, one branch per member it can hold (flow typing proved
    /// the target has a place for each).
    fn convert(&mut self, inner: &'p hir::Expr, to: hir::Ty, span: rain_diagnostics::Span) -> Val {
        // A type parameter narrowed to what it stands for: when that's one
        // member of the concrete union (a plain type or an enum), it's read
        // in place; when it's several (`T` a `P?`), it's converted below.
        if self.l.hir.is_union(inner.ty)
            && let Some(i) = self
                .l
                .hir
                .union_members(inner.ty)
                .iter()
                .position(|m| *m == to)
            && self.member(inner.ty, i).is_some()
        {
            let p = self.place_or_temp(inner);
            return Val::Place(self.field_place(p, inner.ty, i));
        }
        let target = self.ty(to);
        let Ty::Union(targets) = target.clone() else {
            return self.value(inner);
        };
        let source = self.ty(inner.ty);
        // A `T?` known not to be nil, with `T` itself a `P?`: one type.
        if source == target {
            return self.value(inner);
        }
        // A member of the target (a plain value, or a whole enum inside a
        // union): wrapped.
        if let Some(j) = targets.iter().position(|t| *t == source) {
            let op = self.operand(inner, Use::Consume);
            return self.temp_of(Rvalue::Variant(target, j as u32, op), to, span);
        }
        let Ty::Union(sources) = source.clone() else {
            // A variant into a union holding its enum: wrapped as the enum
            // first.
            let op = self.operand(inner, Use::Consume);
            let (j, op) = self.nest(&targets, &source, op, span);
            return self.temp_of(Rvalue::Variant(target, j, op), to, span);
        };
        let v = self.place_or_temp(inner);
        let result = self.temp(target.clone());
        let join = self.new_block(span);
        let usable: Vec<(usize, u32)> = sources
            .iter()
            .enumerate()
            .filter_map(|(i, s)| {
                targets
                    .iter()
                    .position(|t| t == s || matches!(t, Ty::Union(ms) if ms.contains(s)))
                    .map(|j| (i, j as u32))
            })
            .collect();
        for (k, &(i, j)) in usable.iter().enumerate() {
            let last = k + 1 == usable.len();
            let next = (!last).then(|| self.new_block(span));
            if let Some(next) = next {
                let is = self.temp(Ty::Prim(Prim::Bool));
                self.push(
                    Statement::Assign(
                        Place::local(is),
                        Rvalue::IsMember(Operand::Ref(v.clone()), vec![i as u32]),
                    ),
                    span,
                );
                let here = self.new_block(span);
                self.set_term(
                    Terminator::If(Operand::Copy(Place::local(is)), here, next),
                    span,
                );
                self.switch_to(here);
            }
            let member = self.adapt(Val::Place(v.field(i as u32)), Use::Consume, span);
            let (j, member) = if targets[j as usize] == sources[i] {
                (j, member)
            } else {
                self.nest(&targets, &sources[i], member, span)
            };
            self.push(
                Statement::Assign(
                    Place::local(result),
                    Rvalue::Variant(target.clone(), j, member),
                ),
                span,
            );
            self.set_term(Terminator::Goto(join), span);
            if let Some(next) = next {
                self.switch_to(next);
            }
        }
        if usable.is_empty() {
            self.set_term(Terminator::Goto(join), span);
        }
        self.switch_to(join);
        Val::Place(Place::local(result))
    }

    /// One member's branch of a union's method (`Lowerer::union_fn`):
    /// `self` holds member `k`, of type `m`; the value goes in `result`.
    #[allow(clippy::too_many_arguments)]
    fn union_arm(
        &mut self,
        op: &str,
        m: LTy,
        k: u32,
        s: Local,
        other: Option<Local>,
        result: Local,
        uty: &Ty,
        span: rain_diagnostics::Span,
    ) {
        let part = |b: &Self, l: Local| {
            let p = Place::local(l).field(k);
            let ty = b.place_ty(&p);
            if b.is_copy(&ty) {
                Operand::Copy(p)
            } else {
                Operand::Ref(p)
            }
        };
        let mine = part(self, s);
        let out = Place::local(result);
        match op {
            "clone" => {
                let f = self.l.member_helper("union_member_clone", m.clone());
                let mty = self.l.mir_ty(&m);
                let c = self.temp(mty);
                self.push(
                    Statement::Assign(Place::local(c), Rvalue::Call(Callee::Fn(f), vec![mine])),
                    span,
                );
                let v = self.adapt(Val::Place(Place::local(c)), Use::Consume, span);
                self.push(
                    Statement::Assign(out, Rvalue::Variant(uty.clone(), k, v)),
                    span,
                );
            }
            "inspect" => {
                let f = self.l.member_helper("union_member_inspect", m);
                self.push(
                    Statement::Assign(out, Rvalue::Call(Callee::Fn(f), vec![mine])),
                    span,
                );
            }
            "hash" => {
                let f = self.l.member_helper("union_member_hash", m);
                let h = Place::local(other.expect("a hasher"));
                self.push(
                    Statement::Assign(
                        out,
                        Rvalue::Call(
                            Callee::Fn(f),
                            vec![
                                mine,
                                Operand::Const(Const::Int(k as i128, Prim::Int64)),
                                Operand::RefMut(h),
                            ],
                        ),
                    ),
                    span,
                );
            }
            _ => {
                // `==`: equal only when `other` holds the same member.
                let o = other.expect("the other value");
                let is = self.temp(Ty::Prim(Prim::Bool));
                self.push(
                    Statement::Assign(
                        Place::local(is),
                        Rvalue::IsMember(Operand::Ref(Place::local(o)), vec![k]),
                    ),
                    span,
                );
                let same = self.new_block(span);
                let differ = self.new_block(span);
                let done = self.new_block(span);
                self.set_term(
                    Terminator::If(Operand::Copy(Place::local(is)), same, differ),
                    span,
                );
                self.switch_to(same);
                let f = self.l.member_helper("union_member_eq", m);
                let theirs = part(self, o);
                self.push(
                    Statement::Assign(out.clone(), Rvalue::Call(Callee::Fn(f), vec![mine, theirs])),
                    span,
                );
                self.set_term(Terminator::Goto(done), span);
                self.switch_to(differ);
                self.push(
                    Statement::Assign(out, Rvalue::Use(Operand::Const(Const::Bool(false)))),
                    span,
                );
                self.set_term(Terminator::Goto(done), span);
                self.switch_to(done);
            }
        }
    }

    /// A place converted to union type `to` for a borrowing parameter:
    /// lent rather than moved (SPEC §5). The union is a `Lent` local whose
    /// source is the place, so the place can't change in the same call
    /// (E0313), and it is never dropped. `None` when the value isn't a place
    /// of a type that needs this (copy types are copied, as before), or
    /// the conversion isn't a plain wrap or re-tag; it's then converted.
    fn lend_convert(
        &mut self,
        inner: &'p hir::Expr,
        to: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Option<Operand> {
        let target = self.ty(to);
        let Ty::Union(targets) = target.clone() else {
            return None;
        };
        let source = self.ty(inner.ty);
        if self.is_copy(&source) {
            return None;
        }
        // Where each member of the source goes in the target.
        let plan: Vec<(Option<u32>, u32)> = match targets.iter().position(|t| *t == source) {
            Some(j) => vec![(None, j as u32)],
            None => {
                let Ty::Union(sources) = &source else {
                    return None;
                };
                let mut plan = Vec::new();
                for (i, m) in sources.iter().enumerate() {
                    match targets.iter().position(|t| t == m) {
                        Some(j) => plan.push((Some(i as u32), j as u32)),
                        None if targets
                            .iter()
                            .any(|t| matches!(t, Ty::Union(ms) if ms.contains(m))) =>
                        {
                            return None;
                        }
                        // Flow typing ruled it out (the nil of a `T?`), as
                        // in `convert`.
                        None => {}
                    }
                }
                if plan.is_empty() {
                    return None;
                }
                plan
            }
        };
        let p = self.place_of(inner)?;
        let mut src = p.clone();
        src.writable = false;
        let t = self.add_local(LocalDecl {
            name: None,
            span: None,
            source: Some(src),
            binding: false,
            ty: target.clone(),
            kind: LocalKind::Lent,
        });
        let join = self.new_block(span);
        for (k, &(i, j)) in plan.iter().enumerate() {
            let last = k + 1 == plan.len();
            let next = match i {
                Some(i) if !last => {
                    let is = self.temp(Ty::Prim(Prim::Bool));
                    self.push(
                        Statement::Assign(
                            Place::local(is),
                            Rvalue::IsMember(Operand::Ref(p.clone()), vec![i]),
                        ),
                        span,
                    );
                    let here = self.new_block(span);
                    let next = self.new_block(span);
                    self.set_term(
                        Terminator::If(Operand::Copy(Place::local(is)), here, next),
                        span,
                    );
                    self.switch_to(here);
                    Some(next)
                }
                _ => None,
            };
            let part = match i {
                Some(i) => p.field(i),
                None => p.clone(),
            };
            let ty = self.place_ty(&part);
            let op = if self.is_copy(&ty) {
                Operand::Copy(part)
            } else {
                Operand::Ref(part)
            };
            self.push(
                Statement::Assign(Place::local(t), Rvalue::Variant(target.clone(), j, op)),
                span,
            );
            self.set_term(Terminator::Goto(join), span);
            if let Some(next) = next {
                self.switch_to(next);
            }
        }
        self.switch_to(join);
        Some(Operand::Ref(Place::local(t)))
    }

    /// A value of type `member` wrapped as the member of `targets` (an
    /// enum's union) that holds it; returns that member's index and the
    /// wrapped value.
    fn nest(
        &mut self,
        targets: &[Ty],
        member: &Ty,
        op: Operand,
        span: rain_diagnostics::Span,
    ) -> (u32, Operand) {
        let Some(j) = targets
            .iter()
            .position(|t| matches!(t, Ty::Union(ms) if ms.contains(member)))
        else {
            return (0, op);
        };
        let inner = targets[j].clone();
        let Ty::Union(ms) = &inner else {
            unreachable!()
        };
        let k = ms.iter().position(|m| m == member).expect("found") as u32;
        let t = self.temp(inner.clone());
        self.push(
            Statement::Assign(Place::local(t), Rvalue::Variant(inner, k, op)),
            span,
        );
        (j as u32, Operand::Move(Place::local(t), span))
    }

    /// The MIR member index of member `index` of union type `ut` (checked
    /// indices follow the checked union's order; the concrete union may
    /// order or merge members differently), or `None` when the concrete
    /// type isn't a union at all (generic members that became the same).
    fn member(&mut self, ut: hir::Ty, index: usize) -> Option<u32> {
        let members = self.l.hir.union_members(ut);
        let m = self.lty(members[index]);
        match self.lty(ut) {
            LTy::Named(id) if self.l.hir.ty(id).kind == hir::TypeKind::Enum => Some(index as u32),
            LTy::Union(ms) => ms.iter().position(|x| *x == m).map(|i| i as u32),
            _ => None,
        }
    }

    /// The MIR members that say a value of the union `ut` is one of its
    /// checked members `wanted`, or `None` when its concrete type has only
    /// one. A type parameter may stand for a union, whose
    /// members are then members of the whole (`T?` with `T` a `P?` is
    /// `P | Nil`), so one checked member can be several of them. The nil of
    /// a `T?` counts as its `Nil`, never as its `T`: `while x = it.next!`
    /// ends at a nil whatever `T` is, and `x.nil?` is its opposite
    /// (SPEC §14, "Iterators").
    fn tested(&mut self, ut: hir::Ty, wanted: &[usize]) -> Option<Vec<u32>> {
        if !self.several(ut) {
            return None;
        }
        let nil = self.l.nil();
        let nil_is_other = self.nil_is_other(ut, wanted);
        let members = self.l.hir.union_members(ut);
        let whole = match self.lty(ut) {
            LTy::Union(ms) => ms,
            _ => return Some(wanted.iter().map(|&i| i as u32).collect()),
        };
        let mut out = Vec::new();
        for &w in wanted {
            let parts = match self.lty(members[w]) {
                LTy::Union(ms) => ms,
                m => vec![m],
            };
            for m in parts {
                if m == nil && nil_is_other {
                    continue;
                }
                if let Some(i) = whole.iter().position(|x| *x == m)
                    && !out.contains(&(i as u32))
                {
                    out.push(i as u32);
                }
            }
        }
        Some(out)
    }

    /// Whether `Nil` is written among the members of the union `ut`, and
    /// not among those `wanted`.
    fn nil_is_other(&self, ut: hir::Ty, wanted: &[usize]) -> bool {
        let nil = self.l.nil();
        self.l
            .hir
            .union_members(ut)
            .iter()
            .enumerate()
            .any(|(i, m)| {
                !matches!(m, hir::Ty::Param(_)) && !wanted.contains(&i) && self.lty(*m) == nil
            })
    }

    /// Whether a union whose members all became `Nil` (`T?` with `T` a
    /// `Nil`) is asked for another member than its own `Nil`.
    fn only_nil(&self, ut: hir::Ty, wanted: &[usize]) -> bool {
        self.lty(ut) == self.l.nil() && self.nil_is_other(ut, wanted)
    }

    /// Whether a call to `func` with result type `ty` is an iterator
    /// adapter: an iterator's method that takes it and returns another.
    fn chain_adapter(&self, func: hir::FuncId, ty: hir::Ty) -> bool {
        let hir = self.l.hir;
        matches!(hir.func(func).owner, Owner::Instance(t) if hir.is_iterator_type(t))
            && hir.takes_self(func)
            && hir.is_iterator(ty)
    }

    /// Whether a call to `func` with result type `ty` uses an iterator chain
    /// up: an iterator's method that returns something else (`to_a`,
    /// `each { }`, `next!`).
    fn chain_end(&self, func: hir::FuncId, ty: hir::Ty) -> bool {
        let hir = self.l.hir;
        matches!(hir.func(func).owner, Owner::Instance(t) if hir.is_iterator_type(t))
            && !hir.is_iterator(ty)
    }

    /// Marks the blocks the adapters of a chain keep, from the receiver and
    /// arguments of the call that uses it up, as borrowing (SPEC §8).
    fn mark_chain(&mut self, recv: Option<&'p hir::Expr>, args: &'p [Option<hir::Expr>]) {
        for a in args.iter().flatten() {
            self.mark_link(a);
        }
        if let Some(r) = recv {
            self.mark_link(r);
        }
    }

    fn mark_link(&mut self, e: &'p hir::Expr) {
        match &e.kind {
            HK::Proc { .. } => {
                self.borrowing.insert(e as *const hir::Expr);
            }
            HK::Call {
                func, recv, args, ..
            } if self.chain_adapter(*func, e.ty) => self.mark_chain(recv.as_deref(), args),
            _ => {}
        }
    }

    /// Something an iterator chain borrows until it's used up: read again
    /// there (`Statement::Hold`).
    fn hold(&mut self, op: Operand) {
        if let Some(c) = self.chains.last_mut() {
            c.push(op);
        }
    }

    /// A lent copy of `place` for an iterator chain, which keeps `place`
    /// from changing or moving until the chain is used up (E0313).
    fn chain_lend(&mut self, place: &Place, span: rain_diagnostics::Span) {
        let ty = self.place_ty(place);
        let mut src = place.clone();
        src.lent = false;
        src.writable = false;
        let anchor = self.add_local(LocalDecl {
            name: Some("%chain".into()),
            span: None,
            source: Some(src),
            binding: false,
            ty,
            kind: LocalKind::Lent,
        });
        self.push(
            Statement::Assign(
                Place::local(anchor),
                Rvalue::Use(Operand::Ref(place.clone())),
            ),
            span,
        );
        self.hold(Operand::Ref(Place::local(anchor)));
        // A place that's itself lent (an element, a condition's binding)
        // keeps what it's lent from too, while it's read.
        self.hold(Operand::Ref(place.clone()));
    }

    #[allow(clippy::too_many_arguments)]
    fn call(
        &mut self,
        func: hir::FuncId,
        recv: Option<&'p hir::Expr>,
        args: &'p [Option<hir::Expr>],
        targs: &[hir::Ty],
        block: Option<&'p hir::BlockArg>,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        if !self.chain_end(func, ty) {
            return self.call_inner(func, recv, args, targs, block, ty, span);
        }
        self.mark_chain(recv, args);
        self.chains.push(Vec::new());
        let v = self.call_inner(func, recv, args, targs, block, ty, span);
        let held = self.chains.pop().unwrap_or_default();
        if !held.is_empty() {
            self.push(Statement::Hold(held), span);
        }
        v
    }

    #[allow(clippy::too_many_arguments)]
    fn call_inner(
        &mut self,
        func: hir::FuncId,
        recv: Option<&'p hir::Expr>,
        args: &'p [Option<hir::Expr>],
        targs: &[hir::Ty],
        block: Option<&'p hir::BlockArg>,
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let hir = self.l.hir;
        let f = hir.func(func);
        let ltargs: Vec<LTy> = targs.iter().map(|t| self.lty(*t)).collect();
        if let Some(b) = block {
            // An interface's method that yields, called on a generic
            // receiver: the concrete type's method is inlined, as any
            // other method that yields.
            let (f2, t2) = self.yield_dispatch(func, &ltargs).unwrap_or((func, ltargs));
            return self.inline(f2, t2, recv, args, b, ty, span);
        }
        // An interface's method runs the concrete type's own method when it
        // has one, else the interface's default.
        if let Owner::Instance(t) = f.owner
            && let Some(s) = hir.ty(t).self_param
        {
            let genv: Env = hir
                .generic_params(func)
                .into_iter()
                .zip(ltargs.iter().cloned())
                .collect();
            if let Some(st) = genv.get(&s)
                && !matches!(st, LTy::Opaque(_))
                && !self.l.is_dyn(st)
                && let Some((f2, t2)) = self.dispatch(st, &f.name, f.params.len(), func)
            {
                let getter = matches!(hir.func(f2).body, FuncBody::Getter(_));
                let v = self.call_resolved(f2, t2, recv, args, ty, span);
                // Through an interface the caller owns the result, so a
                // getter's lent field is copied (SPEC §5).
                return if getter {
                    self.owned_copy(v, ty, span)
                } else {
                    v
                };
            }
        }
        self.call_resolved(func, ltargs, recv, args, ty, span)
    }

    /// The concrete method an interface's method `func` (with generic
    /// arguments `ltargs`) runs, when its `Self` is a known concrete type.
    fn yield_dispatch(
        &mut self,
        func: hir::FuncId,
        ltargs: &[LTy],
    ) -> Option<(hir::FuncId, Vec<LTy>)> {
        let hir = self.l.hir;
        let f = hir.func(func);
        let Owner::Instance(t) = f.owner else {
            return None;
        };
        let s = hir.ty(t).self_param?;
        let genv: Env = hir
            .generic_params(func)
            .into_iter()
            .zip(ltargs.iter().cloned())
            .collect();
        let st = genv.get(&s)?;
        if matches!(st, LTy::Opaque(_)) || self.l.is_dyn(st) {
            return None;
        }
        self.dispatch(st, &f.name, f.params.len(), func)
    }

    /// A lent value as one the caller owns: copy types as they are, a
    /// `String` cloned (the checker allows nothing else, E0507).
    fn owned_copy(&mut self, v: Val, ty: hir::Ty, span: rain_diagnostics::Span) -> Val {
        let mty = self.ty(ty);
        if mty != Ty::Prim(Prim::String) {
            return v;
        }
        let op = self.adapt(v, Use::Borrow, span);
        self.temp_of(
            Rvalue::Call(Callee::Intrinsic(Prim::String, "clone"), vec![op]),
            ty,
            span,
        )
    }

    /// The method a call to interface method `orig` runs on a value of
    /// concrete type `st`: the type's own method of that name and arity,
    /// or for an abstract method, the default from an interface it
    /// includes. `None` keeps `orig` (a default the type doesn't override).
    fn dispatch(
        &mut self,
        st: &LTy,
        name: &str,
        arity: usize,
        orig: hir::FuncId,
    ) -> Option<(hir::FuncId, Vec<LTy>)> {
        let hir = self.l.hir;
        let (id, args) = match st {
            LTy::Named(id) => (*id, Vec::new()),
            LTy::App(id, a) => (*id, a.clone()),
            _ => return None,
        };
        let td = hir.ty(id);
        // `count` and `count { ... }` have the same arity: match whether
        // the method yields too.
        let yields = hir.func(orig).block.is_some();
        if let Some(own) = td.methods.get(name).and_then(|v| {
            v.iter().copied().find(|f| {
                hir.func(*f).params.len() == arity && hir.func(*f).block.is_some() == yields
            })
        }) {
            return Some((own, args));
        }
        if !matches!(hir.func(orig).body, FuncBody::Abstract) {
            return inherited(hir, id, orig).map(|f| (f, vec![st.clone()]));
        }
        let env: Env = td.params.iter().copied().zip(args).collect();
        for inc in &td.includes {
            let li = self.l.lty(*inc, &env);
            let (m, margs) = match li {
                LTy::Named(m) => (m, Vec::new()),
                LTy::App(m, a) => (m, a),
                _ => continue,
            };
            if let Some(def) = hir.ty(m).methods.get(name).and_then(|v| {
                v.iter().copied().find(|f| {
                    hir.func(*f).params.len() == arity
                        && hir.func(*f).block.is_some() == yields
                        && !matches!(hir.func(*f).body, FuncBody::Abstract)
                })
            }) {
                let mut targs = vec![st.clone()];
                targs.extend(margs);
                return Some((def, targs));
            }
        }
        None
    }

    fn call_resolved(
        &mut self,
        func: hir::FuncId,
        ltargs: Vec<LTy>,
        recv: Option<&'p hir::Expr>,
        args: &'p [Option<hir::Expr>],
        ty: hir::Ty,
        span: rain_diagnostics::Span,
    ) -> Val {
        let hir = self.l.hir;
        let f = hir.func(func);
        // A method of an abstract class called on one of its values: the
        // value's own implementation, through its vtable.
        if !self.check
            && matches!(
                f.body,
                FuncBody::Code(_) | FuncBody::Getter(_) | FuncBody::Missing
            )
            && let Some((d, slot)) = self
                .dyn_slot(func, &ltargs)
                .or_else(|| recv.and_then(|r| self.dyn_slot_on(func, r.ty)))
        {
            let mut ops = Vec::new();
            if let Some(r) = recv {
                let u = match self_kind_of(self.l.hir, func) {
                    ParamKind::Mut => Use::Mutate,
                    _ => Use::Borrow,
                };
                ops.push(self.operand(r, u));
            }
            // The value behind an interface may keep what the call makes
            // anywhere: outside any arena block here (see `may_share`).
            return self.at_region(0, span, |b| {
                for (i, a) in args.iter().enumerate() {
                    let u = match param_kind(f.params[i].mode) {
                        ParamKind::Own => Use::Consume,
                        ParamKind::Mut => Use::Mutate,
                        ParamKind::Read => Use::Borrow,
                    };
                    let op = match a {
                        Some(x) => b.operand(x, u),
                        None => match &f.params[i].default {
                            Some(d) => b.operand(d, u),
                            None => Operand::Const(Const::Nil),
                        },
                    };
                    ops.push(op);
                }
                b.temp_of(Rvalue::Call(Callee::Dyn(d, slot), ops), ty, span)
            });
        }
        match &f.body {
            FuncBody::Constructor(t) => {
                let fields = &hir.ty(*t).fields;
                // Defaults may name the struct's parameters: give them this
                // instance's type arguments while they're lowered.
                let saved = self.scopes[self.lex].env.clone();
                for (p, a) in hir.ty(*t).params.iter().zip(&ltargs) {
                    self.scopes[self.lex].env.insert(*p, a.clone());
                }
                let ops = args
                    .iter()
                    .enumerate()
                    .map(|(i, a)| match a {
                        Some(x) => self.operand(x, Use::Consume),
                        None => match &fields[i].default {
                            Some(d) => self.operand(d, Use::Consume),
                            None => Operand::Const(Const::Nil),
                        },
                    })
                    .collect();
                self.scopes[self.lex].env = saved;
                let s = self.l.struct_index(*t, ltargs.clone());
                let v = self.temp_of(Rvalue::Struct(s, ops), ty, span);
                // A type with an invariant checks it on each new value.
                if let (Some(&inv), Val::Place(p)) = (hir.invariants.get(t), &v) {
                    self.call_invariant(inv, Some(ltargs), p.clone(), span);
                }
                v
            }
            FuncBody::Getter(i) => {
                let mut p = self
                    .place_or_temp(recv.expect("getter has a receiver"))
                    .field(*i as u32);
                p.lent = true;
                p.writable = self.is_property(func, *i);
                Val::Place(p)
            }
            FuncBody::Setter(i) => {
                let base = self.place_or_temp(recv.expect("setter has a receiver"));
                let p = base.clone().field(*i as u32);
                // Made where the field lives, as `@field = value` is.
                let r = self.region_of(&p);
                let v = self.at_region(r, span, |b| {
                    b.operand(args[0].as_ref().expect("setter argument"), Use::Consume)
                });
                self.assign(p, Rvalue::Use(v), span);
                // A public setter keeps the type's invariant.
                if let Owner::Instance(t) = f.owner
                    && !f.private
                    && let Some(&inv) = hir.invariants.get(&t)
                {
                    self.call_invariant(inv, Some(ltargs), base, span);
                }
                Val::Const(Const::Nil)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Instance(t)
                    if hir.ty(t).name == "Hash" && Some(hir.ty(t).drop) == hir.core_drop) =>
            {
                self.hash_index(f, recv.expect("a receiver"), args, ltargs, ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Instance(t)
                    if hir.ty(t).name == "Deque" && Some(hir.ty(t).drop) == hir.core_drop) =>
            {
                self.deque_op(f, recv.expect("a receiver"), args, ltargs, ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Scheduler)) =>
            {
                let name = match f.name.as_str() {
                    "sleep" => "sleep",
                    "current" => "current",
                    "park" => "park",
                    "unpark" => "unpark",
                    "cancelled?" => "cancelled?",
                    other => unreachable!("unknown Scheduler method {other}"),
                };
                let ops = args
                    .iter()
                    .flatten()
                    .map(|a| self.operand(a, Use::Borrow))
                    .collect();
                self.temp_of(Rvalue::Call(Callee::Sched(name), ops), ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Instance(t) | Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Pointer))
                    || (f.name == "from_c"
                        && matches!(f.owner, Owner::Class(t)
                            if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::String))) =>
            {
                let name = PTR_OPS
                    .iter()
                    .find(|n| **n == f.name)
                    .copied()
                    .unwrap_or_else(|| unreachable!("unknown Pointer method {}", f.name));
                let mut ops = Vec::new();
                if let Some(r) = recv {
                    // `p.value = x` changes what it points at, not `p`.
                    ops.push(self.operand(r, Use::Borrow));
                }
                for a in args.iter().flatten() {
                    ops.push(self.operand(a, Use::Consume));
                }
                self.temp_of(Rvalue::Call(Callee::Ptr(name), ops), ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Instance(t) | Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Lock)) =>
            {
                let name = match f.name.as_str() {
                    "new" => "new",
                    "acquire" => "acquire",
                    "release" => "release",
                    "poisoned?" => "poisoned?",
                    "clear_poison" => "clear_poison",
                    other => unreachable!("unknown Lock method {other}"),
                };
                let ops = recv
                    .map(|r| self.operand(r, Use::Borrow))
                    .into_iter()
                    .collect();
                self.temp_of(Rvalue::Call(Callee::Lock(name), ops), ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Net)) =>
            {
                let name = NET_OPS
                    .iter()
                    .find(|n| **n == f.name)
                    .copied()
                    .unwrap_or_else(|| unreachable!("unknown Net method {}", f.name));
                // A `mut` parameter (`receive_from`'s buffer and address)
                // is lent for writing.
                let ops = args
                    .iter()
                    .enumerate()
                    .filter_map(|(i, a)| {
                        let u = if param_kind(f.params[i].mode) == ParamKind::Mut {
                            Use::Mutate
                        } else {
                            Use::Borrow
                        };
                        a.as_ref().map(|x| self.operand(x, u))
                    })
                    .collect();
                self.temp_of(Rvalue::Call(Callee::Net(name), ops), ty, span)
            }
            FuncBody::Intrinsic if prim_table_op(hir, f).is_some() => {
                let name = prim_table_op(hir, f).expect("checked").name;
                let mut ops = Vec::new();
                if let Some(r) = recv {
                    ops.push(self.operand(r, Use::Borrow));
                }
                for a in args.iter().flatten() {
                    ops.push(self.operand(a, Use::Borrow));
                }
                self.temp_of(Rvalue::Call(Callee::Os(name), ops), ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Os)) =>
            {
                let name = crate::os_op(&f.name)
                    .unwrap_or_else(|| unreachable!("unknown Os method {}", f.name))
                    .name;
                let ops = args
                    .iter()
                    .flatten()
                    .map(|a| self.operand(a, Use::Borrow))
                    .collect();
                self.temp_of(Rvalue::Call(Callee::Os(name), ops), ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Arena)) =>
            {
                self.temp_of(Rvalue::Call(Callee::ArenaNew, Vec::new()), ty, span)
            }
            FuncBody::Intrinsic if f.owner == Owner::Free && f.name == "replace" => {
                let mut it = args.iter().flatten();
                let target = it.next().expect("a place");
                let region = self.arg_region(target);
                let place = self.operand(target, Use::Mutate);
                // The new value is made where the place lives.
                self.at_region(region, span, |b| {
                    let value = b.operand(it.next().expect("a value"), Use::Consume);
                    b.temp_of(Rvalue::Call(Callee::Replace, vec![place, value]), ty, span)
                })
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Instance(t) | Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Atomic)) =>
            {
                let name = match f.name.as_str() {
                    "new" => "new",
                    "get" => "get",
                    "set" => "set",
                    "add" => "add",
                    "sub" => "sub",
                    "swap" => "swap",
                    "compare_and_set" => "compare_and_set",
                    other => unreachable!("unknown Atomic method {other}"),
                };
                let mut ops = Vec::new();
                if let Some(r) = recv {
                    ops.push(self.operand(r, Use::Borrow));
                }
                for a in args.iter().flatten() {
                    let u = if name == "new" {
                        Use::Consume
                    } else {
                        Use::Borrow
                    };
                    ops.push(self.operand(a, u));
                }
                self.temp_of(Rvalue::Call(Callee::Atomic(name), ops), ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Instance(t) | Owner::Class(t)
                    if matches!(hir.ty(t).kind,
                        hir::TypeKind::Primitive(hir::Prim::Shared | hir::Prim::Weak))) =>
            {
                self.shared_op(f, recv, args, ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Instance(t) | Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::StaticArray)) =>
            {
                self.static_array_op(f, recv, args, ty, span)
            }
            FuncBody::Intrinsic
                if matches!(f.owner, Owner::Instance(t) | Owner::Class(t)
                    if hir.ty(t).kind == hir::TypeKind::Primitive(hir::Prim::Array)) =>
            {
                self.array_op(
                    f,
                    recv.expect("array methods have a receiver"),
                    args,
                    ty,
                    span,
                )
            }
            FuncBody::Intrinsic => {
                let owner = match f.owner {
                    Owner::Instance(t) | Owner::Class(t) => match hir.ty(t).kind {
                        hir::TypeKind::Primitive(p) => prim(p),
                        _ => Prim::Nil,
                    },
                    Owner::Free => Prim::Nil,
                };
                let mut ops = Vec::new();
                if let Some(r) = recv {
                    // `String#<<` appends in place (and `clear!` empties
                    // it there); integer `<<` shifts.
                    let u = if owner == Prim::String && matches!(f.name.as_str(), "<<" | "clear!") {
                        Use::Mutate
                    } else {
                        Use::Borrow
                    };
                    ops.push(self.operand(r, u));
                }
                // `s << more` grows `s` where it lives.
                let region = match ops.first() {
                    Some(Operand::RefMut(p)) => self.region_of(p),
                    _ => self.window,
                };
                self.at_region(region, span, |b| {
                    for a in args.iter().flatten() {
                        ops.push(b.operand(a, Use::Borrow));
                    }
                    b.temp_of(
                        Rvalue::Call(Callee::Intrinsic(owner, intrinsic_name(&f.name)), ops),
                        ty,
                        span,
                    )
                })
            }
            FuncBody::Extern(e) => {
                // `pointerof(x)` and `array.to_unsafe` lend their variable or
                // array to C for writing.
                let ops = args
                    .iter()
                    .flatten()
                    .map(|a| match &a.kind {
                        HK::PointerOf(id) => Operand::RefMut(self.local(*id)),
                        HK::ArrayPointer(arr) => {
                            let p = self.place_or_temp(arr);
                            Operand::RefMut(p)
                        }
                        _ => self.operand(a, Use::Borrow),
                    })
                    .collect();
                let idx = self.l.extern_index(*e, f);
                self.temp_of(Rvalue::Call(Callee::Extern(idx), ops), ty, span)
            }
            FuncBody::Code(_) | FuncBody::Missing | FuncBody::Abstract => {
                let callee = if self.check {
                    Callee::Check
                } else if matches!(f.body, FuncBody::Abstract) {
                    // Through an interface value: its type's own method.
                    let Owner::Instance(owner) = f.owner else {
                        unreachable!("abstract methods are instance methods")
                    };
                    let s = hir.ty(owner).self_param.expect("an interface");
                    let pos = hir
                        .generic_params(func)
                        .iter()
                        .position(|p| *p == s)
                        .expect("Self is a parameter");
                    let st = ltargs[pos].clone();
                    // A union of types that have it (SPEC §5): a function
                    // running the method of the member it holds.
                    if matches!(st, LTy::Union(_)) {
                        Callee::Fn(self.l.union_instance(func, ltargs.clone()))
                    } else {
                        let Ty::Dyn(d) = self.l.mir_ty(&st) else {
                            unreachable!(
                                "abstract `{}` reached without a concrete type: {st:?}",
                                f.name
                            )
                        };
                        let slot = self.l.dyn_slots[d as usize]
                            .iter()
                            .position(|g| *g == func)
                            .expect("an abstract method has a slot")
                            as u32;
                        Callee::Dyn(d, slot)
                    }
                } else {
                    Callee::Fn(self.l.instance(func, ltargs))
                };
                let mut ops = Vec::new();
                let mut region = self.window;
                if let Some(r) = recv {
                    let u = match self_kind_of(self.l.hir, func) {
                        ParamKind::Own => Use::Consume,
                        ParamKind::Mut => Use::Mutate,
                        ParamKind::Read => Use::Borrow,
                    };
                    let op = self.operand(r, u);
                    // A method changing its receiver may keep its
                    // arguments there: they're made where it lives.
                    if let Operand::RefMut(p) = &op {
                        region = region.min(self.region_of(p));
                    }
                    ops.push(op);
                }
                // Inside an arena block, a call may also keep what it makes
                // in a `mut` argument, or in a value reached through a
                // handle or an interface value it's given (a proc may
                // capture a `Shared`): it runs where those live, the
                // function's own level for a handle (SPEC §10; security
                // review 2026-10-30).
                if region > 0 {
                    if let Some(r) = recv {
                        let rt = self.ty(r.ty);
                        if self.l.out.may_share(&rt) {
                            region = 0;
                        }
                    }
                    for (i, a) in args.iter().enumerate() {
                        let Some(x) = a else { continue };
                        if param_kind(f.params[i].mode) == ParamKind::Mut {
                            region = region.min(self.arg_region(x));
                        }
                        let xt = self.ty(x.ty);
                        if self.l.out.may_share(&xt) {
                            region = 0;
                        }
                    }
                }
                // The call runs in the window as well: what it adds to the
                // receiver is allocated where the receiver lives.
                self.at_region(region, span, |b| {
                    for (i, a) in args.iter().enumerate() {
                        let u = match param_kind(f.params[i].mode) {
                            ParamKind::Own => Use::Consume,
                            ParamKind::Mut => Use::Mutate,
                            ParamKind::Read => Use::Borrow,
                        };
                        let op = match a {
                            Some(x) => b.operand(x, u),
                            None => match &f.params[i].default {
                                Some(d) => b.operand(d, u),
                                None => Operand::Const(Const::Nil),
                            },
                        };
                        ops.push(op);
                    }
                    b.temp_of(Rvalue::Call(callee, ops), ty, span)
                })
            }
        }
    }
}

/// Whether a condition has `&&` or `||` at its top (through `!`), so
/// it's lowered as jumps ([`Builder::condition_jumps`]).
fn short_circuits(e: &hir::Expr) -> bool {
    match &e.kind {
        HK::And(..) | HK::Or(..) => true,
        HK::Not(x) => short_circuits(x),
        _ => false,
    }
}

/// Whether an expression names a place in the source: a variable, `self`,
/// or a field (or narrowed union member) of one. A condition binding lends
/// from such a place rather than moving it (SPEC §4).
fn is_place_expr(e: &hir::Expr) -> bool {
    match &e.kind {
        HK::Local(_) | HK::SelfRef => true,
        HK::Field { recv, .. } => is_place_expr(recv),
        _ => false,
    }
}

/// The parts of `a || return` (or `next`, `break` or `panic`), as the type
/// checker writes it: `a` kept in a temporary, the test for a value, the
/// value, and what leaves without one.
#[allow(clippy::type_complexity)]
fn or_leave(e: &hir::Expr) -> Option<(&hir::Expr, &hir::Expr, &hir::Expr, &hir::Expr)> {
    let HK::Block(items) = &e.kind else {
        return None;
    };
    let [setup, pick] = items.as_slice() else {
        return None;
    };
    let HK::If {
        cond,
        then,
        els: Some(els),
    } = &pick.kind
    else {
        return None;
    };
    (matches!(&cond.kind, HK::IsMember { .. })
        && matches!(&then.kind, HK::Field { recv, .. } if matches!(recv.kind, HK::Local(_)))
        && leaves(els))
    .then_some((setup, cond, then, els))
}

fn leaves(e: &hir::Expr) -> bool {
    match &e.kind {
        HK::Return(_) | HK::Next { .. } | HK::Break { .. } | HK::Panic(_) => true,
        HK::Block(items) => items.last().is_some_and(leaves),
        HK::Convert(x) => leaves(x),
        _ => false,
    }
}

/// Where an expression's value comes from: a block's is its last
/// statement's (so a move at the end of a body points at that statement).
fn value_span(e: &hir::Expr) -> rain_diagnostics::Span {
    match &e.kind {
        HK::Block(v) => v.last().map_or(e.span, value_span),
        _ => e.span,
    }
}

/// The table operation (`crate::OS_OPS`) behind an intrinsic method of
/// `String`, `Int32` or `Float64`, if it is one.
fn prim_table_op(hir: &hir::Program, f: &hir::FuncDef) -> Option<&'static crate::OsOp> {
    let (Owner::Instance(t) | Owner::Class(t)) = f.owner else {
        return None;
    };
    let prefix = match hir.ty(t).kind {
        hir::TypeKind::Primitive(hir::Prim::String) => "str",
        hir::TypeKind::Primitive(hir::Prim::Int32) => "i32",
        hir::TypeKind::Primitive(hir::Prim::Float64) => "f64",
        _ => return None,
    };
    crate::prim_op(prefix, &f.name)
}

/// Intrinsic method names as `'static` strings.
/// `Pointer`'s operations (std/core/pointer.rn) and `String.from_c`.
const PTR_OPS: &[&str] = &[
    "null", "null?", "value", "value=", "[]", "[]=", "+", "==", "!=", "address", "from_c",
];

/// `Net`'s operations (see std/os/net.rn).
const NET_OPS: &[&str] = &[
    "listen",
    "local_port",
    "accept",
    "connect",
    "connect_ip",
    "connect_result",
    "resolve",
    "read",
    "read_bytes",
    "status",
    "write",
    "write_bytes",
    "close",
    "wait_readable",
    "wait_writable",
    "wait_until",
    "error_message",
    "listen_unix",
    "connect_unix",
    "unix_pair",
    "socket_file_id",
    "remove_socket_file",
    "listen_reuse_port",
    "peer_address",
    "peek_state",
    "bind_udp",
    "bind_udp_reuse_port",
    "receive_from",
    "send_to",
    "duplicate",
];

fn intrinsic_name(name: &str) -> &'static str {
    const NAMES: &[&str] = &[
        "+",
        "-",
        "*",
        "/",
        "//",
        "%",
        "**",
        "&+",
        "&-",
        "&*",
        "checked_add",
        "checked_sub",
        "checked_mul",
        "checked_div",
        "checked_rem",
        "saturating_add",
        "saturating_sub",
        "saturating_mul",
        "wrapping_add",
        "wrapping_sub",
        "wrapping_mul",
        "&",
        "|",
        "^",
        "<<",
        ">>",
        "==",
        "!=",
        "<",
        "<=",
        ">",
        ">=",
        "<=>",
        "~",
        "to_i8",
        "to_i16",
        "to_i32",
        "to_i64",
        "to_u8",
        "to_u16",
        "to_u32",
        "to_u64",
        "to_f32",
        "to_f64",
        "bits",
        "to_bits",
        "from_bits",
        "to_s",
        "floor",
        "ceil",
        "round",
        "round_even",
        "sqrt",
        "trunc",
        "abs",
        "sin",
        "cos",
        "tan",
        "asin",
        "acos",
        "atan",
        "atan2",
        "sinh",
        "cosh",
        "tanh",
        "asinh",
        "acosh",
        "atanh",
        "exp",
        "exp2",
        "expm1",
        "log",
        "log2",
        "log10",
        "log1p",
        "cbrt",
        "hypot",
        "copysign",
        "fma",
        "ldexp_raw",
        "erf",
        "erfc",
        "gamma",
        "lgamma",
        "bessel_j0",
        "bessel_j1",
        "bessel_jn",
        "bessel_y0",
        "bessel_y1",
        "bessel_yn",
        "ord",
        "size",
        "bytesize",
        "clone",
        "[]",
        "split",
        "split_str",
        "lines",
        "chars",
        "bytes",
        "from_bytes",
        "includes_str?",
        "starts_with_str?",
        "ends_with?",
        "strip",
        "downcase",
        "upcase",
        "lowercase?",
        "uppercase?",
        "letter?",
        "number?",
        "bytes_hash",
        "bytes_hash_seeded",
        "hash_key",
        "index_of",
        "clear!",
    ];
    NAMES.iter().find(|n| **n == name).copied().unwrap_or("?")
}
