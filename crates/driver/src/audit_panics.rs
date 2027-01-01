//! `rain audit --panics` (SPEC §16, 2026-11-06):
//! every place a request can still panic, with the chain of calls
//! that reaches it, so an agent can fix them before an attacker finds them.
//!
//! - **Roots.** Each request handler: a method of a vtable (a proc's body,
//!   or an interface's method) whose parameters include an `Http::Request`
//!   or a struct holding one (Reflect's `Request`), written outside the
//!   standard library; then `main`. With no handlers, `main` alone.
//! - **The walk.** As `target_check.rs` walks code from `main`: calls, fibers
//!   (`spawn`, `par_map`, `spawn_detached`), the bodies of procs and
//!   interface values a function makes (where it makes them: a call
//!   through one isn't followed, so a proc runs under the code that made
//!   it), constants' initializers and the `finalize` methods of what it
//!   drops. A handler isn't walked from the code that makes it: it's a
//!   root of its own.
//! - **What can panic.** Each MIR statement the backend gives a panic path:
//!   checked arithmetic, division, conversions, indexes, `Hash#[]`,
//!   `assert`, `panic`, `Shared` borrows, `Lock#acquire`, string slices
//!   and the like. The checks [`rain_mir::proven`] shows can't fail, which
//!   the backend leaves out, are left out here too, and counted.
//! - **The standard library** is one entry at the call the program wrote,
//!   with the kinds of panic its code can reach behind that call (and the
//!   program's own code it calls back, a `finalize` or a generic's method,
//!   is walked as the program's).
//!
//! Stack overflow (R0105) and deadlock (R0110) aren't listed: any call can
//! overflow the stack, and a deadlock isn't one statement's.

use crate::drop::Project;
use rain_diagnostics::{SourceMap, Span, codes};
use rain_mir::proven::{FITS, HOLDS, IN_BOUNDS, NO_MIN_BY_NEG1, NONZERO};
use rain_mir::{Callee, FnId, Function, Prim, Program, Rvalue, Statement, Ty};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// A check a statement makes: the panic's code, the operation (for the
/// report), and the proof that leaves it out, if any (0 for none).
struct Check {
    code: &'static str,
    op: String,
    proof: u8,
}

