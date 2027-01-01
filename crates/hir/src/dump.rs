//! A text dump of the typed program (`rain dump hir`), for comparing the
//! Rust compiler with its port in Rain line by line.
//! It shows everything the checker
//! decided: the drops, the interned type tables, each type's fields and
//! methods, each function's signature, locals and typed body, constants and
//! tests. Ids are printed as the tables number them (`T3`, `F12`, `C1`,
//! `P0`), so a port that numbers anything differently shows up at the first
//! table that differs. Types inside bodies are printed as source writes
//! them ([`Program::ty_name`]).
//!
//! The format is the port's contract, not a public one: change it freely,
//! in this file and in the port together.

use crate::program::*;
use rain_diagnostics::Span;
use std::fmt::Write;

/// Dumps the program. With `drops`, only the types, functions, constants
/// and tests of those drops are listed (the interned tables are always
/// whole, since their numbering depends on every drop).
pub fn program(p: &Program, drops: Option<&[usize]>) -> String {
    let mut d = Dumper {
        p,
        out: String::new(),
    };
    d.program(drops);
    d.out
}

struct Dumper<'a> {
    p: &'a Program,
    out: String,
}

fn span(s: Span) -> String {
    format!("@{}:{}-{}", s.file.0, s.start, s.end)
}

fn opt_span(s: Option<Span>) -> String {
    s.map_or_else(|| "@-".to_string(), span)
}

fn ids<T>(items: &[T], f: impl Fn(&T) -> String) -> String {
    if items.is_empty() {
        return "-".to_string();
    }
    items.iter().map(f).collect::<Vec<_>>().join(" ")
}

fn mode(m: rain_syntax::ast::Mode) -> &'static str {
    match m {
        rain_syntax::ast::Mode::Borrow => "borrow",
        rain_syntax::ast::Mode::Mut => "mut",
        rain_syntax::ast::Mode::Own => "own",
    }
}

