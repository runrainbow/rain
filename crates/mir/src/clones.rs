//! Clones that aren't needed (L0010).
//!
//! A `.clone` isn't needed when the program checks and behaves the same
//! without it. The ownership checker decides the first part: each
//! candidate is taken out of a copy of its function's checked body, the
//! function is lowered again ([`crate::lower::lower_only_with_bodies`])
//! and checked ([`crate::borrowck`]), so every rule lowering applies
//! counts: moving a variable that isn't used again, lending to a
//! parameter that only reads, a name that keeps a borrow, and a `String`
//! copied where it's stored (SPEC §1). A function's candidates
//! are tried in source order, each with the ones before it that could go
//! already gone, so all its warnings can be fixed together.
//!
//! What the checker can't see is ruled out before trying:
//!
//! - a clone that's changed (a `mut` argument, the receiver of a method
//!   that changes `self`, a field set on it, or anything reached from
//!   those): without the copy the original would change;
//! - a type whose `clone` may do more than copy: one written by hand
//!   outside the standard library, one with `finalize` (one fewer value
//!   would be finalized), a generic parameter, an interface, a proc or an
//!   abstract class (which `clone` runs isn't known);
//! - methods that yield (their body is lowered into each caller, which
//!   would need checking again) and contract clauses.

use crate::*;
use rain_diagnostics::codes::L0010;
use rain_diagnostics::{Applicability, Diagnostic};
use rain_hir as hir;
use rain_hir::{ExprKind as HK, FuncBody, Owner, Ty};
use std::collections::{BTreeMap, BTreeSet};

/// A `.clone` that can go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unneeded {
    /// The function it's in.
    pub func: hir::FuncId,
    /// The whole call, `name.clone`.
    pub span: Span,
    /// What the fix deletes: `.clone`.
    pub edit: Span,
    /// The cloned value's type, as source writes it.
    pub ty: String,
    /// Without it, the value is a `String` copied where it's kept (SPEC
    /// §1), as it is now.
    pub copied: bool,
}

impl Unneeded {
    /// The L0010 warning, with the fix `rain fix` applies.
    pub fn diagnostic(&self) -> Diagnostic {
        let why = if self.copied {
            "without it the code still checks, and the `String` is copied where it's kept, as now (SPEC §1)"
        } else {
            "without it the code still checks and does the same: the value moves or is lent instead (SPEC §1)"
        };
        Diagnostic::new(
            &L0010,
            format!("this `.clone` of `{}` isn't needed", self.ty),
        )
        .at(self.span)
        .note(why)
        .fix(
            "remove `.clone`",
            self.edit,
            String::new(),
            Applicability::Auto,
        )
    }
}

/// What [`find`] needs to know from outside the program.
pub struct Options<'a> {
    /// Whether a drop's `clone` methods only copy (the standard library's).
    pub trusted: &'a dyn Fn(usize) -> bool,
    /// The `.clone` to delete, from the receiver's span and the call's:
    /// `None` unless the source between them reads `.clone` on one line
    /// (after any closing parentheses), so a clone the compiler wrote, or
    /// one written some other way, is left alone.
    pub edit: &'a dyn Fn(Span, Span) -> Option<Span>,
    /// How many threads may lower and check at once.
    pub jobs: usize,
}