/// The checks a statement makes, in the backend's order.
fn checks(p: &Program, f: &Function, s: &Statement) -> Vec<Check> {
    let c = |code: &'static str, op: &str, proof: u8| Check {
        code,
        op: op.to_string(),
        proof,
    };
    match s {
        Statement::Panic(_) => vec![c("R0112", "panic", 0)],
        Statement::Assert(_) => vec![c("R0106", "assert", 0)],
        Statement::Contract(..) => vec![c("R0115", "contract clause", HOLDS)],
        Statement::AssertEq { .. } => vec![c("R0106", "assert_eq", 0)],
        Statement::CheckIndex(a, _) => vec![c("R0107", &index_op(p, f, a), IN_BOUNDS)],
        Statement::CheckKey(_) => vec![c("R0108", "Hash#[]", 0)],
        Statement::Assign(_, rv) => match rv {
            // A `Hash`'s value in its entry: `CheckKey` has made sure it's
            // there.
            Rvalue::Index(_, _, false, Some(_)) => Vec::new(),
            Rvalue::Index(a, _, false, None) => vec![c("R0107", &index_op(p, f, a), IN_BOUNDS)],
            Rvalue::Guard(_, _) => vec![
                c("R0109", "Shared#borrow", 0),
                c("R0114", "Shared#borrow", 0),
            ],
            Rvalue::Call(Callee::Array(op), _) => match *op {
                "[]=" => vec![c("R0107", "Array#[]=", IN_BOUNDS)],
                "insert!" | "swap!" | "delete_at!" | "resize!" => {
                    vec![c("R0107", &format!("Array#{op}"), 0)]
                }
                _ => Vec::new(),
            },
            Rvalue::Call(Callee::Lock("acquire"), _) => vec![c("R0114", "Lock#acquire", 0)],
            Rvalue::Call(Callee::Intrinsic(t, name), args) => intrinsic_checks(*t, name, args),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// `Array#[]`, `String#[]` and the like, for an index's report.
fn index_op(p: &Program, f: &Function, a: &rain_mir::Operand) -> String {
    match a.place().map(|pl| p.place_ty(f, pl)) {
        Some(Ty::Array(_)) | None => "Array#[]".into(),
        Some(t) => format!("{}#[]", p.ty_name(&t)),
    }
}

fn intrinsic_checks(t: Prim, name: &str, args: &[rain_mir::Operand]) -> Vec<Check> {
    let op = format!("{}#{name}", t.name());
    let c = |code: &'static str, proof: u8| Check {
        code,
        op: op.clone(),
        proof,
    };
    if let Some((tlo, thi)) = t.int_range() {
        let signed = tlo < 0;
        return match (name, args.len()) {
            ("+" | "-" | "*", 2) => vec![c("R0101", FITS)],
            ("-", 1) => vec![c("R0101", FITS)],
            ("//", 2) if signed => vec![c("R0103", NONZERO), c("R0101", NO_MIN_BY_NEG1)],
            ("//" | "%" | "/", 2) => vec![c("R0103", NONZERO)],
            ("**", 2) if signed => vec![c("R0104", 0), c("R0101", 0)],
            ("**", 2) => vec![c("R0101", 0)],
            (conv, 1) if conv.starts_with("to_") => {
                // Only a conversion to a type that can't hold every value
                // is checked.
                match conversion_target(conv).and_then(|x| x.int_range()) {
                    Some((lo, hi)) if lo > tlo || hi < thi => vec![c("R0104", FITS)],
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
    }
    match (t, name, args.len()) {
        (Prim::Float64 | Prim::Float32, "to_i64" | "to_i32", 1) => vec![c("R0104", 0)],
        (Prim::Float64 | Prim::Float32, "<=>", 2) => vec![c("R0104", 0)],
        (Prim::String, "[]", 3) => vec![c("R0107", 0)],
        (Prim::String, "*", 2) => vec![c("R0104", 0)],
        _ => Vec::new(),
    }
}

fn conversion_target(conv: &str) -> Option<Prim> {
    Some(match conv {
        "to_i8" => Prim::Int8,
        "to_i16" => Prim::Int16,
        "to_i32" => Prim::Int32,
        "to_i64" => Prim::Int64,
        "to_u8" => Prim::UInt8,
        "to_u16" => Prim::UInt16,
        "to_u32" => Prim::UInt32,
        "to_u64" => Prim::UInt64,
        _ => return None,
    })
}

/// The `finalize` methods dropping a value of type `ty` runs: its
/// structs' own and their fields', recursively.
fn finalizers(p: &Program, ty: &Ty, out: &mut Vec<FnId>, seen: &mut BTreeSet<u32>) {
    match ty {
        Ty::Struct(s) => {
            if !seen.insert(*s) {
                return;
            }
            let d = &p.structs[*s as usize];
            out.extend(d.finalize);
            for (_, t) in &d.fields {
                finalizers(p, t, out, seen);
            }
        }
        Ty::Union(ms) => ms.iter().for_each(|m| finalizers(p, m, out, seen)),
        Ty::Array(x) | Ty::Shared(x) | Ty::Fiber(x) | Ty::StaticArray(x, _) => {
            finalizers(p, x, out, seen)
        }
        _ => {}
    }
}

/// What a call into one of the standard library's functions can reach:
/// the codes of the checks its code makes, and the program's functions it
/// calls back (each with the library's function that calls it).
type Closure = (BTreeSet<&'static str>, Vec<(FnId, FnId)>);

/// One place a root can panic.
#[derive(Default)]
struct Entry {
    /// Where: file, line, column.
    at: (String, u32, u32),
    /// The codes, sorted.
    codes: BTreeSet<&'static str>,
    /// The operations (direct checks), sorted.
    ops: BTreeSet<String>,
    /// The standard library's function the program called, or none.
    std: Option<String>,
    /// The calls from the root, as (callee, call site, the standard
    /// library's function it went through).
    chain: Vec<(FnId, Span, Option<FnId>)>,
}

struct Audit<'a> {
    p: &'a Program,
    map: &'a SourceMap,
    /// Per function: whether its code is the standard library's.
    std: Vec<bool>,
    /// The standard library's files.
    std_files: BTreeSet<u32>,
    /// Handlers' functions, which only their own root walks.
    roots: BTreeSet<u32>,
    /// Per function: the checks of each statement, and its edges.
    facts: BTreeMap<u32, Facts>,
    /// Per standard library function: the codes its code can reach and
    /// the program's functions it calls back.
    closures: BTreeMap<u32, Closure>,
}

struct Facts {
    /// Checks that stay: span, code, operation.
    sites: Vec<(Span, &'static str, String)>,
    /// Checks left out: span, code.
    proven: Vec<(Span, &'static str)>,
    /// Calls and the like, in statement order: callee and where.
    edges: Vec<(FnId, Span)>,
}

impl<'a> Audit<'a> {
    fn new(project: &'a Project, p: &'a Program) -> Self {
        // Which files are the standard library's: by file, since a generic
        // instance is compiled with the drop that uses it.
        let std_drops: BTreeSet<&str> = project
            .drops
            .iter()
            .filter(|d| d.std)
            .map(|d| d.name.as_str())
            .collect();
        let mut std_files = BTreeSet::new();
        for d in &p.drops {
            if d.core || std_drops.contains(d.name.as_str()) {
                std_files.extend(d.files.iter().map(|f| f.0));
            }
        }
        let std = p
            .funcs
            .iter()
            .map(|f| std_files.contains(&f.span.file.0))
            .collect();
        Audit {
            p,
            map: &project.map,
            std,
            std_files,
            roots: BTreeSet::new(),
            facts: BTreeMap::new(),
            closures: BTreeMap::new(),
        }
    }

    fn live(&self, f: FnId) -> bool {
        self.p
            .funcs
            .get(f.0 as usize)
            .is_some_and(|x| !x.check_only && !x.skipped && !x.blocks.is_empty())
    }

    fn facts(&mut self, id: FnId) -> &Facts {
        if !self.facts.contains_key(&id.0) {
            let f = self.compute(id);
            self.facts.insert(id.0, f);
        }
        &self.facts[&id.0]
    }

    fn compute(&self, id: FnId) -> Facts {
        let p = self.p;
        let f = &p.funcs[id.0 as usize];
        let proof = rain_mir::proven::find(p, f);
        let mut out = Facts {
            sites: Vec::new(),
            proven: Vec::new(),
            edges: Vec::new(),
        };
        let user = !self.std[id.0 as usize];
        for (b, block) in f.blocks.iter().enumerate() {
            for (i, (s, span)) in block.stmts.iter().enumerate() {
                let flags = proof.as_ref().map_or(0, |x| x[b][i]);
                // The program's code made from the standard library's text
                // (a default argument's value, written where the method is
                // declared) belongs to the program's next statement: the
                // call it's for.
                let span = &if user && self.std_files.contains(&span.file.0) {
                    block.stmts[i..]
                        .iter()
                        .map(|x| x.1)
                        .chain(std::iter::once(block.term_span))
                        .find(|x| !self.std_files.contains(&x.file.0))
                        .unwrap_or(f.span)
                } else {
                    *span
                };
                for c in checks(p, f, s) {
                    if c.proof != 0 && flags & c.proof != 0 {
                        out.proven.push((*span, c.code));
                    } else {
                        out.sites.push((*span, c.code, c.op));
                    }
                }
                self.edges_of(s, *span, flags, &mut out.edges);
            }
        }
        out
    }

    fn edges_of(&self, s: &Statement, span: Span, flags: u8, out: &mut Vec<(FnId, Span)>) {
        let p = self.p;
        match s {
            Statement::Assign(_, rv) => match rv {
                // `x.succ` whose result fits is made in place: no call.
                Rvalue::Call(Callee::Fn(g), _)
                    if flags & FITS != 0 && rain_mir::proven::summary(p, *g).is_some() => {}
                Rvalue::Call(Callee::Fn(g), _)
                | Rvalue::Spawn(_, g, _, _)
                | Rvalue::ParMap(g, _, _) => out.push((*g, span)),
                Rvalue::Dyn(v, _) => {
                    if let Some(t) = p.vtables.get(*v as usize) {
                        out.extend(t.methods.iter().map(|m| (*m, span)));
                    }
                }
                Rvalue::Global(g) => {
                    if let Some((_, init)) = p.globals.get(*g as usize) {
                        out.push((*init, span));
                    }
                }
                _ => {}
            },
            Statement::Detach(g, _) => out.push((*g, span)),
            Statement::Drop(_, ty, _) => {
                let mut fins = Vec::new();
                finalizers(p, ty, &mut fins, &mut BTreeSet::new());
                out.extend(fins.into_iter().map(|g| (g, span)));
            }
            _ => {}
        }
    }

    /// What a call into the standard library's function `g` can reach:
    /// the codes of the checks its code makes, and the program's
    /// functions it calls (each with the library function that calls it).
    fn closure(&mut self, g: FnId) -> Closure {
        if let Some(c) = self.closures.get(&g.0) {
            return c.clone();
        }
        let mut codes = BTreeSet::new();
        let mut back = Vec::new();
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::from([g]);
        while let Some(f) = queue.pop_front() {
            if !seen.insert(f.0) || !self.live(f) {
                continue;
            }
            let facts = self.facts(f);
            codes.extend(facts.sites.iter().map(|s| s.1));
            let edges = facts.edges.clone();
            for (h, _) in edges {
                if self.roots.contains(&h.0) || !self.live(h) {
                    continue;
                }
                if self.std[h.0 as usize] {
                    queue.push_back(h);
                } else if !back.iter().any(|(x, _)| *x == h) {
                    back.push((h, f));
                }
            }
        }
        self.closures.insert(g.0, (codes.clone(), back.clone()));
        (codes, back)
    }

    /// The places root `r` can panic, and the checks it reaches that are
    /// left out (file, offset, code), none of them listed.
    fn walk(&mut self, r: FnId) -> (Vec<Entry>, BTreeSet<(u32, u32, &'static str)>) {
        let mut parent: BTreeMap<u32, (FnId, Span, Option<FnId>)> = BTreeMap::new();
        let mut seen = BTreeSet::from([r.0]);
        let mut queue = VecDeque::from([r]);
        // By (file, offset, std function, operation).
        let mut entries: BTreeMap<(u32, u32, String), Entry> = BTreeMap::new();
        let mut proven: BTreeSet<(u32, u32, &'static str)> = BTreeSet::new();
        let chain = |parent: &BTreeMap<u32, (FnId, Span, Option<FnId>)>, mut f: FnId| {
            let mut out = Vec::new();
            while let Some(&(from, span, via)) = parent.get(&f.0) {
                out.push((f, span, via));
                f = from;
            }
            out.reverse();
            out
        };
        while let Some(f) = queue.pop_front() {
            if !self.live(f) {
                continue;
            }
            let facts = self.facts(f);
            let sites = facts.sites.clone();
            let edges = facts.edges.clone();
            for (span, code) in &facts.proven {
                proven.insert((span.file.0, span.start, code));
            }
            for (span, code, op) in sites {
                let e = entries
                    .entry((span.file.0, span.start, String::new()))
                    .or_insert_with(|| Entry {
                        chain: chain(&parent, f),
                        ..Entry::default()
                    });
                e.codes.insert(code);
                e.ops.insert(op);
            }
            for (g, span) in edges {
                if self.roots.contains(&g.0) || !self.live(g) {
                    continue;
                }
                if !self.std[g.0 as usize] {
                    if seen.insert(g.0) {
                        parent.insert(g.0, (f, span, None));
                        queue.push_back(g);
                    }
                    continue;
                }
                let (codes, back) = self.closure(g);
                if !codes.is_empty() {
                    let name = self.qualified(g);
                    let e = entries
                        .entry((span.file.0, span.start, name.clone()))
                        .or_insert_with(|| Entry {
                            std: Some(name),
                            chain: chain(&parent, f),
                            ..Entry::default()
                        });
                    e.codes.extend(codes);
                }
                for (h, via) in back {
                    if seen.insert(h.0) {
                        parent.insert(h.0, (f, span, Some(via)));
                        queue.push_back(h);
                    }
                }
            }
        }
        // A check left out in one copy of generic code but not another
        // stays listed, and isn't counted as left out.
        let listed: BTreeSet<(u32, u32, &'static str)> = entries
            .iter()
            .flat_map(|((file, start, _), e)| e.codes.iter().map(move |c| (*file, *start, *c)))
            .collect();
        let left_out = proven.difference(&listed).copied().collect();
        let mut out: Vec<((String, u32, u32, String), Entry)> = entries
            .into_iter()
            .map(|((file, start, std), mut e)| {
                let f = self.map.file(rain_diagnostics::FileId(file));
                let lc = f.line_col(start);
                e.at = (f.name.clone(), lc.line, lc.col);
                ((f.name.clone(), lc.line, lc.col, std), e)
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        (out.into_iter().map(|(_, e)| e).collect(), left_out)
    }

    fn loc(&self, span: Span) -> (String, u32, u32) {
        let f = self.map.file(span.file);
        let lc = f.line_col(span.start);
        (f.name.clone(), lc.line, lc.col)
    }

    /// A function's name for the report: a proc's is where it's written.
    fn fn_name(&self, f: FnId) -> String {
        let func = &self.p.funcs[f.0 as usize];
        if func.parent.is_some() {
            let (file, line, col) = self.loc(func.span);
            format!("proc at {file}:{line}:{col}")
        } else {
            self.qualified(f)
        }
    }

    /// A function's name as a caller in another drop writes it: a drop's
    /// own function (`parse` in `json`) with the drop's name first
    /// (`Json.parse`), as SPEC §3 spells it; methods as they are.
    fn qualified(&self, f: FnId) -> String {
        let func = &self.p.funcs[f.0 as usize];
        let name = &func.name;
        if name.contains(['#', '.', ':', ' ', '<']) {
            return name.clone();
        }
        let drop = self
            .p
            .drops
            .iter()
            .enumerate()
            .find(|(_, d)| d.files.contains(&func.span.file));
        match drop {
            Some((i, d)) if i != 0 && !d.core => {
                format!("{}.{name}", rain_syntax::naming::to_camel_case(&d.name))
            }
            _ => name.clone(),
        }
    }

    fn chain_json(&self, chain: &[(FnId, Span, Option<FnId>)]) -> Vec<Value> {
        chain
            .iter()
            .map(|(f, span, via)| {
                let (file, line, col) = self.loc(*span);
                json!({
                    "function": self.fn_name(*f),
                    "file": file,
                    "line": line,
                    "col": col,
                    "through": via.map(|v| self.qualified(v)),
                })
            })
            .collect()
    }
}

/// Whether values of type `ty` are, or hold, an `Http::Request`.
fn request_type(p: &Program, ty: &Ty) -> bool {
    let is_req =
        |t: &Ty| matches!(t, Ty::Struct(s) if p.structs[*s as usize].name == "Http::Request");
    match ty {
        Ty::Struct(s) => is_req(ty) || p.structs[*s as usize].fields.iter().any(|(_, t)| is_req(t)),
        _ => false,
    }
}

/// The request handlers: methods of vtables whose slot takes a request,
/// written outside the standard library and made before serving, and a
/// name for each (the one function of the program a proc's body calls, if
/// it calls just one).
fn handlers(a: &mut Audit) -> Vec<(FnId, Option<String>)> {
    let p = a.p;
    let mut out: Vec<FnId> = Vec::new();
    for v in &p.vtables {
        let Some(d) = p.dyns.get(v.dyn_ as usize) else {
            continue;
        };
        for (slot, m) in d.slots.iter().zip(&v.methods) {
            if slot.params.iter().any(|(t, _)| request_type(p, t))
                && !a.std[m.0 as usize]
                && a.live(*m)
                && !out.contains(m)
            {
                out.push(*m);
            }
        }
    }
    // Handlers the program makes before serving (code `main` reaches
    // without running a handler) are roots; one made inside a handler
    // (a proc it calls with `call_catching`) is part of that handler.
    if let Some(main) = p.main {
        let candidates: BTreeSet<u32> = out.iter().map(|f| f.0).collect();
        let mut made = BTreeSet::new();
        let mut seen = BTreeSet::from([main.0]);
        let mut queue: VecDeque<FnId> = VecDeque::from([main]);
        while let Some(f) = queue.pop_front() {
            if !a.live(f) {
                continue;
            }
            for (g, _) in a.facts(f).edges.clone() {
                if candidates.contains(&g.0) {
                    made.insert(g.0);
                } else if seen.insert(g.0) {
                    queue.push_back(g);
                }
            }
        }
        out.retain(|f| made.contains(&f.0));
    }
    a.roots = out.iter().map(|f| f.0).collect();
    out.into_iter()
        .map(|f| {
            let func = &p.funcs[f.0 as usize];
            // A proc that only passes the request on to one function (as
            // Reflect's routes file writes them) is named after it.
            let mut calls = Vec::new();
            let mut other = false;
            for b in &func.blocks {
                for (s, _) in &b.stmts {
                    match s {
                        Statement::Assign(_, Rvalue::Call(Callee::Fn(g), _)) => calls.push(*g),
                        Statement::Assign(_, Rvalue::Use(_)) | Statement::Drop(..) => {}
                        _ => other = true,
                    }
                }
            }
            let name = match calls.as_slice() {
                _ if func.parent.is_none() => Some(a.qualified(f)),
                [one] if !other && !a.std[one.0 as usize] => Some(a.qualified(*one)),
                _ => None,
            };
            (f, name)
        })
        .collect()
}

fn code_title(code: &str) -> &'static str {
    codes::lookup(code).map_or("panic", |c| c.title)
}

/// The report as JSON (`--format=json`; version 1).
pub fn json(project: &Project, p: &Program) -> Value {
    let mut a = Audit::new(project, p);
    let mut roots: Vec<(Option<FnId>, Option<String>, &'static str)> = Vec::new();
    let mut hs = handlers(&mut a);
    hs.sort_by_key(|(f, _)| {
        let (file, line, col) = a.loc(p.funcs[f.0 as usize].span);
        (file, line, col)
    });
    for (f, name) in hs {
        roots.push((Some(f), name, "handler"));
    }
    roots.push((p.main, Some("main".into()), "main"));
    let mut out: Vec<Value> = Vec::new();
    // Checks left out anywhere and listed anywhere, for the total.
    let (mut all_left, mut all_listed) = (BTreeSet::new(), BTreeSet::new());
    for (f, name, kind) in roots {
        let Some(f) = f else {
            continue;
        };
        let (entries, left) = a.walk(f);
        let left_out = left.len();
        all_left.extend(left);
        for e in &entries {
            for c in &e.codes {
                all_listed.insert((e.at.clone(), *c));
            }
        }
        let (file, line, col) = a.loc(p.funcs[f.0 as usize].span);
        let panics: Vec<Value> = entries
            .iter()
            .map(|e| {
                json!({
                    "file": e.at.0,
                    "line": e.at.1,
                    "col": e.at.2,
                    "codes": e.codes.iter().collect::<Vec<_>>(),
                    "kinds": e.codes.iter().map(|c| code_title(c)).collect::<Vec<_>>(),
                    "ops": e.ops,
                    "std": e.std,
                    "chain": a.chain_json(&e.chain),
                })
            })
            .collect();
        // Two procs that call the same function and can panic at the same
        // places (a production and a dev server's) are one root, listed
        // with the first one's chains.
        let at = json!({"file": file, "line": line, "col": col});
        let places = |ps: &[Value]| -> Vec<Value> {
            ps.iter()
                .map(|e| {
                    let mut e = e.clone();
                    e["chain"] = Value::Null;
                    e
                })
                .collect()
        };
        let mine = places(&panics);
        if name.is_some()
            && let Some(same) = out.iter_mut().find(|r| {
                r["name"] == json!(name)
                    && places(r["panics"].as_array().map_or(&[], |x| x.as_slice())) == mine
            })
        {
            same["also"]
                .as_array_mut()
                .expect("a list of places")
                .push(at);
            continue;
        }
        out.push(json!({
            "kind": kind,
            "name": name,
            "file": file,
            "line": line,
            "col": col,
            "also": [],
            "count": panics.len(),
            "left_out": left_out,
            "panics": panics,
        }));
    }
    let total_left = all_left
        .iter()
        .filter(|(file, start, code)| {
            let f = project.map.file(rain_diagnostics::FileId(*file));
            let lc = f.line_col(*start);
            !all_listed.contains(&((f.name.clone(), lc.line, lc.col), *code))
        })
        .count();
    json!({"version": 1, "roots": out, "left_out": total_left})
}

/// The report as text.
pub fn text(project: &Project, p: &Program) -> String {
    let v = json(project, p);
    let mut out = String::new();
    let s = |n: u64| if n == 1 { "" } else { "s" };
    let at = |x: &Value| {
        format!(
            "{}:{}:{}",
            x["file"].as_str().unwrap_or("?"),
            x["line"],
            x["col"]
        )
    };
    for r in v["roots"].as_array().into_iter().flatten() {
        let n = r["count"].as_u64().unwrap_or(0);
        let head = if r["kind"] == "main" {
            "main".to_string()
        } else {
            let mut procs = vec![at(r)];
            procs.extend(r["also"].as_array().into_iter().flatten().map(at));
            let procs = format!(
                "proc{} at {}",
                if procs.len() == 1 { "" } else { "s" },
                procs.join(", ")
            );
            match r["name"].as_str() {
                Some(name) => format!("handler `{name}` ({procs})"),
                None => format!("handler {procs}"),
            }
        };
        let panics = r["panics"].as_array().cloned().unwrap_or_default();
        let behind = panics.iter().filter(|e| !e["std"].is_null()).count() as u64;
        if n == 0 {
            out.push_str(&format!("{head}: nothing can panic\n"));
        } else {
            out.push_str(&format!(
                "{head}: {n} place{} can panic ({} in the program's code, {behind} in standard library calls)\n",
                s(n),
                n - behind
            ));
        }
        for e in &panics {
            let kinds: Vec<String> = e["codes"]
                .as_array()
                .into_iter()
                .flatten()
                .zip(e["kinds"].as_array().into_iter().flatten())
                .map(|(c, k)| {
                    format!(
                        "{} ({})",
                        k.as_str().unwrap_or("?"),
                        c.as_str().unwrap_or("?")
                    )
                })
                .collect();
            let ops: Vec<String> = e["ops"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|o| format!("`{o}`"))
                .collect();
            match e["std"].as_str() {
                Some(f) => out.push_str(&format!(
                    "  {}: `{f}` (standard library) can panic inside: {}\n",
                    at(e),
                    kinds.join(", ")
                )),
                None => out.push_str(&format!(
                    "  {}: {} in {}\n",
                    at(e),
                    kinds.join(", "),
                    ops.join(", ")
                )),
            }
            let hops: Vec<String> = e["chain"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let through = match c["through"].as_str() {
                        Some(t) => format!(" through `{t}`"),
                        None => String::new(),
                    };
                    format!(
                        "`{}` ({}{through})",
                        c["function"].as_str().unwrap_or("?"),
                        at(c)
                    )
                })
                .collect();
            if !hops.is_empty() {
                out.push_str(&format!("    via {}\n", hops.join(" > ")));
            }
        }
    }
    let left = v["left_out"].as_u64().unwrap_or(0);
    out.push_str(&format!(
        "{left} check{} left out: the compiler proves {} can't fail\n",
        s(left),
        if left == 1 { "it" } else { "they" }
    ));
    out
}