impl Dumper<'_> {
    fn line(&mut self, depth: usize, text: &str) {
        for _ in 0..depth {
            self.out.push_str("  ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    /// A type as its table entry names it: `T3`, `U1`, `P0`, `A2`, `R4`,
    /// `!` (never), `?` (error) or an integer argument `#16`.
    fn tid(&self, t: Ty) -> String {
        match t {
            Ty::Named(id) => format!("T{}", id.0),
            Ty::Union(u) => format!("U{}", u.0),
            Ty::Param(p) => format!("P{}", p.0),
            Ty::App(a) => format!("A{}", a.0),
            Ty::Proc(r) => format!("R{}", r.0),
            Ty::Error => "?".to_string(),
            Ty::Never => "!".to_string(),
            Ty::Int(v) => format!("#{v}"),
        }
    }

    fn tys(&self, ts: &[Ty]) -> String {
        ids(ts, |t| self.tid(*t))
    }

    fn name(&self, t: Ty) -> String {
        self.p.ty_name(t)
    }

    fn func_ref(&self, f: FuncId) -> String {
        match self.p.funcs.get(f.0 as usize) {
            Some(_) => format!("F{} {}", f.0, self.p.func_key(f)),
            None => format!("F{} (missing)", f.0),
        }
    }

    fn program(&mut self, drops: Option<&[usize]>) {
        let p = self.p;
        let shown = |d: usize| drops.is_none_or(|ds| ds.contains(&d));
        for (i, name) in p.drops.iter().enumerate() {
            let ns = p.namespaces.get(i).map_or("-", String::as_str);
            let files = ids(p.drop_files.get(i).map_or(&[][..], Vec::as_slice), |f| {
                f.0.to_string()
            });
            let deps = ids(p.drop_deps.get(i).map_or(&[][..], Vec::as_slice), |d| {
                d.to_string()
            });
            let mut flags = String::new();
            if p.core_drop == Some(i) {
                flags.push_str(" core");
            }
            if p.main_drop == Some(i) {
                flags.push_str(" main");
            }
            self.line(
                0,
                &format!("drop {i} {name} ns {ns} files {files} deps {deps}{flags}"),
            );
        }
        let main = p.main.map_or("-".to_string(), |f| format!("F{}", f.0));
        self.line(0, &format!("main {main}"));
        let prims: Vec<String> = p
            .prims
            .iter()
            .map(|(k, v)| format!("{k:?}=T{}", v.0))
            .collect();
        self.line(0, &format!("prims {}", prims.join(" ")));
        self.line(0, &format!("links {}", ids(&p.links, |l| format!("{l:?}"))));
        self.line(
            0,
            &format!("link_flags {}", ids(&p.link_flags, |l| format!("{l:?}"))),
        );
        for (d, s, lib) in &p.link_uses {
            self.line(0, &format!("link_use {d} {lib:?} {}", span(*s)));
        }
        for (i, e) in p.externs.iter().enumerate() {
            let va = if e.variadic { " variadic" } else { "" };
            self.line(0, &format!("extern {i} {:?}{va}", e.c_name));
        }
        for e in &p.exports {
            self.line(
                0,
                &format!("export F{} {:?} {}", e.func.0, e.name, span(e.span)),
            );
        }
        for (i, g) in p.params.iter().enumerate() {
            let int = if g.int { " int" } else { "" };
            self.line(
                0,
                &format!(
                    "param P{i} {} constraints {}{int} {}",
                    g.name,
                    self.tys(&g.constraints),
                    span(g.span)
                ),
            );
        }
        for (i, (t, args)) in p.apps.iter().enumerate() {
            let ty = Ty::App(AppId(i as u32));
            self.line(
                0,
                &format!("app A{i} T{} ({}) {}", t.0, self.tys(args), self.name(ty)),
            );
        }
        for (i, members) in p.unions.iter().enumerate() {
            let ty = Ty::Union(UnionId(i as u32));
            self.line(
                0,
                &format!("union U{i} ({}) {}", self.tys(members), self.name(ty)),
            );
        }
        for (i, t) in p.procs.iter().enumerate() {
            let ty = Ty::Proc(ProcId(i as u32));
            self.line(
                0,
                &format!(
                    "proc R{i} ({}) {} {}",
                    self.tys(&t.params),
                    self.tid(t.ret),
                    self.name(ty)
                ),
            );
        }
        for (i, t) in p.types.iter().enumerate() {
            if shown(t.drop) {
                self.type_def(i, t);
            }
        }
        for (i, f) in p.funcs.iter().enumerate() {
            if shown(f.drop) {
                self.func_def(i, f);
            }
        }
        for (i, c) in p.consts.iter().enumerate() {
            if shown(c.drop) {
                self.const_def(i, c);
            }
        }
        for t in &p.tests {
            if shown(t.drop) {
                let describe = t.describe.map_or("-".to_string(), |f| format!("F{}", f.0));
                self.line(
                    0,
                    &format!(
                        "test {:?} {:?} F{} describe {describe} drop {} {}",
                        t.kind,
                        t.name,
                        t.func.0,
                        t.drop,
                        span(t.span)
                    ),
                );
            }
        }
        for (f, reqs) in &p.requires {
            if shown(p.func(*f).drop) {
                let r = ids(reqs, |(a, b)| format!("P{}:P{}", a.0, b.0));
                self.line(0, &format!("requires F{} {r}", f.0));
            }
        }
        for (f, i) in &p.splats {
            if shown(p.func(*f).drop) {
                self.line(0, &format!("splat F{} {i}", f.0));
            }
        }
        for (t, source) in &p.derived {
            if shown(p.ty(*t).drop) {
                self.line(0, &format!("derived T{} {source:?}", t.0));
            }
        }
        for e in &p.embeds {
            self.line(0, &format!("embed {:?} {} bytes", e.id, e.bytes.len()));
        }
    }

    fn type_def(&mut self, i: usize, t: &TypeDef) {
        let kind = match t.kind {
            TypeKind::Primitive(p) => format!("primitive {p:?}"),
            k => format!("{k:?}").to_lowercase(),
        };
        let mut flags = String::new();
        for (on, name) in [
            (t.is_copy, "copy"),
            (t.class, "class"),
            (t.is_abstract, "abstract"),
            (t.c_struct, "c_struct"),
            (t.private, "private"),
            (t.private_new, "private_new"),
            (t.new_drop, "new_drop"),
        ] {
            if on {
                flags.push(' ');
                flags.push_str(name);
            }
        }
        self.line(
            0,
            &format!(
                "type T{i} {} {kind} drop {}{flags} {}",
                t.name,
                t.drop,
                span(t.span)
            ),
        );
        if !t.params.is_empty() {
            self.line(
                1,
                &format!("params {}", ids(&t.params, |p| format!("P{}", p.0))),
            );
        }
        if let Some(s) = t.self_param {
            self.line(1, &format!("self_param P{}", s.0));
        }
        if let Some(parent) = t.parent {
            self.line(1, &format!("parent T{}", parent.0));
        }
        if !t.includes.is_empty() {
            self.line(1, &format!("includes {}", self.tys(&t.includes)));
        }
        if !t.variants.is_empty() {
            self.line(
                1,
                &format!("variants {}", ids(&t.variants, |v| format!("T{}", v.0))),
            );
        }
        if let Some((e, n)) = t.variant_of {
            self.line(1, &format!("variant_of T{} {n}", e.0));
        }
        for f in &t.fields {
            let acc = match (f.accessor, f.accessor_drop) {
                (None, _) => "-".to_string(),
                (Some(a), false) => format!("{a:?}").to_lowercase(),
                (Some(a), true) => format!("{}(drop)", format!("{a:?}").to_lowercase()),
            };
            self.line(
                1,
                &format!(
                    "field {} : {} {} {acc} {} default {}",
                    f.name,
                    self.tid(f.ty),
                    self.name(f.ty),
                    span(f.span),
                    opt_span(f.default_span)
                ),
            );
            if let Some(e) = &f.default {
                self.expr(2, e);
            }
        }
        for (name, fs) in &t.methods {
            self.line(
                1,
                &format!("method {name} {}", ids(fs, |f| format!("F{}", f.0))),
            );
        }
        for (name, fs) in &t.class_methods {
            self.line(
                1,
                &format!("class_method {name} {}", ids(fs, |f| format!("F{}", f.0))),
            );
        }
    }

    fn func_def(&mut self, i: usize, f: &FuncDef) {
        let id = FuncId(i as u32);
        let owner = match f.owner {
            Owner::Free => "free".to_string(),
            Owner::Instance(t) => format!("instance T{}", t.0),
            Owner::Class(t) => format!("class T{}", t.0),
        };
        let mut flags = String::new();
        if f.private {
            flags.push_str(" private");
        }
        if f.private_drop {
            flags.push_str(" private_drop");
        }
        if self.p.skipped.contains(&id) {
            flags.push_str(" skipped");
        }
        self.line(
            0,
            &format!(
                "func F{i} {} {owner} : {} {} drop {} file {}{flags} {} def {}",
                self.p.func_key(id),
                self.tid(f.ret),
                self.name(f.ret),
                f.drop,
                f.file.0,
                span(f.span),
                opt_span(self.p.def_spans.get(i).copied().flatten())
            ),
        );
        if !f.type_params.is_empty() {
            self.line(
                1,
                &format!(
                    "type_params {}",
                    ids(&f.type_params, |p| format!("P{}", p.0))
                ),
            );
        }
        for prm in &f.params {
            self.line(
                1,
                &format!(
                    "param {} : {} {} {}{}",
                    prm.name,
                    self.tid(prm.ty),
                    self.name(prm.ty),
                    mode(prm.mode),
                    if prm.default.is_some() {
                        " default"
                    } else {
                        ""
                    }
                ),
            );
            if let Some(e) = &prm.default {
                self.expr(2, e);
            }
        }
        if let Some(b) = &f.block {
            self.line(
                1,
                &format!("block ({}) {}", self.tys(&b.params), self.tid(b.ret)),
            );
        }
        match &f.body {
            FuncBody::Code(body) => {
                for (n, l) in body.locals.iter().enumerate() {
                    let mut flags = String::new();
                    if l.binding {
                        flags.push_str(" binding");
                    }
                    if l.pattern {
                        flags.push_str(" pattern");
                    }
                    self.line(
                        1,
                        &format!(
                            "local {n} {} : {} {}{flags} {}",
                            l.name,
                            self.tid(l.ty),
                            self.name(l.ty),
                            span(l.span)
                        ),
                    );
                }
                self.line(1, &format!("code exit {}", span(body.exit)));
                self.expr(2, &body.expr);
            }
            FuncBody::Intrinsic => self.line(1, "intrinsic"),
            FuncBody::Constructor(t) => self.line(1, &format!("constructor T{}", t.0)),
            FuncBody::Getter(n) => self.line(1, &format!("getter {n}")),
            FuncBody::Setter(n) => self.line(1, &format!("setter {n}")),
            FuncBody::Missing => self.line(1, "missing"),
            FuncBody::Extern(n) => self.line(1, &format!("extern {n}")),
            FuncBody::Abstract => self.line(1, "abstract"),
        }
    }

    fn const_def(&mut self, i: usize, c: &ConstDef) {
        let mut flags = String::new();
        if c.hidden {
            flags.push_str(" hidden");
        }
        if c.private {
            flags.push_str(" private");
        }
        if let Some(k) = c.keep_by {
            let _ = write!(flags, " keep_by F{}", k.0);
        }
        self.line(
            0,
            &format!(
                "const C{i} {} : {} {} drop {}{flags} {}",
                c.name,
                self.tid(c.ty),
                self.name(c.ty),
                c.drop,
                span(c.span)
            ),
        );
        if let Some(e) = &c.value {
            self.expr(1, e);
        }
    }

    fn locals(ls: &[LocalId]) -> String {
        ids(ls, |l| format!("_{}", l.0))
    }

    /// One expression: its kind and fields on a line with its type and
    /// span, then its children one level deeper.
    fn expr(&mut self, depth: usize, e: &Expr) {
        let head = self.head(e);
        let text = format!("{head} : {} {}", self.name(e.ty), span(e.span));
        self.line(depth, &text);
        let d = depth + 1;
        match &e.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Bool(_)
            | ExprKind::Char(_)
            | ExprKind::Nil
            | ExprKind::Str(_)
            | ExprKind::Local(_)
            | ExprKind::SelfRef
            | ExprKind::Const(_)
            | ExprKind::IntParam(_)
            | ExprKind::PointerOf(_)
            | ExprKind::SizeOf(_)
            | ExprKind::Error => {}
            ExprKind::Interp(xs)
            | ExprKind::Yield(xs, _)
            | ExprKind::ArrayLit(xs)
            | ExprKind::Block(xs) => {
                for x in xs {
                    self.expr(d, x);
                }
            }
            ExprKind::Assign(_, x)
            | ExprKind::Assert(x)
            | ExprKind::Panic(x)
            | ExprKind::Convert(x)
            | ExprKind::Dyn(x)
            | ExprKind::Super(x)
            | ExprKind::ArrayPointer(x)
            | ExprKind::Wait(x)
            | ExprKind::Join(x)
            | ExprKind::Not(x) => self.expr(d, x),
            ExprKind::Puts(x) | ExprKind::Return(x) => {
                if let Some(x) = x {
                    self.expr(d, x);
                }
            }
            ExprKind::Break { value, .. } | ExprKind::Next { value, .. } => {
                if let Some(x) = value {
                    self.expr(d, x);
                }
            }
            ExprKind::Field { recv, .. } => self.expr(d, recv),
            ExprKind::SetField { recv, value, .. } => {
                self.expr(d, recv);
                self.expr(d, value);
            }
            ExprKind::Call {
                recv, args, block, ..
            } => {
                if let Some(r) = recv {
                    self.line(d, "recv");
                    self.expr(d + 1, r);
                }
                for (n, a) in args.iter().enumerate() {
                    match a {
                        Some(a) => {
                            self.line(d, &format!("arg {n}"));
                            self.expr(d + 1, a);
                        }
                        None => self.line(d, &format!("arg {n} default")),
                    }
                }
                if let Some(b) = block {
                    self.line(
                        d,
                        &format!("block {} {}", Self::locals(&b.params), span(b.span)),
                    );
                    self.expr(d + 1, &b.body);
                }
            }
            ExprKind::AssertEq {
                cond,
                actual,
                expected,
                ..
            } => {
                self.expr(d, cond);
                self.expr(d, actual);
                self.expr(d, expected);
            }
            ExprKind::Proc {
                body,
                kept_by,
                copy_fix,
                ..
            } => {
                if let Some(k) = kept_by {
                    let call = k
                        .call
                        .as_ref()
                        .map_or("-".to_string(), |(c, p)| format!("{c:?} {p:?}"));
                    let var = k.var.as_ref().map_or("-".to_string(), |v| format!("{v:?}"));
                    self.line(d, &format!("kept_by {call} var {var} block {}", k.block));
                }
                if let Some(c) = copy_fix {
                    let mentions = ids(&c.mentions, |(name, spans)| {
                        format!("{name}[{}]", ids(spans, |s| span(*s)))
                    });
                    self.line(
                        d,
                        &format!("copy_fix {} {:?} {mentions}", span(c.at), c.indent),
                    );
                }
                self.expr(d, body);
            }
            ExprKind::Arena { arena, body } => {
                if let Some(a) = arena {
                    self.expr(d, a);
                }
                self.expr(d, body);
            }
            ExprKind::Scope { timeout, body, .. } => {
                if let Some(t) = timeout {
                    self.line(d, "timeout");
                    self.expr(d + 1, t);
                }
                self.expr(d, body);
            }
            ExprKind::Spawn { args, body, .. } => {
                for a in args {
                    self.line(d, "arg");
                    self.expr(d + 1, a);
                }
                self.expr(d, body);
            }
            ExprKind::ParMap { array, body, .. } => {
                self.expr(d, array);
                self.expr(d, body);
            }
            ExprKind::Detach { body, .. } => self.expr(d, body),
            ExprKind::ProcCall { recv, args, .. } => {
                self.expr(d, recv);
                for a in args {
                    self.expr(d, a);
                }
            }
            ExprKind::IsMember { value, .. } => self.expr(d, value),
            ExprKind::If { cond, then, els } => {
                self.expr(d, cond);
                self.expr(d, then);
                match els {
                    Some(x) => self.expr(d, x),
                    None => self.line(d, "no_else"),
                }
            }
            ExprKind::While { cond, body } => {
                self.expr(d, cond);
                self.expr(d, body);
            }
            ExprKind::And(a, b) | ExprKind::Or(a, b) => {
                self.expr(d, a);
                self.expr(d, b);
            }
        }
    }

    /// An expression's kind and its fields that aren't expressions.
    fn head(&self, e: &Expr) -> String {
        match &e.kind {
            ExprKind::Int(v) => format!("int {v}"),
            ExprKind::Float(v) => format!("float {v:?}"),
            ExprKind::Bool(b) => format!("bool {b}"),
            ExprKind::Char(c) => format!("char {c:?}"),
            ExprKind::Nil => "nil".to_string(),
            ExprKind::Str(s) => format!("str {s:?}"),
            ExprKind::Interp(_) => "interp".to_string(),
            ExprKind::Local(l) => format!("local _{}", l.0),
            ExprKind::Assign(l, _) => format!("assign _{}", l.0),
            ExprKind::SelfRef => "self".to_string(),
            ExprKind::Field { index, .. } => format!("field {index}"),
            ExprKind::SetField { index, .. } => format!("set_field {index}"),
            ExprKind::Call { func, targs, .. } => {
                let targs = if targs.is_empty() {
                    String::new()
                } else {
                    format!(" targs {}", self.tys(targs))
                };
                format!("call {}{targs}", self.func_ref(*func))
            }
            ExprKind::Yield(..) => "yield".to_string(),
            ExprKind::Puts(_) => "puts".to_string(),
            ExprKind::Assert(_) => "assert".to_string(),
            ExprKind::Panic(_) => "panic".to_string(),
            ExprKind::AssertEq { quote, .. } => format!("assert_eq quote {quote}"),
            ExprKind::Const(c) => format!("const C{}", c.0),
            ExprKind::IntParam(p) => format!("int_param P{}", p.0),
            ExprKind::ArrayLit(_) => "array".to_string(),
            ExprKind::Convert(_) => "convert".to_string(),
            ExprKind::Dyn(_) => "dyn".to_string(),
            ExprKind::Proc {
                params,
                captures,
                locals,
                ..
            } => format!(
                "proc params {} captures {} locals {}..{}",
                Self::locals(params),
                Self::locals(captures),
                locals.0,
                locals.1
            ),
            ExprKind::Super(_) => "super".to_string(),
            ExprKind::Arena { arena, .. } => {
                format!("arena{}", if arena.is_some() { " explicit" } else { "" })
            }
            ExprKind::Scope {
                parallel,
                scope,
                status,
                failed,
                errs,
                ..
            } => format!(
                "scope parallel {parallel} s _{} status _{} failed {} errs {}",
                scope.0,
                status.0,
                ids(failed, |f| f
                    .map_or("-".to_string(), |l| format!("_{}", l.0))),
                ids(errs, usize::to_string)
            ),
            ExprKind::Spawn {
                scope,
                parallel,
                site,
                params,
                captures,
                locals,
                errs,
                ..
            } => format!(
                "spawn s _{} parallel {parallel} site {site} params {} captures {} locals {}..{} errs {}",
                scope.0,
                Self::locals(params),
                Self::locals(captures),
                locals.0,
                locals.1,
                ids(errs, usize::to_string)
            ),
            ExprKind::ParMap {
                param,
                captures,
                locals,
                ..
            } => format!(
                "par_map param _{} captures {} locals {}..{}",
                param.0,
                Self::locals(captures),
                locals.0,
                locals.1
            ),
            ExprKind::Detach {
                captures, locals, ..
            } => format!(
                "detach captures {} locals {}..{}",
                Self::locals(captures),
                locals.0,
                locals.1
            ),
            ExprKind::PointerOf(l) => format!("pointer_of _{}", l.0),
            ExprKind::ArrayPointer(_) => "array_pointer".to_string(),
            ExprKind::SizeOf(t) => format!("size_of {} {}", self.tid(*t), self.name(*t)),
            ExprKind::Wait(_) => "wait".to_string(),
            ExprKind::Join(_) => "join".to_string(),
            ExprKind::ProcCall { catching, .. } => format!("proc_call catching {catching}"),
            ExprKind::IsMember { members, .. } => {
                format!("is_member {}", ids(members, usize::to_string))
            }
            ExprKind::If { .. } => "if".to_string(),
            ExprKind::While { .. } => "while".to_string(),
            ExprKind::Block(_) => "block".to_string(),
            ExprKind::And(..) => "and".to_string(),
            ExprKind::Or(..) => "or".to_string(),
            ExprKind::Not(_) => "not".to_string(),
            ExprKind::Return(_) => "return".to_string(),
            ExprKind::Break { block, .. } => format!("break block {block}"),
            ExprKind::Next { block, .. } => format!("next block {block}"),
            ExprKind::Error => "error".to_string(),
        }
    }
}