/// The `.clone`s in `funcs` that can go, in source order. Each function
/// in `funcs` must have checked cleanly, ownership included.
pub fn find(hir: &hir::Program, funcs: &[hir::FuncId], opts: &Options) -> Vec<Unneeded> {
    let mut cands: BTreeMap<hir::FuncId, Vec<Candidate>> = BTreeMap::new();
    for &f in funcs {
        let c = candidates(hir, f, opts);
        if !c.is_empty() {
            cands.insert(f, c);
        }
    }
    // Per function: the candidates taken out so far, and the groups still
    // to try (the next one last). A group is tried with those already out;
    // one that doesn't check is split in two, until single candidates are
    // left. All of a function's candidates usually go at once, and when
    // only a few are needed this finds them in a few tries.
    struct State {
        gone: Vec<usize>,
        copied: BTreeSet<usize>,
        todo: Vec<Vec<usize>>,
    }
    let mut states: BTreeMap<hir::FuncId, State> = cands
        .iter()
        .map(|(f, c)| {
            (
                *f,
                State {
                    gone: Vec::new(),
                    copied: BTreeSet::new(),
                    todo: vec![(0..c.len()).collect()],
                },
            )
        })
        .collect();
    // How much work lowering and checking each function is, roughly.
    let weight: BTreeMap<hir::FuncId, usize> = cands
        .keys()
        .map(|f| {
            let n = match &hir.func(*f).body {
                FuncBody::Code(b) => size(&b.expr),
                _ => 0,
            };
            (*f, n)
        })
        .collect();
    let (mut rounds, mut tries) = (0, 0);
    loop {
        // Every function's next group in one lowering: a function's
        // verdict depends on its own MIR only.
        let trying: Vec<(hir::FuncId, Vec<usize>)> = states
            .iter_mut()
            .filter_map(|(f, s)| s.todo.pop().map(|g| (*f, g)))
            .collect();
        if trying.is_empty() {
            break;
        }
        rounds += 1;
        tries += trying.len();
        let groups: BTreeMap<hir::FuncId, &Vec<usize>> =
            trying.iter().map(|(f, g)| (*f, g)).collect();
        let fs: Vec<hir::FuncId> = trying.iter().map(|(f, _)| *f).collect();
        let spans: BTreeMap<hir::FuncId, BTreeSet<Span>> = fs
            .iter()
            .map(|f| {
                let c = &cands[f];
                let s = states[f]
                    .gone
                    .iter()
                    .chain(groups[f].iter())
                    .map(|i| c[*i].span)
                    .collect();
                (*f, s)
            })
            .collect();
        let tried = try_in_parallel(hir, &fs, &spans, &weight, opts.jobs);
        for (f, g) in trying {
            let s = states.get_mut(&f).expect("a state per function");
            let c = &cands[&f];
            let within =
                |k: &Span, sp: Span| k.file == sp.file && k.start >= sp.start && k.end <= sp.end;
            if tried.ok.contains(&f) {
                for &i in &g {
                    let sp = c[i].span;
                    if tried.copies.iter().any(|k| within(k, sp)) {
                        s.copied.insert(i);
                    }
                }
                s.gone.extend(g);
                continue;
            }
            // The candidates an error points into stay, and the rest of the
            // group is tried again without them: first where a value moved
            // (E0301 is reported where it's used next, which may be the
            // next candidate), else where the errors are.
            let (moved, at) = tried.blame.get(&f).cloned().unwrap_or_default();
            let points = |spans: &[Span]| -> (Vec<usize>, Vec<usize>) {
                g.iter()
                    .partition(|i| spans.iter().any(|k| within(k, c[**i].span)))
            };
            let (mut blamed, mut rest) = points(&moved);
            if blamed.is_empty() {
                (blamed, rest) = points(&at);
            }
            if !blamed.is_empty() {
                if !rest.is_empty() {
                    s.todo.push(rest);
                }
            } else if g.len() > 1 {
                let (a, b) = g.split_at(g.len() / 2);
                s.todo.push(b.to_vec());
                s.todo.push(a.to_vec());
            }
        }
    }
    if std::env::var_os("RAIN_TIMINGS").is_some() {
        let n: usize = cands.values().map(Vec::len).sum();
        let gone: usize = states.values().map(|s| s.gone.len()).sum();
        eprintln!(
            "timing: clone lint: {gone} of {n} clones can go, in {} functions; {rounds} rounds, {tries} functions lowered",
            cands.len()
        );
    }
    let mut out: Vec<Unneeded> = states
        .into_iter()
        .flat_map(|(f, s)| {
            let c = &cands[&f];
            s.gone.into_iter().map(move |i| Unneeded {
                func: f,
                span: c[i].span,
                edit: c[i].edit,
                ty: c[i].ty.clone(),
                copied: s.copied.contains(&i),
            })
        })
        .collect();
    out.sort_by_key(|u| (u.span.file, u.span.start, u.span.end));
    out
}

/// [`try_without`] on up to `jobs` threads, the functions shared out by
/// `weight`. Each function's verdict depends only on its own lowering, so
/// how they're shared out changes nothing.
fn try_in_parallel(
    hir: &hir::Program,
    funcs: &[hir::FuncId],
    spans: &BTreeMap<hir::FuncId, BTreeSet<Span>>,
    weight: &BTreeMap<hir::FuncId, usize>,
    jobs: usize,
) -> Tried {
    let jobs = jobs.clamp(1, funcs.len().max(1));
    let mut sorted = funcs.to_vec();
    sorted.sort_by_key(|f| (std::cmp::Reverse(weight[f]), *f));
    let mut chunks: Vec<(usize, Vec<hir::FuncId>)> = vec![(0, Vec::new()); jobs];
    for f in sorted {
        let lightest = chunks
            .iter_mut()
            .min_by_key(|(w, _)| *w)
            .expect("at least one chunk");
        lightest.0 += weight[&f];
        lightest.1.push(f);
    }
    let run = |fs: &[hir::FuncId]| try_without(hir, fs, &|f| spans[&f].clone());
    let parts: Vec<Tried> = if jobs == 1 {
        vec![run(funcs)]
    } else {
        std::thread::scope(|s| {
            let handles: Vec<_> = chunks
                .iter()
                .filter(|(_, fs)| !fs.is_empty())
                .map(|(_, fs)| {
                    // As much stack as the compiler's own thread: lowering
                    // recurses over nested code.
                    std::thread::Builder::new()
                        .name("clone lint".into())
                        .stack_size(1 << 30)
                        .spawn_scoped(s, || run(fs))
                        .expect("a thread for the clone lint")
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))
                .collect()
        })
    };
    let mut out = Tried {
        ok: BTreeSet::new(),
        copies: Vec::new(),
        blame: BTreeMap::new(),
    };
    for p in parts {
        out.ok.extend(p.ok);
        out.copies.extend(p.copies);
        out.blame.extend(p.blame);
    }
    out
}

/// How many expressions an expression is made of.
fn size(e: &hir::Expr) -> usize {
    1 + e.children().into_iter().map(size).sum::<usize>()
}

/// Lowers and checks each function in `funcs` with the `.clone` calls at
/// `spans(f)` taken out of its body: the ones that still check, and where
/// the lowered code copies a `String` that's kept ([`Program::copies`]).
fn try_without(
    hir: &hir::Program,
    funcs: &[hir::FuncId],
    spans: &dyn Fn(hir::FuncId) -> BTreeSet<Span>,
) -> Tried {
    let none = Tried {
        ok: BTreeSet::new(),
        copies: Vec::new(),
        blame: BTreeMap::new(),
    };
    let mut bodies = BTreeMap::new();
    for &f in funcs {
        let FuncBody::Code(b) = &hir.func(f).body else {
            continue;
        };
        let mut b = b.clone();
        strip(&mut b.expr, &spans(f));
        bodies.insert(f, b);
    }
    let only: BTreeSet<hir::FuncId> = funcs.iter().copied().collect();
    let mir = crate::lower::lower_only_with_bodies(hir, &only, &bodies);
    let origin = |i: usize| mir.origins.get(i).copied().flatten();
    let mut failed: BTreeSet<hir::FuncId> = BTreeSet::new();
    let mut blame: BTreeMap<hir::FuncId, (Vec<Span>, Vec<Span>)> = BTreeMap::new();
    for (i, d) in crate::borrowck::check_each(&mir, |_, _| true) {
        match origin(i) {
            Some(f) => {
                failed.insert(f);
                let at = blame.entry(f).or_default();
                at.0.extend(d.secondary.iter().map(|l| l.span));
                at.1.extend(d.span);
            }
            None => return none,
        }
    }
    for f in &mir.diag_fns {
        match origin(f.0 as usize) {
            Some(f) => {
                failed.insert(f);
            }
            None => return none,
        }
    }
    if !mir.diags.is_empty() && mir.diag_fns.is_empty() {
        return none;
    }
    let ok = funcs
        .iter()
        .copied()
        .filter(|f| !failed.contains(f))
        .collect();
    Tried {
        ok,
        copies: mir.copies.keys().copied().collect(),
        blame,
    }
}

/// What [`try_without`] found.
struct Tried {
    /// The functions that still check.
    ok: BTreeSet<hir::FuncId>,
    /// Where lowering copies a `String` that's kept ([`Program::copies`]).
    copies: Vec<Span>,
    /// For each function that doesn't, where its ownership errors point:
    /// their secondary places (where a value moved), then their own.
    blame: BTreeMap<hir::FuncId, (Vec<Span>, Vec<Span>)>,
}

/// Replaces each `.clone` call at one of `spans` with its receiver.
fn strip(e: &mut hir::Expr, spans: &BTreeSet<Span>) {
    if spans.contains(&e.span)
        && let HK::Call { recv: Some(r), .. } = &mut e.kind
    {
        let r = std::mem::replace(
            &mut **r,
            hir::Expr {
                kind: HK::Nil,
                ty: Ty::Error,
                span: e.span,
            },
        );
        *e = r;
        strip(e, spans);
        return;
    }
    for c in e.children_mut() {
        strip(c, spans);
    }
}

/// A `.clone` worth trying.
struct Candidate {
    span: Span,
    edit: Span,
    ty: String,
}

/// The `.clone` calls in `f`'s body that could go if the checker agrees,
/// in source order.
fn candidates(hir: &hir::Program, f: hir::FuncId, opts: &Options) -> Vec<Candidate> {
    let def = hir.func(f);
    let FuncBody::Code(body) = &def.body else {
        return Vec::new();
    };
    if def.block.is_some() {
        return Vec::new();
    }
    let mut found: BTreeMap<Span, (Option<Candidate>, bool)> = BTreeMap::new();
    walk(hir, &body.expr, false, opts, &mut found);
    // Code the checker desugars may hold one call twice: each copy must
    // qualify, since the fix removes the text they share.
    found
        .into_values()
        .filter_map(|(c, ok)| if ok { c } else { None })
        .collect()
}

fn walk(
    hir: &hir::Program,
    e: &hir::Expr,
    changed: bool,
    opts: &Options,
    found: &mut BTreeMap<Span, (Option<Candidate>, bool)>,
) {
    match &e.kind {
        HK::Call {
            func,
            recv,
            args,
            block,
            ..
        } => {
            let callee = hir.func(*func);
            if let Some(r) = recv
                && callee.name == "clone"
                && callee.params.is_empty()
                && block.is_none()
            {
                let ok =
                    !changed && r.ty == e.ty && Plain { hir, opts }.ty(e.ty, &BTreeMap::new(), 0);
                let cand = (opts.edit)(r.span, e.span).map(|edit| Candidate {
                    span: e.span,
                    edit,
                    ty: hir.ty_name(e.ty),
                });
                let entry = found.entry(e.span).or_insert((None, true));
                entry.1 &= ok && cand.is_some();
                if entry.0.is_none() {
                    entry.0 = cand;
                }
            }
            if let Some(r) = recv {
                let mut_self = matches!(callee.owner, Owner::Instance(_))
                    && crate::lower::self_kind_of(hir, *func) == ParamKind::Mut;
                walk(hir, r, changed || mut_self, opts, found);
            }
            for (i, a) in args.iter().enumerate() {
                if let Some(a) = a {
                    let m = callee
                        .params
                        .get(i)
                        .is_some_and(|p| p.mode == rain_syntax::ast::Mode::Mut);
                    walk(hir, a, m, opts, found);
                }
            }
            if let Some(b) = block {
                walk(hir, &b.body, false, opts, found);
            }
        }
        // A part of a value changed is the value changed.
        HK::Field { recv, .. } => walk(hir, recv, changed, opts, found),
        HK::Convert(x) | HK::Dyn(x) | HK::Super(x) => walk(hir, x, changed, opts, found),
        HK::SetField { recv, value, .. } => {
            walk(hir, recv, true, opts, found);
            walk(hir, value, false, opts, found);
        }
        HK::ArrayPointer(x) => walk(hir, x, true, opts, found),
        _ => {
            for c in e.children() {
                walk(hir, c, false, opts, found);
            }
        }
    }
}

/// Whether a type's `clone` only copies, so one fewer copy changes
/// nothing but the copying.
struct Plain<'a> {
    hir: &'a hir::Program,
    opts: &'a Options<'a>,
}

impl Plain<'_> {
    /// `env` gives what the generic parameters of the type being looked
    /// into stand for (always types without parameters).
    fn ty(&self, ty: Ty, env: &BTreeMap<hir::ParamId, Ty>, depth: usize) -> bool {
        let hir = self.hir;
        if depth > 16 {
            return false;
        }
        match ty {
            Ty::Param(p) => env
                .get(&p)
                .is_some_and(|t| self.ty(*t, &BTreeMap::new(), depth + 1)),
            Ty::Union(_) => hir
                .union_members(ty)
                .into_iter()
                .all(|m| self.ty(m, env, depth + 1)),
            Ty::Named(_) | Ty::App(_) => {
                let Some((t, args)) = hir.head(ty) else {
                    return false;
                };
                let def = hir.ty(t);
                if def.methods.contains_key("finalize") || def.is_abstract {
                    return false;
                }
                let Some(clone) = def
                    .methods
                    .get("clone")
                    .and_then(|ms| ms.iter().find(|m| hir.func(**m).params.is_empty()))
                else {
                    return false;
                };
                if (self.opts.trusted)(hir.func(*clone).drop) {
                    return args.iter().all(|a| self.ty(*a, env, depth + 1));
                }
                if !self.derived_clone(t) {
                    return false;
                }
                // A derived `clone` clones each field.
                let mut inner = BTreeMap::new();
                for (p, a) in def.params.iter().zip(&args) {
                    let a = match a {
                        Ty::Param(q) => match env.get(q) {
                            Some(t) => *t,
                            None => return false,
                        },
                        a if has_param(hir, *a, 0) => return false,
                        a => *a,
                    };
                    inner.insert(*p, a);
                }
                let fields: Vec<Ty> = if def.kind == hir::TypeKind::Enum {
                    def.variants
                        .iter()
                        .flat_map(|v| hir.ty(*v).fields.iter().map(|f| f.ty))
                        .collect()
                } else {
                    def.fields.iter().map(|f| f.ty).collect()
                };
                fields.into_iter().all(|f| self.ty(f, &inner, depth + 1))
            }
            _ => false,
        }
    }

    /// Whether `t`'s `clone` is the one `@[Derive(Clone)]` writes.
    fn derived_clone(&self, t: hir::TypeId) -> bool {
        self.hir
            .derived
            .iter()
            .any(|(d, text)| *d == t && text.trim_start().starts_with("def clone"))
    }
}

/// Whether a type mentions a generic parameter.
fn has_param(hir: &hir::Program, ty: Ty, depth: usize) -> bool {
    if depth > 16 {
        return true;
    }
    match ty {
        Ty::Param(_) | Ty::Proc(_) | Ty::Error => true,
        Ty::Union(_) => hir
            .union_members(ty)
            .into_iter()
            .any(|m| has_param(hir, m, depth + 1)),
        Ty::App(_) => hir
            .head(ty)
            .is_none_or(|(_, args)| args.iter().any(|a| has_param(hir, *a, depth + 1))),
        Ty::Named(_) | Ty::Never | Ty::Int(_) => false,
    }
}
