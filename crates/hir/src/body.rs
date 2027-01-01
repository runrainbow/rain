//! Checking bodies: functions, field and parameter defaults, constants and
//! the entry file's statements.

use crate::collect::*;
use crate::program::*;
use rain_diagnostics::codes::{
    E0002, E0218, E0220, E0221, E0306, E0307, E0309, E0310, E0401, E0402, E0403, E0404, E0405,
    E0406, E0408, E0409, E0411, E0412, E0414, E0415, E0416, E0417, E0418, E0419, E0420, E0421,
    E0501, E0502, E0503, E0505, E0506, E0508, E0509, E0510, E0511, E0514, E0515, E0602, E0606,
    E0703, E0704, E0707, E0902, E0903, E0904, E0907, E0908, L0002, L0003, L0005, L0006, L0007,
    L0009,
};
use rain_diagnostics::suggest::closest;
use rain_diagnostics::{Applicability, Diagnostic, Edit, Fix, Span};
use rain_syntax::ast::{self, ExprKind as AK};
use std::collections::BTreeMap;

mod contracts;
mod patterns;

pub(crate) use contracts::misplaced_invariant;

/// What the surrounding code needs from an expression.
#[derive(Clone, Copy)]
pub(crate) enum Want {
    /// A value, of this type if known.
    Value(Option<Ty>),
    /// Nothing: a statement whose value is discarded.
    Discard,
}

impl Want {
    fn expected(self) -> Option<Ty> {
        match self {
            Want::Value(t) => t,
            Want::Discard => None,
        }
    }
}

/// An argument before it is matched to a parameter.
enum ArgIn<'e> {
    Ast(&'e ast::Expr),
    /// `mut expr`: lends the argument for writing.
    Mut(&'e ast::Expr),
    Typed(Expr),
    /// The call's block, always last.
    Block(&'e ast::Block),
}

struct CallArg<'e> {
    name: Option<&'e ast::Name>,
    value: ArgIn<'e>,
    span: Span,
}

fn ex(kind: ExprKind, ty: Ty, span: Span) -> Expr {
    Expr { kind, ty, span }
}

fn is_numeric_literal(e: &ast::Expr) -> bool {
    match &e.kind {
        AK::Int(_) | AK::Float(_) => true,
        AK::Unary {
            op: ast::UnOp::Neg,
            expr,
        } => matches!(expr.kind, AK::Int(_) | AK::Float(_)),
        AK::Paren(inner) => is_numeric_literal(inner),
        _ => false,
    }
}

/// Parses an integer literal: value and suffix.
fn parse_int(text: &str) -> Option<(u128, Option<&str>)> {
    let clean: String = text.chars().filter(|&c| c != '_').collect();
    let (digits, radix) = if let Some(r) = clean.strip_prefix("0x") {
        (r.to_string(), 16)
    } else if let Some(r) = clean.strip_prefix("0o") {
        (r.to_string(), 8)
    } else if let Some(r) = clean.strip_prefix("0b") {
        (r.to_string(), 2)
    } else {
        (clean, 10)
    };
    // `f` is a hex digit, so a hex literal's suffix can only be `i…` or `u…`.
    let suffix_chars: &[char] = if radix == 16 {
        &['i', 'u']
    } else {
        &['i', 'u', 'f']
    };
    let split = digits.find(suffix_chars).unwrap_or(digits.len());
    let (num, suffix) = digits.split_at(split);
    let suffix = if suffix.is_empty() {
        None
    } else {
        text.rfind(suffix).map(|i| &text[i..])
    };
    let value = u128::from_str_radix(num, radix).ok()?;
    Some((value, suffix))
}

impl<'a> Checker<'a> {
    pub fn check_bodies(&mut self, cache: Option<&dyn crate::BodyCache>) {
        // Field defaults, which also make the generated `new`'s parameter optional.
        while let Some(&(t, ..)) = self.pending_field_defaults.first() {
            self.ensure_field_defaults(t);
        }
        for c in 0..self.prog.consts.len() {
            self.ensure_const(ConstId(c as u32));
        }
        for i in 0..self.pending_fns.len() {
            let (id, span) = (self.pending_fns[i].id, self.pending_fns[i].span);
            self.set_def_span(id, span);
            // A dependency's body left out of its interface file: loaded,
            // never checked (there's no source for it here). Unless the
            // check leaves bodies out, and its record says its result
            // (the ownership check's included) still holds.
            if self.stripped(i) {
                let fresh = cache.is_some_and(|c| {
                    matches!(self.prog.func(id).body, FuncBody::Missing)
                        && c.skip(&self.prog.func_key(id), span, self.input.map)
                });
                if fresh {
                    self.prog.unchanged.insert(id);
                    if self.leave_out && cache.is_some_and(|c| !c.must_check()) {
                        self.check_defaults(i);
                        self.prog.skipped.insert(id);
                        continue;
                    }
                }
                self.load_stripped(i);
                continue;
            }
            // Unchanged and clean last time: the ownership check can reuse
            // its result even when the body is checked (its return or block
            // type is inferred from it; they're compared afterwards).
            let fresh = cache.is_some_and(|c| {
                matches!(self.prog.func(id).body, FuncBody::Missing)
                    && !self
                        .pending_def(i)
                        .body
                        .iter()
                        .any(crate::strip::uses_file_macros)
                    && c.skip(&self.prog.func_key(id), span, self.input.map)
            });
            if fresh {
                self.prog.unchanged.insert(id);
            }
            if let Some(c) = cache
                && fresh
                && self.leave_out
                && self.ret_state[id.0 as usize] == RetState::Known
                && !self.infer_block.contains(&id)
            {
                // A saved body, loaded instead of checked (builds).
                let key = self.prog.func_key(id);
                if let Some(body) = c.load(&key, span, &mut self.prog) {
                    self.check_defaults(i);
                    self.loaded_body(&body);
                    self.prog.funcs[id.0 as usize].body = FuncBody::Code(body);
                    self.prog.loaded.insert(id);
                    continue;
                }
                if !c.must_check() {
                    // Callers may still use its parameters' defaults.
                    self.check_defaults(i);
                    self.prog.skipped.insert(id);
                    continue;
                }
            }
            self.check_fn(i);
        }
        self.check_main(cache);
        self.check_tests(cache);
        if cache.is_some() {
            self.check_inlined_callees(cache);
        }
    }

    /// Checks type `t`'s field defaults if they haven't been yet: before
    /// its `new` is called (perhaps from a default of a type declared
    /// earlier), or in order.
    pub(crate) fn ensure_field_defaults(&mut self, t: TypeId) {
        let mut mine = Vec::new();
        let mut rest = Vec::new();
        for e in std::mem::take(&mut self.pending_field_defaults) {
            if e.0 == t {
                mine.push(e);
            } else {
                rest.push(e);
            }
        }
        self.pending_field_defaults = rest;
        let saved_env = std::mem::take(&mut self.generic_env);
        for (t, i, f, scope) in mine {
            if let Some(d) = &f.default {
                let ty = self.prog.ty(t).fields[i].ty;
                // A generic struct's defaults may name its parameters.
                self.generic_env = self.type_env(t);
                let mut cx = Cx::new(self, scope, None, false, Some(ty));
                let v = cx.value(d, Some(ty));
                let locals = std::mem::take(&mut cx.locals);
                let what = format!(
                    "field default {}.{}",
                    self.prog.ty(t).name,
                    self.prog.ty(t).fields[i].name
                );
                let v = self.default_thunk(v, locals, scope, &what);
                self.generic_env.clear();
                self.prog.types[t.0 as usize].fields[i].default = Some(v.clone());
                if let Some(&new) = self
                    .prog
                    .ty(t)
                    .class_methods
                    .get("new")
                    .and_then(|v| v.first())
                    && matches!(self.prog.func(new).body, FuncBody::Constructor(_))
                {
                    self.prog.funcs[new.0 as usize].params[i].default = Some(v);
                }
            }
        }
        self.generic_env = saved_env;
    }

    /// Records where every function with source is defined, before any
    /// body is checked.
    pub fn record_def_spans(&mut self) {
        for i in 0..self.pending_fns.len() {
            let (id, span) = (self.pending_fns[i].id, self.pending_fns[i].span);
            self.set_def_span(id, span);
        }
    }

    /// Records where function `id` is defined ([`Program::def_spans`]).
    fn set_def_span(&mut self, id: FuncId, span: Span) {
        // A type's hidden invariant method has no definition of its own:
        // its clauses are the type's (SPEC §3, "Contracts").
        if self.prog.func(id).name == crate::collect::INVARIANT {
            return;
        }
        let i = id.0 as usize;
        if self.prog.def_spans.len() <= i {
            self.prog.def_spans.resize(i + 1, None);
        }
        self.prog.def_spans[i] = Some(span);
    }

    /// For `main` or a test that `cache` says can be left out: `Some(Some(body))`
    /// with its saved body (builds), `Some(None)` to leave it out unchecked,
    /// or `None` to check it.
    fn saved_body(
        &mut self,
        cache: Option<&dyn crate::BodyCache>,
        key: &str,
        span: Span,
        allowed: bool,
    ) -> Option<Option<Body>> {
        let c = cache?;
        if !allowed || !c.skip(key, span, self.input.map) {
            return None;
        }
        self.saw_unchanged = true;
        if !self.leave_out {
            return None;
        }
        match c.load(key, span, &mut self.prog) {
            Some(b) => {
                self.loaded_body(&b);
                Some(Some(b))
            }
            None if c.must_check() => None,
            None => Some(None),
        }
    }

    /// Checks the bodies of `funcs` that a cache left out, and then those
    /// of the generic and yielding code they call ([`crate::Partial`]).
    pub(crate) fn check_left_out(&mut self, funcs: &[FuncId]) {
        for f in funcs {
            if self.prog.skipped.remove(f)
                && let Some(i) = self.fn_source[f.0 as usize]
            {
                self.check_fn(i);
            }
        }
        self.check_inlined_callees(None);
    }

    /// Checks the bodies of skipped functions that checked code depends
    /// on: generic code and methods that yield, whose bodies become part of
    /// their callers when lowered.
    ///
    /// With `cache`, also the generic code that lowering compiled for the
    /// checked functions last time ([`crate::BodyCache::needs`]): lowering
    /// will likely ask for it again, through interface values or drops.
    fn check_inlined_callees(&mut self, cache: Option<&dyn crate::BodyCache>) {
        let mut scanned = std::collections::BTreeSet::new();
        let mut by_key: Option<BTreeMap<String, FuncId>> = None;
        loop {
            let mut need = Vec::new();
            for i in 0..self.prog.funcs.len() {
                if !matches!(self.prog.funcs[i].body, FuncBody::Code(_)) {
                    continue;
                }
                if !scanned.insert(i) {
                    continue;
                }
                if let Some(c) = cache
                    && !self.prog.skipped.is_empty()
                {
                    let id = FuncId(i as u32);
                    let wanted = c.needs(&self.prog.func_key(id));
                    if !wanted.is_empty() {
                        let keys = by_key.get_or_insert_with(|| {
                            self.prog
                                .func_keys()
                                .into_iter()
                                .enumerate()
                                .map(|(j, k)| (k, FuncId(j as u32)))
                                .collect()
                        });
                        need.extend(
                            wanted
                                .iter()
                                .filter_map(|k| keys.get(k))
                                .filter(|g| self.prog.skipped.contains(g)),
                        );
                    }
                }
                let FuncBody::Code(body) = &self.prog.funcs[i].body else {
                    continue;
                };
                let mut calls = Vec::new();
                body.expr.calls(&mut calls);
                for p in &self.prog.funcs[i].params {
                    if let Some(d) = &p.default {
                        d.calls(&mut calls);
                    }
                }
                need.extend(calls.into_iter().filter(|f| {
                    self.prog.skipped.contains(f)
                        && (self.prog.func(*f).block.is_some()
                            || !self.prog.generic_params(*f).is_empty())
                }));
            }
            if need.is_empty() {
                return;
            }
            for f in need {
                if self.prog.skipped.remove(&f)
                    && let Some(i) = self.fn_source[f.0 as usize]
                {
                    self.check_fn(i);
                }
            }
        }
    }

    /// Checks function `pending_fns[i]`'s parameter defaults, once.
    pub(crate) fn check_defaults(&mut self, i: usize) {
        let (id, def, scope) = (
            self.pending_fns[i].id,
            self.pending_def(i),
            self.pending_fns[i].scope,
        );
        if !self.defaults_done.insert(id) {
            return;
        }
        let env = self.func_env(id);
        let saved_env = std::mem::replace(&mut self.generic_env, env);
        let req = self.prog.requires.get(&id).cloned().unwrap_or_default();
        let saved_req = std::mem::replace(&mut self.requiring, req);
        let self_ty = match self.prog.func(id).owner {
            Owner::Free => None,
            Owner::Instance(t) | Owner::Class(t) => Some(t),
        };
        for (pi, p) in def.params.iter().enumerate() {
            if let Some(d) = &p.default {
                let ty = self.prog.func(id).params[pi].ty;
                let mut cx = Cx::new(self, scope, self_ty, false, None);
                let v = cx.value(d, Some(ty));
                let locals = std::mem::take(&mut cx.locals);
                let owner = match self.prog.func(id).owner {
                    Owner::Free => String::new(),
                    Owner::Instance(t) => format!("{}#", self.prog.ty(t).name),
                    Owner::Class(t) => format!("{}.", self.prog.ty(t).name),
                };
                let what = format!("parameter default {owner}{} {pi}", self.prog.func(id).name);
                let v = self.default_thunk(v, locals, scope, &what);
                self.prog.funcs[id.0 as usize].params[pi].default = Some(v);
            }
        }
        self.generic_env = saved_env;
        self.requiring = saved_req;
    }

    /// A default value is copied into each call that leaves it out, so it
    /// can't use locals of its own (a hash literal makes one): such a
    /// default becomes a call to a private function holding it.
    fn default_thunk(&mut self, v: Expr, locals: Vec<LocalDef>, scope: Scope, what: &str) -> Expr {
        if locals.is_empty() || v.ty == Ty::Error {
            return v;
        }
        let (ty, span) = (v.ty, v.span);
        let file = self.file_id(scope);
        // In a generic type, the function is generic over its parameters,
        // and each use passes them on.
        let type_params: Vec<ParamId> = self.generic_env.iter().map(|(_, p)| *p).collect();
        let targs: Vec<Ty> = type_params.iter().map(|p| Ty::Param(*p)).collect();
        // Named after what it computes (`<constant A>`, `<field default
        // P.list>`), so each thunk has a linker symbol of its own (native
        // code names functions by drop, name and arity) that is the same in
        // every build and in every drop that calls it.
        let id = self.new_func(
            FuncDef {
                name: format!("<{what}>"),
                owner: Owner::Free,
                type_params,
                block: None,
                params: Vec::new(),
                ret: ty,
                body: FuncBody::Code(Body {
                    locals,
                    expr: v,
                    exit: span,
                    contracts: None,
                }),
                // Not private: calls in other drops reach it (a default is
                // copied into each call), so a drop's library must keep it.
                // Its name can't be written in Rain, and `rain doc` skips it.
                private: false,
                private_drop: false,
                drop: scope.drop,
                file,
                span,
            },
            true,
        );
        ex(
            ExprKind::Call {
                func: id,
                recv: None,
                args: Vec::new(),
                targs,
                block: None,
            },
            ty,
            span,
        )
    }

    /// Methods named `name` on a value of type `ty`: its own, then those of
    /// the interfaces it includes (their concrete methods are mixed in) or,
    /// for a type parameter, of its constraints.
    pub(crate) fn methods_of(&mut self, ty: Ty, name: &str) -> Vec<FuncId> {
        let mut out: Vec<FuncId> = Vec::new();
        if let Some((t, _)) = self.prog.head(ty)
            && let Some(v) = self.prog.ty(t).methods.get(name)
        {
            out.extend(v.iter().copied());
        }
        for i in self.interfaces_of(ty) {
            let Some((m, _)) = self.prog.head(i) else {
                continue;
            };
            let Some(v) = self.prog.ty(m).methods.get(name).cloned() else {
                continue;
            };
            for f in v {
                // A method of the same count of arguments replaces it, but
                // one that yields doesn't replace one that doesn't (`count`
                // and `count { ... }`).
                let ar = self.prog.func(f).params.len();
                let yields = self.prog.func(f).block.is_some();
                if !out.iter().any(|g| {
                    self.prog.func(*g).params.len() == ar
                        && self.prog.func(*g).block.is_some() == yields
                }) {
                    out.push(f);
                }
            }
        }
        out
    }

    /// Sets constant `c`'s `keep_by`, the `clone` lowering copies it with
    /// where it's kept, when a body reads it: a hidden constant (a regex
    /// literal), and a `String` or an `Array` of `Clone` values (SPEC §3,
    /// Q18). Other constants stay lent (E0306 where kept).
    fn keep_by_clone(&mut self, c: ConstId) {
        let (kept, hidden, ty) = {
            let k = &self.prog.consts[c.0 as usize];
            (k.keep_by.is_some(), k.hidden, k.ty)
        };
        if kept || !(hidden || self.copied_where_kept(ty)) {
            return;
        }
        let clone = self
            .methods_of(ty, "clone")
            .into_iter()
            .find(|f| self.prog.func(*f).params.is_empty());
        self.prog.consts[c.0 as usize].keep_by = clone;
    }

    /// Whether a constant of type `ty` is copied where it's kept: a
    /// `String`, or an `Array` whose elements are `Clone` (SPEC §3, Q18).
    fn copied_where_kept(&mut self, ty: Ty) -> bool {
        if self.prog.prim_of(ty) == Some(Prim::String) {
            return true;
        }
        let Some((t, targs)) = self.prog.head(ty) else {
            return false;
        };
        self.prog.ty(t).kind == TypeKind::Primitive(Prim::Array)
            && self
                .methods_of(targs[0], "clone")
                .iter()
                .any(|f| self.prog.func(*f).params.is_empty())
    }

    /// A body loaded instead of checked: what checking it would have
    /// recorded outside it (the `keep_by` of the regex constants it reads).
    fn loaded_body(&mut self, body: &Body) {
        fn consts(e: &Expr, out: &mut Vec<ConstId>) {
            if let ExprKind::Const(c) = e.kind {
                out.push(c);
            }
            for c in e.children() {
                consts(c, out);
            }
        }
        let mut cs = Vec::new();
        consts(&body.expr, &mut cs);
        for c in cs {
            self.keep_by_clone(c);
        }
    }

    pub fn ensure_const(&mut self, c: ConstId) -> Ty {
        match self.const_state[c.0 as usize] {
            RetState::Known => return self.prog.consts[c.0 as usize].ty,
            RetState::InProgress => {
                let span = self.prog.consts[c.0 as usize].span;
                self.err(
                    Diagnostic::new(&E0418, "this constant's value refers to itself").at(span),
                );
                return Ty::Error;
            }
            RetState::Pending => {}
        }
        self.const_state[c.0 as usize] = RetState::InProgress;
        let Some(&(_, value, scope)) = self.pending_consts.iter().find(|(id, _, _)| *id == c)
        else {
            self.const_state[c.0 as usize] = RetState::Known;
            return Ty::Error;
        };
        let mut cx = Cx::new(self, scope, None, false, None);
        let v = cx.value(value, None);
        // A value that needs temporaries (a hash literal) is computed by a
        // function of its own, as a default is.
        let locals = std::mem::take(&mut cx.locals);
        let what = format!("constant {}", self.prog.consts[c.0 as usize].name);
        let v = self.default_thunk(v, locals, scope, &what);
        let ty = v.ty;
        if let Some(t) = self.finalized_type(ty, 0) {
            let span = self.prog.consts[c.0 as usize].span;
            let tn = self.prog.ty(t).name.clone();
            let cn = self.prog.consts[c.0 as usize].name.clone();
            let why = if Ty::Named(t) == ty {
                format!("`{tn}` has `finalize`")
            } else {
                format!("its field of type `{tn}` has `finalize`")
            };
            self.err(
                Diagnostic::new(
                    &rain_diagnostics::codes::E0312,
                    format!("constant `{cn}` can't hold a {}: {why}, which would never run", self.prog.ty_name(ty)),
                )
                .at(span)
                .help("constants live until the program ends; create the value where it's used instead"),
            );
        }
        self.prog.consts[c.0 as usize].ty = ty;
        self.prog.consts[c.0 as usize].value = Some(v);
        self.const_state[c.0 as usize] = RetState::Known;
        ty
    }

    /// The type with `finalize` inside `ty` (itself, or through fields), if
    /// any.
    fn finalized_type(&self, ty: Ty, depth: usize) -> Option<TypeId> {
        let Ty::Named(t) = ty else { return None };
        let def = self.prog.ty(t);
        if def.kind != TypeKind::Struct || depth > 64 {
            return None;
        }
        if def.methods.contains_key("finalize") {
            return Some(t);
        }
        def.fields
            .iter()
            .find_map(|f| self.finalized_type(f.ty, depth + 1))
    }

    /// Makes sure function `id` has a known return type, checking its body
    /// now if it's a private method whose return type is inferred.
    /// Checks a function's body now if it hasn't been (for a private
    /// method whose block type comes from its body).
    pub fn ensure_body(&mut self, id: FuncId) {
        if let Some(i) = self.fn_source[id.0 as usize] {
            self.check_fn(i);
        }
    }

    pub fn ensure_ret(&mut self, id: FuncId, use_span: Span) -> Ty {
        match self.ret_state[id.0 as usize] {
            RetState::Known => self.prog.func(id).ret,
            RetState::InProgress => {
                let name = self.prog.func(id).name.clone();
                self.err(
                    Diagnostic::new(
                        &E0406,
                        format!("`{name}` calls itself, so its return type can't be inferred"),
                    )
                    .at(use_span)
                    .help(format!(
                        "write the return type: `private def {name}(...) : Type`"
                    )),
                );
                Ty::Error
            }
            RetState::Pending => {
                if let Some(i) = self.fn_source[id.0 as usize] {
                    self.check_fn(i);
                }
                self.prog.func(id).ret
            }
        }
    }

    /// Whether function `pending_fns[i]`'s body was left out of its drop's
    /// interface file, which the program was loaded from.
    pub(crate) fn stripped(&mut self, i: usize) -> bool {
        let p = &self.pending_fns[i];
        if p.derived || self.input.drops[p.scope.drop].stripped.is_none() {
            return false;
        }
        crate::strip::strippable(&self.pending_def(i))
    }

    /// Loads function `pending_fns[i]`'s body from its drop's interface
    /// file, as checking it would have given it ([`Checker::stripped`]).
    /// One that can't be loaded goes in [`Program::unloadable`].
    pub(crate) fn load_stripped(&mut self, i: usize) {
        let (id, span, drop) = (
            self.pending_fns[i].id,
            self.pending_fns[i].span,
            self.pending_fns[i].scope.drop,
        );
        if !matches!(self.prog.func(id).body, FuncBody::Missing) || self.done_fns.contains(&id) {
            return;
        }
        self.done_fns.push(id);
        self.check_defaults(i);
        self.prog.skipped.remove(&id);
        let key = self.prog.func_key(id);
        let saved = self.input.drops[drop].stripped.and_then(|s| s.body(&key));
        let body = saved.and_then(|b| self.names.decode(&mut self.prog, b, span));
        match body {
            Some(body) => {
                self.loaded_body(&body);
                self.prog.funcs[id.0 as usize].body = FuncBody::Code(body);
                self.prog.from_interface.insert(id);
            }
            None => {
                self.prog.unloadable.insert(id);
            }
        }
    }

    pub(crate) fn check_fn(&mut self, i: usize) {
        if self.stripped(i) {
            self.load_stripped(i);
            return;
        }
        let (id, def, scope, item_span) = (
            self.pending_fns[i].id,
            self.pending_def(i),
            self.pending_fns[i].scope,
            self.pending_fns[i].span,
        );
        if !matches!(self.prog.func(id).body, FuncBody::Missing)
            && !matches!(self.prog.func(id).body, FuncBody::Intrinsic)
        {
            return;
        }
        if self.done_fns.contains(&id) {
            return;
        }
        self.done_fns.push(id);
        // Generic names the body may use; restored after, since checking a
        // body can check another (inferred return types).
        let env = self.func_env(id);
        let saved_env = std::mem::replace(&mut self.generic_env, env);
        let req = self.prog.requires.get(&id).cloned().unwrap_or_default();
        let saved_req = std::mem::replace(&mut self.requiring, req);
        let inferring = self.ret_state[id.0 as usize] == RetState::Pending;
        if inferring {
            self.ret_state[id.0 as usize] = RetState::InProgress;
        }
        let owner = self.prog.func(id).owner;
        let (self_ty, instance) = match owner {
            Owner::Free => (None, false),
            Owner::Instance(t) => (Some(t), true),
            Owner::Class(t) => (Some(t), false),
        };
        // Parameter defaults, checked without access to other parameters.
        self.check_defaults(i);
        if matches!(self.prog.func(id).body, FuncBody::Intrinsic) {
            if let Some(first) = def.body.first() {
                self.err(
                    Diagnostic::new(&E0418, "an `@[Intrinsic]` method has an empty body")
                        .at(first.span),
                );
            }
            self.generic_env = saved_env;
            self.requiring = saved_req;
            return;
        }
        let declared = if inferring {
            None
        } else {
            Some(self.prog.func(id).ret)
        };
        let nil = self.prog.prim(Prim::Nil);
        let mut cx = Cx::new(self, scope, self_ty, instance, declared);
        cx.func = Some(id);
        for (pi, p) in def.params.iter().enumerate() {
            let ty = cx.ck.prog.func(id).params[pi].ty;
            cx.declare(&p.name.text, ty, p.name.span);
        }
        let yields = cx.ck.prog.func(id).block.is_some();
        let contracts = cx.check_contract(id, &def.contracts, declared, yields);
        let discard = declared == Some(nil);
        let mut body = if discard {
            let b = cx.block(&def.body, Want::Discard, def_span(&def));
            if def.ret.is_none() {
                cx.dropped_value_lint(&def, &b);
            }
            let span = b.span;
            ex(
                ExprKind::Block(vec![b, ex(ExprKind::Nil, nil, span)]),
                nil,
                span,
            )
        } else {
            cx.block(&def.body, Want::Value(declared), def_span(&def))
        };
        if let Some(t) = declared
            && !discard
        {
            body = cx.coerce(body, t, "the method's return type");
        }
        let ret = if inferring {
            let mut t = body.ty;
            for r in std::mem::take(&mut cx.returns) {
                if t == Ty::Never || t == Ty::Error {
                    t = r;
                } else if r != t && r != Ty::Never && r != Ty::Error {
                    let (a, b) = (cx.ck.prog.ty_name(t), cx.ck.prog.ty_name(r));
                    cx.ck.err(
                        Diagnostic::new(&E0403, format!("this method returns both {a} and {b}"))
                            .at(def.name.span)
                            .help("give it a return type, or make every path return the same type"),
                    );
                    t = Ty::Error;
                    break;
                }
            }
            if t == Ty::Never { nil } else { t }
        } else {
            cx.ck.prog.func(id).ret
        };
        cx.arena_lint();
        let ret_lent = cx.lent_iterator_ty(cx.ck.prog.func(id).ret);
        cx.lent_iterators(&body, !ret_lent);
        cx.link_proc_vars(&mut body);
        let locals = std::mem::take(&mut cx.locals);
        let exit = if def.one_line {
            def.body.first().map_or(body.span, |e| e.span)
        } else {
            self.end_keyword(item_span)
        };
        self.prog.funcs[id.0 as usize].body = FuncBody::Code(Body {
            locals,
            expr: body,
            exit,
            contracts,
        });
        self.prog.funcs[id.0 as usize].ret = ret;
        self.ret_state[id.0 as usize] = RetState::Known;
        if def.ret.is_none() {
            self.check_predicate(&def.name, ret);
        }
        self.generic_env = saved_env;
        self.requiring = saved_req;
    }

    pub(crate) fn check_tests(&mut self, cache: Option<&dyn crate::BodyCache>) {
        let nil = self.prog.prim(Prim::Nil);
        for (name, span, body, scope, kind, params) in std::mem::take(&mut self.pending_tests) {
            if kind != ast::TestKind::Test {
                self.check_property(name, span, body, scope, kind, params);
                continue;
            }
            let drop_name = self.input.drops[scope.drop].name.clone();
            let test_key = crate::program::test_key(&drop_name, name);
            self.saw_unchanged = false;
            let saved = self.saved_body(
                cache,
                &test_key,
                span,
                !body.iter().any(crate::strip::uses_file_macros),
            );
            if let Some(saved) = saved {
                let file = self.file_id(scope);
                let id = self.new_func(
                    FuncDef {
                        name: format!("test {name:?}"),
                        owner: Owner::Free,
                        type_params: Vec::new(),
                        block: None,
                        params: Vec::new(),
                        ret: nil,
                        body: saved.clone().map_or(FuncBody::Missing, FuncBody::Code),
                        private: true,
                        private_drop: false,
                        drop: scope.drop,
                        file,
                        span,
                    },
                    true,
                );
                self.set_def_span(id, span);
                self.prog.unchanged.insert(id);
                if saved.is_some() {
                    self.prog.loaded.insert(id);
                } else {
                    self.prog.skipped.insert(id);
                }
                self.prog.tests.push(TestDef {
                    name: name.to_string(),
                    func: id,
                    drop: scope.drop,
                    span,
                    kind,
                    describe: None,
                });
                continue;
            }
            let mut cx = Cx::new(self, scope, None, false, Some(nil));
            let b = cx.block(body, Want::Discard, span);
            let expr = ex(
                ExprKind::Block(vec![b, ex(ExprKind::Nil, nil, span)]),
                nil,
                span,
            );
            cx.arena_lint();
            cx.lent_iterators(&expr, true);
            let locals = std::mem::take(&mut cx.locals);
            let file = cx.ck.file_id(scope);
            let exit = self.end_keyword(span);
            let id = self.new_func(
                FuncDef {
                    name: format!("test {name:?}"),
                    owner: Owner::Free,
                    type_params: Vec::new(),
                    block: None,
                    params: Vec::new(),
                    ret: nil,
                    body: FuncBody::Code(Body {
                        locals,
                        expr,
                        exit,
                        contracts: None,
                    }),
                    private: true,
                    private_drop: false,
                    drop: scope.drop,
                    file,
                    span,
                },
                true,
            );
            self.set_def_span(id, span);
            if std::mem::take(&mut self.saw_unchanged) {
                self.prog.unchanged.insert(id);
            }
            self.prog.tests.push(TestDef {
                name: name.to_string(),
                func: id,
                drop: scope.drop,
                span,
                kind,
                describe: None,
            });
        }
    }

    /// A `property` or `fuzz` block: a function that draws its inputs from
    /// `TestGen.start` (generated code) and runs the body, panicking when a
    /// property is false; for a property, also a function that draws the
    /// same inputs and prints them.
    fn check_property(
        &mut self,
        name: &str,
        span: Span,
        body: &[ast::Expr],
        scope: Scope,
        kind: ast::TestKind,
        params: &[ast::Param],
    ) {
        let nil = self.prog.prim(Prim::Nil);
        let bool_ty = self.prog.prim(Prim::Bool);
        let from = scope.drop;
        let at = params.first().map_or(span, |p| p.span);
        let mut text = String::from("__rain_gen = TestGen.start\n");
        let mut ok = true;
        if kind == ast::TestKind::Fuzz {
            let bytes = matches!(params, [p] if p.ty.as_ref().is_some_and(|t| {
                let ty = self.resolve_ty(t, scope);
                self.prog.ty_name(ty) == "Array(UInt8)"
            }));
            if !bytes {
                self.err(
                    Diagnostic::new(
                        &E0420,
                        "a `fuzz` block takes one input, `data : Array(UInt8)`",
                    )
                    .at(at)
                    .help("write `fuzz \"name\" do |data : Array(UInt8)| ... end`"),
                );
                return;
            }
            let _ = writeln_str(
                &mut text,
                &format!("{} = __rain_gen.bytes!", params[0].name.text),
            );
        } else {
            let mut n = 0;
            for p in params {
                let Some(t) = &p.ty else { continue };
                let ty = self.resolve_ty(t, scope);
                if ty == Ty::Error {
                    ok = false;
                    continue;
                }
                if let Err(what) = self.gen_stmts(ty, &p.name.text, from, "", &mut text, &mut n, 0)
                {
                    self.err(
                        Diagnostic::new(&E0420, format!("can't generate inputs of type {what}"))
                            .at(p.span)
                            .help("generated types: numbers, Bool, Char, String, arrays, hashes, nilable types, plain enums, and structs of those"),
                    );
                    ok = false;
                }
            }
        }
        if !ok {
            return;
        }
        let parsed = rain_syntax::parse_at(&text, at);
        let prologue: &[ast::Expr] = &parsed.file.items;
        let file = self.file_id(scope);
        let exit = self.end_keyword(span);
        let mut cx = Cx::new(self, scope, None, false, Some(nil));
        let mut stmts: Vec<Expr> = prologue.iter().map(|s| cx.expr(s, Want::Discard)).collect();
        if kind == ast::TestKind::Property {
            let b = cx.block(body, Want::Value(None), span);
            if b.ty == bool_ty {
                let okv = cx.declare("__rain_property_ok", bool_ty, span);
                stmts.push(ex(ExprKind::Assign(okv, Box::new(b)), bool_ty, span));
                let check = rain_syntax::parse_at(
                    "panic(\"the property was false for these inputs\") unless __rain_property_ok\n",
                    body.last().map_or(span, |s| s.span),
                );
                let check: &[ast::Expr] = &check.file.items;
                for s in check {
                    stmts.push(cx.expr(s, Want::Discard));
                }
            } else {
                if !matches!(b.ty, Ty::Error | Ty::Never) && b.ty != nil {
                    let got = cx.name(b.ty);
                    cx.err(
                        Diagnostic::new(
                            &E0421,
                            format!("a property's block must end with a Bool, not {got}"),
                        )
                        .at(body.last().map_or(span, |s| s.span))
                        .help(
                            "end with the condition that must hold, like `decode(encode(x)) == x`",
                        ),
                    );
                }
                stmts.push(b);
            }
        } else {
            stmts.push(cx.block(body, Want::Discard, span));
        }
        stmts.push(ex(ExprKind::Nil, nil, span));
        let expr = ex(ExprKind::Block(stmts), nil, span);
        cx.arena_lint();
        cx.lent_iterators(&expr, true);
        let locals = std::mem::take(&mut cx.locals);
        let id = self.new_func(
            FuncDef {
                name: format!("{} {name:?}", kind.keyword()),
                owner: Owner::Free,
                type_params: Vec::new(),
                block: None,
                params: Vec::new(),
                ret: nil,
                body: FuncBody::Code(Body {
                    locals,
                    expr,
                    exit,
                    contracts: None,
                }),
                private: true,
                private_drop: false,
                drop: scope.drop,
                file,
                span,
            },
            true,
        );
        self.set_def_span(id, span);
        let mut describe = None;
        if kind == ast::TestKind::Property {
            // The same draws into hidden names (an input may be called `p`).
            let mut text2 = String::from("__rain_gen = TestGen.start\n");
            let mut n = 0;
            for p in params {
                let Some(t) = &p.ty else { continue };
                let ty = self.resolve_ty(t, scope);
                let var = format!("__rain_in_{}", p.name.text);
                let _ = self.gen_stmts(ty, &var, from, "", &mut text2, &mut n, 0);
            }
            for p in params {
                let _ = writeln_str(
                    &mut text2,
                    &format!(
                        "print(\"{} = \")\np(__rain_in_{})",
                        p.name.text, p.name.text
                    ),
                );
            }
            let parsed = rain_syntax::parse_at(&text2, at);
            let items: &[ast::Expr] = &parsed.file.items;
            let mut cx = Cx::new(self, scope, None, false, Some(nil));
            let mut stmts: Vec<Expr> = items.iter().map(|s| cx.expr(s, Want::Discard)).collect();
            stmts.push(ex(ExprKind::Nil, nil, span));
            let expr = ex(ExprKind::Block(stmts), nil, span);
            let locals = std::mem::take(&mut cx.locals);
            let d = self.new_func(
                FuncDef {
                    name: format!("describe {name:?}"),
                    owner: Owner::Free,
                    type_params: Vec::new(),
                    block: None,
                    params: Vec::new(),
                    ret: nil,
                    body: FuncBody::Code(Body {
                        locals,
                        expr,
                        exit,
                        contracts: None,
                    }),
                    private: true,
                    private_drop: false,
                    drop: scope.drop,
                    file,
                    span,
                },
                true,
            );
            describe = Some(d);
        }
        self.prog.tests.push(TestDef {
            name: name.to_string(),
            func: id,
            drop: scope.drop,
            span,
            kind,
            describe,
        });
    }

    pub(crate) fn check_main(&mut self, cache: Option<&dyn crate::BodyCache>) {
        let stmts = std::mem::take(&mut self.main_stmts);
        let Some(&(_, scope)) = stmts.first() else {
            return;
        };
        let nil = self.prog.prim(Prim::Nil);
        let whole = Span::new(
            stmts[0].0.span.file,
            stmts[0].0.span.start as usize,
            stmts.last().expect("non-empty").0.span.end as usize,
        );
        let key = format!("{}|main", self.input.drops[scope.drop].name);
        let plain = !stmts.iter().any(|(s, _)| crate::strip::uses_file_macros(s));
        self.saw_unchanged = false;
        if let Some(saved) = self.saved_body(cache, &key, whole, plain) {
            let file = self.file_id(scope);
            let id = self.new_func(
                FuncDef {
                    name: "main".into(),
                    owner: Owner::Free,
                    type_params: Vec::new(),
                    block: None,
                    params: Vec::new(),
                    ret: nil,
                    body: saved.clone().map_or(FuncBody::Missing, FuncBody::Code),
                    private: true,
                    private_drop: false,
                    drop: scope.drop,
                    file,
                    span: whole,
                },
                true,
            );
            self.set_def_span(id, whole);
            self.prog.unchanged.insert(id);
            if saved.is_some() {
                self.prog.loaded.insert(id);
            } else {
                self.prog.skipped.insert(id);
            }
            self.prog.main = Some(id);
            return;
        }
        let mut cx = Cx::new(self, scope, None, false, Some(nil));
        let mut out = Vec::new();
        for (s, _) in &stmts {
            cx.stmt = Some(s.span);
            let e = cx.expr(s, Want::Discard);
            cx.stmt = None;
            cx.check_discarded(s, &e);
            out.push(e);
        }
        let span = Span::new(
            stmts[0].0.span.file,
            stmts[0].0.span.start as usize,
            stmts.last().expect("non-empty").0.span.end as usize,
        );
        out.push(ex(ExprKind::Nil, nil, span));
        let exit = stmts.last().expect("non-empty").0.span;
        cx.arena_lint();
        let mut expr = ex(ExprKind::Block(out), nil, span);
        cx.lent_iterators(&expr, true);
        cx.link_proc_vars(&mut expr);
        let locals = std::mem::take(&mut cx.locals);
        let file = cx.ck.file_id(scope);
        let id = self.new_func(
            FuncDef {
                name: "main".into(),
                owner: Owner::Free,
                type_params: Vec::new(),
                block: None,
                params: Vec::new(),
                ret: nil,
                body: FuncBody::Code(Body {
                    locals,
                    expr,
                    exit,
                    contracts: None,
                }),
                private: true,
                private_drop: false,
                drop: scope.drop,
                file,
                span,
            },
            true,
        );
        self.set_def_span(id, span);
        if std::mem::take(&mut self.saw_unchanged) {
            self.prog.unchanged.insert(id);
        }
        self.prog.main = Some(id);
    }
}

/// Appends a line.
fn writeln_str(out: &mut String, line: &str) -> std::fmt::Result {
    out.push_str(line);
    out.push('\n');
    Ok(())
}

/// A Rain string literal for `s`.
fn rain_literal(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '#' => out.push_str("\\#"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn def_span(def: &ast::Def) -> Span {
    def.name.span
}

/// Checks one body.
struct Cx<'c, 'a> {
    ck: &'c mut Checker<'a>,
    /// Templates expanded so far, naming each one's string.
    templates: usize,
    scope: Scope,
    self_ty: Option<TypeId>,
    instance: bool,
    locals: Vec<LocalDef>,
    names: Vec<(String, LocalId)>,
    /// Locals first assigned by a plain `name = value`, whose type came
    /// from that value: E0403 offers to write a wider type there.
    untyped: Vec<LocalId>,
    /// The `if`s and `case ... when`s being checked, innermost last: how
    /// many names were in scope when each began, and when its current arm
    /// began. A name bound between the two is in an earlier arm.
    constructs: Vec<(usize, usize)>,
    /// Locals that a name got in one arm because its earlier binding, of
    /// another type, is in an earlier arm (SPEC §3): out of scope when
    /// the arm ends.
    arm_locals: Vec<LocalId>,
    /// Declared return type; `None` while inferring it.
    ret: Option<Ty>,
    /// Types of `return` values seen while inferring.
    returns: Vec<Ty>,
    /// Enclosing loops and blocks, innermost last: what `next` and `break`
    /// leave.
    jumps: Vec<Jump>,
    /// How many `unsafe` blocks enclose the current expression.
    unsafe_depth: usize,
    func: Option<FuncId>,
    /// Flow typing: places (variables and fields) whose union type is
    /// narrowed here, to the type they're known to have (SPEC §6). Absent
    /// means the declared type.
    narrow: BTreeMap<NKey, Ty>,
    /// Proc bodies being checked, innermost last.
    procs: Vec<ProcFrame>,
    /// Explicit arenas used by `use` blocks: how often, and where first (for
    /// the lint that suggests `arena do`).
    arena_uses: BTreeMap<LocalId, (usize, Span)>,
    /// `scope` blocks being checked, innermost last.
    scope_frames: Vec<ScopeFrame>,
    /// While a `case` guard is checked: every place it may change, and
    /// where (E0511, SPEC §6).
    guard_changes: Option<Vec<(NKey, Span)>>,
    /// Set while a `->` proc that a call's argument or a variable's value
    /// is checked: what keeps it, for messages about its captures.
    kept_hint: Option<KeptBy>,
    /// Set while a `->` proc is checked as an argument whose expected
    /// proc type returns a generic parameter the call infers (`map(f : T
    /// -> U) forall U`): its return type is inferred from its body, and the
    /// call learns `U` from it.
    infer_proc_ret: bool,
    /// Variables holding a proc that were passed to a call: the call and
    /// the parameter (`link_proc_vars`).
    proc_vars: Vec<(LocalId, String, String)>,
    /// The statement being checked, innermost (`block`).
    stmt: Option<Span>,
    /// Names bound in a condition inside `||`, and the `||`'s span: the
    /// body isn't narrowed by them, which E0503 explains (SPEC §4).
    or_bound: BTreeMap<LocalId, Span>,
    /// While a contract clause is checked: what `old` and `result` do.
    clause: contracts::ClauseState,
}

/// What a block given to a call is (SPEC §8).
enum BlockTarget {
    /// The proc for the parameter at this index.
    Param(usize),
    /// The block the method yields to, or none: checked as a yielded
    /// block (which reports a method that doesn't take one).
    Yield,
    /// Unclear which (reported).
    Ambiguous,
}

/// A proc body or a spawned block being checked: its locals start at
/// `base`; variables from before it that it names are its captures (SPEC
/// §8, §9).
struct ProcFrame {
    base: u32,
    captures: Vec<LocalId>,
    /// "a proc" or "a spawned block", for messages.
    what: &'static str,
    /// It owns its captures and may change them (a detached fiber).
    owns: bool,
    /// The call that keeps it, for a proc made as a call's argument.
    kept_by: Option<KeptBy>,
    /// The statement it's made in, for `rain fix`'s copies (a `->` proc
    /// or a kept block).
    stmt: Option<Span>,
}

/// A `scope` block being checked (SPEC §9).
struct ScopeFrame {
    /// Its `s`.
    local: LocalId,
    /// How many proc frames enclosed it: its own code is at that depth.
    procs: usize,
    /// Each spawn site's value type.
    sites: Vec<Ty>,
    /// `scope(parallel: true)`: its fibers may run on other threads.
    parallel: bool,
}

/// What `next` and `break` leave.
#[derive(Clone, Copy, Debug)]
enum Jump {
    /// A `while` or `until` loop.
    Loop,
    /// A block: `next v` gives `v` to the `yield` (of type `block`, `None`
    /// when its value is ignored); `break v` makes `v` the call's result
    /// (of type `call`).
    Block { block: Option<Ty>, call: Ty },
    /// A `scope` block, which can't be left early (E0704).
    Scope,
}

/// What a narrowing is about: a variable or `self`, and a path of fields
/// (reached directly or through getters).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct NKey {
    base: NBase,
    fields: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum NBase {
    Local(LocalId),
    SelfRef,
}

impl NKey {
    fn local(id: LocalId) -> NKey {
        NKey {
            base: NBase::Local(id),
            fields: Vec::new(),
        }
    }

    /// Whether `self` is `other` or inside it (`x.@a` is inside `x`).
    fn within(&self, other: &NKey) -> bool {
        self.base == other.base && self.fields.starts_with(&other.fields)
    }
}

/// What a condition proves: each place's narrowed type.
type Facts = Vec<(NKey, Ty)>;

/// Whether a method may change `self` (SPEC §1.10), as MIR lowering decides.
fn changes_self(name: &str) -> bool {
    let setter = name.ends_with('=') && !matches!(name, "==" | "!=" | "<=" | ">=" | "===");
    name.ends_with('!') || setter || name == "<<" || name.starts_with("into_")
}

impl<'c, 'a> Cx<'c, 'a> {
    fn new(
        ck: &'c mut Checker<'a>,
        scope: Scope,
        self_ty: Option<TypeId>,
        instance: bool,
        ret: Option<Ty>,
    ) -> Cx<'c, 'a> {
        Cx {
            ck,
            templates: 0,
            scope,
            self_ty,
            instance,
            locals: Vec::new(),
            names: Vec::new(),
            untyped: Vec::new(),
            constructs: Vec::new(),
            arm_locals: Vec::new(),
            ret,
            returns: Vec::new(),
            jumps: Vec::new(),
            unsafe_depth: 0,
            func: None,
            narrow: BTreeMap::new(),
            procs: Vec::new(),
            kept_hint: None,
            infer_proc_ret: false,
            proc_vars: Vec::new(),
            stmt: None,
            arena_uses: BTreeMap::new(),
            scope_frames: Vec::new(),
            guard_changes: None,
            or_bound: BTreeMap::new(),
            clause: contracts::ClauseState::default(),
        }
    }

    // ----- flow typing -----

    /// Reads a local, as its narrowed type if flow typing narrowed it.
    fn read_local(&mut self, id: LocalId, span: Span) -> Expr {
        let declared = self.locals[id.0 as usize].ty;
        if self.ck.prog.prim_of(declared) == Some(Prim::Scope) {
            let name = self.locals[id.0 as usize].name.clone();
            self.err(
                Diagnostic::new(&E0703, format!("`{name}` is only for `{name}.spawn` in its scope's block"))
                    .at(span)
                    .help("spawn the fiber in the block itself, and call methods inside the fiber (SPEC §9)"),
            );
            return Self::error(span);
        }
        self.narrowed(ex(ExprKind::Local(id), declared, span))
    }

    /// A place expression (variable, field, getter) as its narrowed type, if
    /// flow typing narrowed that place: a single member reads that member
    /// of the union (like a field), a smaller union converts.
    fn narrowed(&mut self, e: Expr) -> Expr {
        if !self.ck.prog.is_union(e.ty) {
            return e;
        }
        let Some(key) = self.key_of(&e) else { return e };
        match self.narrow.get(&key) {
            Some(&t) if t != e.ty && t != Ty::Never => self.view(e, t),
            _ => e,
        }
    }

    /// The place an expression reads, for narrowing.
    fn key_of(&self, e: &Expr) -> Option<NKey> {
        match &e.kind {
            ExprKind::Local(id) => Some(NKey::local(*id)),
            ExprKind::SelfRef => Some(NKey {
                base: NBase::SelfRef,
                fields: Vec::new(),
            }),
            // A narrowed view reads the union place underneath.
            ExprKind::Field { recv, .. } | ExprKind::Convert(recv)
                if self.ck.prog.is_union(recv.ty) =>
            {
                self.key_of(recv)
            }
            ExprKind::Field { recv, index } => {
                let mut k = self.key_of(recv)?;
                k.fields.push(*index);
                Some(k)
            }
            ExprKind::Call {
                func,
                recv: Some(r),
                ..
            } => match self.ck.prog.func(*func).body {
                FuncBody::Getter(i) => {
                    let mut k = self.key_of(r)?;
                    k.fields.push(i);
                    Some(k)
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The declared type of a place.
    fn key_ty(&mut self, k: &NKey) -> Ty {
        let mut ty = match k.base {
            NBase::Local(id) => self.locals[id.0 as usize].ty,
            NBase::SelfRef => match self.self_ty {
                Some(t) => self.ck.self_type(t),
                None => Ty::Error,
            },
        };
        for &f in &k.fields {
            ty = match self.ck.prog.head(ty) {
                Some((t, _)) if f < self.ck.prog.ty(t).fields.len() => self.field_ty(ty, t, f),
                _ => Ty::Error,
            };
        }
        ty
    }

    /// The type of field `i` of a value of type `recv` (a struct `t`, or a
    /// generic instance of it: `Box(Int64)`'s `@value` is an `Int64`).
    fn field_ty(&mut self, recv: Ty, t: TypeId, i: usize) -> Ty {
        let raw = self.ck.prog.ty(t).fields[i].ty;
        let args = self.ck.prog.head(recv).map(|h| h.1).unwrap_or_default();
        let map: BTreeMap<ParamId, Ty> = self
            .ck
            .prog
            .ty(t)
            .params
            .iter()
            .copied()
            .zip(args)
            .collect();
        self.ck.prog.subst(raw, &map)
    }

    /// Forgets what's known about a place and everything inside it: it may
    /// have changed (assigned, lent `mut`, or its owner called a `!`
    /// method).
    fn invalidate(&mut self, e: &Expr) {
        if let Some(k) = self.key_of(e) {
            self.narrow.retain(|n, _| !n.within(&k));
            self.note_change(k, e.span);
        }
    }

    /// While a `case` guard is checked, records a place it may change.
    fn note_change(&mut self, k: NKey, span: Span) {
        if let Some(log) = &mut self.guard_changes {
            log.push((k, span));
        }
    }

    /// What flow typing knew about a value's fields, after a method that
    /// changes it (`f.close!`): the value itself keeps its narrowed type,
    /// since a method can't change which member of a union holds it.
    fn invalidate_inside(&mut self, e: &Expr) {
        if let Some(k) = self.key_of(e) {
            self.narrow.retain(|n, _| *n == k || !n.within(&k));
            self.note_change(k, e.span);
        }
    }

    /// A narrowed place read back as the place itself, with its declared
    /// union type: type tests look at the declared type, so testing a place
    /// flow typing already narrowed is allowed (and still checked at run
    /// time).
    fn unview(&self, e: Expr) -> Expr {
        match e.kind {
            ExprKind::Field { recv, .. } | ExprKind::Convert(recv)
                if self.ck.prog.is_union(recv.ty) =>
            {
                Expr {
                    span: e.span,
                    ..*recv
                }
            }
            kind => Expr { kind, ..e },
        }
    }

    /// A union value seen as `t`, a member or a smaller union.
    fn view(&mut self, e: Expr, t: Ty) -> Expr {
        let span = e.span;
        let members = self.ck.prog.union_members(e.ty);
        // Inside an enum the value holds (`Text` of a `Message?`): through
        // the enum first.
        if !members.contains(&t) && self.ck.prog.is_union(e.ty) {
            let wanted = self.ck.prog.union_members(t);
            let holder = members.iter().copied().find(|m| {
                self.ck.prog.enum_of(*m).is_some() && {
                    let vs = self.ck.prog.union_members(*m);
                    wanted.iter().all(|w| vs.contains(w))
                }
            });
            if let Some(m) = holder {
                let whole = self.view(e, m);
                return self.view(whole, t);
            }
        }
        match members.iter().position(|m| *m == t) {
            // A type parameter may stand for a union (`T | Err` with `T` a
            // `P?`), whose members are then members of the whole union: a
            // conversion, which reads the member when `T` is one type.
            Some(_) if matches!(t, Ty::Param(_)) => ex(ExprKind::Convert(Box::new(e)), t, span),
            Some(i) if self.ck.prog.is_union(e.ty) => ex(
                ExprKind::Field {
                    recv: Box::new(e),
                    index: i,
                },
                t,
                span,
            ),
            _ => ex(ExprKind::Convert(Box::new(e)), t, span),
        }
    }

    /// What `cond` proves when it's true, and when it's false.
    fn facts(&mut self, cond: &Expr) -> (Facts, Facts) {
        match &cond.kind {
            ExprKind::IsMember { value, members } => {
                let Some(key) = self.key_of(value) else {
                    return (vec![], vec![]);
                };
                let all = self.ck.prog.union_members(value.ty);
                // What earlier tests already ruled out stays ruled out: a
                // place narrowed to some of its members keeps only those on
                // both sides of this test.
                let current: Option<Vec<Ty>> = self
                    .narrow
                    .get(&key)
                    .map(|&t| self.ck.prog.union_members(t))
                    .filter(|ms| ms.iter().all(|m| all.contains(m)));
                let possible = |t: &Ty| current.as_ref().is_none_or(|ms| ms.contains(t));
                let yes: Vec<Ty> = members
                    .iter()
                    .map(|&i| all[i])
                    .filter(|t| possible(t))
                    .collect();
                let no: Vec<Ty> = (0..all.len())
                    .filter(|i| !members.contains(i))
                    .map(|i| all[i])
                    .filter(|t| possible(t))
                    .collect();
                let yes = self.ck.prog.union_of(yes);
                let no = self.ck.prog.union_of(no);
                (vec![(key.clone(), yes)], vec![(key, no)])
            }
            ExprKind::Not(x) => {
                let (t, f) = self.facts(x);
                (f, t)
            }
            // The right side of `&&` runs only when the left is true (of
            // `||`, false), so its facts are worked out with the left's in
            // place: `!r.is_a?(E) && !r.nil?` leaves only what both allow.
            ExprKind::And(a, b) => {
                let (mut t, _) = self.facts(a);
                let before = self.narrow.clone();
                self.apply(&t);
                t.extend(self.facts(b).0);
                self.narrow = before;
                (t, vec![])
            }
            ExprKind::Or(a, b) => {
                let (_, mut f) = self.facts(a);
                let before = self.narrow.clone();
                self.apply(&f);
                f.extend(self.facts(b).1);
                self.narrow = before;
                (vec![], f)
            }
            ExprKind::Block(v) => match v.last() {
                Some(last) => self.facts(last),
                None => (vec![], vec![]),
            },
            _ => (vec![], vec![]),
        }
    }

    fn apply(&mut self, facts: &Facts) {
        for (key, t) in facts {
            let declared = self.key_ty(key);
            if *t == declared || *t == Ty::Error {
                self.narrow.remove(key);
            } else if *t != Ty::Never {
                self.narrow.insert(key.clone(), *t);
            }
        }
    }

    /// The narrowing after branches that end in the given states (`None`
    /// for a branch that can't continue, like one ending in `return`).
    fn merge(&mut self, states: Vec<Option<BTreeMap<NKey, Ty>>>) -> BTreeMap<NKey, Ty> {
        let live: Vec<BTreeMap<NKey, Ty>> = states.into_iter().flatten().collect();
        let Some(first) = live.first() else {
            return self.narrow.clone();
        };
        let mut out = BTreeMap::new();
        for (key, &t) in first {
            let mut tys = vec![t];
            let mut everywhere = true;
            for other in &live[1..] {
                match other.get(key) {
                    Some(&u) => tys.push(u),
                    None => everywhere = false,
                }
            }
            if everywhere {
                let u = self.ck.prog.union_of(tys);
                if u != self.key_ty(key) {
                    out.insert(key.clone(), u);
                }
            }
        }
        out
    }

    /// After assigning a value of type `vt` to a place: it's known to hold
    /// that type until it changes or a branch merge loses it.
    fn narrow_after_assign_place(&mut self, place: &Expr, vt: Ty) {
        self.invalidate(place);
        let Some(key) = self.key_of(place) else {
            return;
        };
        let declared = self.key_ty(&key);
        if self.ck.prog.is_union(declared)
            && vt != declared
            && !matches!(vt, Ty::Error | Ty::Never)
            && self.ck.prog.is_subtype(vt, declared)
        {
            self.narrow.insert(key, vt);
        }
    }

    fn narrow_after_assign(&mut self, id: LocalId, vt: Ty) {
        let declared = self.locals[id.0 as usize].ty;
        let place = ex(
            ExprKind::Local(id),
            declared,
            Span::at(rain_diagnostics::FileId(0), 0),
        );
        self.narrow_after_assign_place(&place, vt);
    }

    /// At a loop's start and end: forget what's known about locals the loop
    /// changes, and about every field (its body may change them before the
    /// next iteration).
    fn forget_for_loop(&mut self, changed: &[LocalId]) {
        self.narrow.retain(|k, _| {
            k.fields.is_empty()
                && match k.base {
                    NBase::Local(id) => !changed.contains(&id),
                    NBase::SelfRef => false,
                }
        });
    }

    /// Locals assigned, or lent `mut` to a call, a proc or a block, anywhere
    /// in some statements (for loops, whose body runs again after that).
    fn assigned_locals(&self, stmts: &[&ast::Expr]) -> Vec<LocalId> {
        fn walk(e: &ast::Expr, out: &mut Vec<String>) {
            match &e.kind {
                AK::Assign { target, .. } | AK::OpAssign { target, .. } => {
                    if let AK::Ident(n) = &target.kind {
                        out.push(n.clone());
                    }
                }
                AK::MultiAssign { targets, .. } => {
                    for t in targets {
                        if let AK::Ident(n) = &t.kind {
                            out.push(n.clone());
                        }
                    }
                }
                AK::Call { args, .. } | AK::Yield { args, .. } | AK::Super(args) => {
                    for a in args {
                        if let ast::Arg::Mut(x) = a
                            && let AK::Ident(n) = &x.kind
                        {
                            out.push(n.clone());
                        }
                    }
                }
                _ => {}
            }
            for c in e.children() {
                walk(c, out);
            }
        }
        let mut names = Vec::new();
        for s in stmts {
            walk(s, &mut names);
        }
        names.iter().filter_map(|n| self.local_quiet(n)).collect()
    }

    fn err(&mut self, d: Diagnostic) {
        self.ck.err(d);
    }

    fn prim(&self, p: Prim) -> Ty {
        self.ck.prog.prim(p)
    }

    fn name(&self, t: Ty) -> String {
        self.ck.prog.ty_name(t)
    }

    fn unsupported(&mut self, span: Span, what: &str, milestone: &str) -> Expr {
        self.err(
            Diagnostic::new(&E0002, format!("{what} arrive in {milestone}"))
                .at(span)
                .note("Rain doesn't have this yet"),
        );
        ex(ExprKind::Error, Ty::Error, span)
    }

    fn error(span: Span) -> Expr {
        ex(ExprKind::Error, Ty::Error, span)
    }

    fn declare(&mut self, name: &str, ty: Ty, span: Span) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(LocalDef {
            name: name.to_string(),
            ty,
            span,
            binding: false,
            pattern: false,
        });
        self.names.push((name.to_string(), id));
        id
    }

    /// The local `name` refers to; inside a proc, a variable from outside it
    /// becomes one of its captures.
    fn local(&mut self, name: &str) -> Option<LocalId> {
        let id = self.local_quiet(name)?;
        for f in &mut self.procs {
            if id.0 < f.base && !f.captures.contains(&id) {
                f.captures.push(id);
            }
        }
        Some(id)
    }

    /// Whether a local is a capture of the innermost proc being checked
    /// (one that only reads its captures).
    fn captured(&self, id: LocalId) -> bool {
        self.procs.last().is_some_and(|f| id.0 < f.base && !f.owns)
    }

    fn local_quiet(&self, name: &str) -> Option<LocalId> {
        self.names
            .iter()
            .rev()
            .find(|(n, _)| n == name)
            .map(|(_, id)| *id)
    }

    /// Starts an `if` or a `case ... when` (its arms follow).
    fn construct_begin(&mut self) {
        let n = self.names.len();
        self.constructs.push((n, n));
    }

    fn construct_end(&mut self) {
        self.constructs.pop();
    }

    /// Starts an arm of the innermost `if` or `case`.
    fn arm_begin(&mut self) {
        let n = self.names.len();
        if let Some(c) = self.constructs.last_mut() {
            c.1 = n;
        }
    }

    /// Ends an arm: the locals it gave a name of an earlier arm go out of
    /// scope, so after the `if` or `case` the name is the earlier local.
    fn arm_end(&mut self) {
        let Some(&(_, start)) = self.constructs.last() else {
            return;
        };
        if start > self.names.len() {
            return;
        }
        let own = &self.arm_locals;
        let kept: Vec<(String, LocalId)> = self.names[start..]
            .iter()
            .filter(|(_, id)| !own.contains(id))
            .cloned()
            .collect();
        self.names.truncate(start);
        self.names.extend(kept);
    }

    /// Whether `name`'s binding is in an earlier arm of an `if` or `case`
    /// whose later arm is being checked (one that can't run before this).
    fn bound_in_earlier_arm(&self, name: &str) -> bool {
        let Some(i) = self.names.iter().rposition(|(n, _)| n == name) else {
            return false;
        };
        self.constructs.iter().any(|&(s, a)| s <= i && i < a)
    }

    /// A temporary local for desugaring.
    fn temp(&mut self, ty: Ty, span: Span) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(LocalDef {
            name: format!("%tmp{}", id.0),
            ty,
            span,
            binding: false,
            pattern: false,
        });
        id
    }

    // ----- coercion -----

    /// Checks `e` has type `expected`; reports a mismatch otherwise.
    fn coerce(&mut self, e: Expr, expected: Ty, what: &str) -> Expr {
        if e.ty == expected || matches!(e.ty, Ty::Error | Ty::Never) || expected == Ty::Error {
            return e;
        }
        // A narrowed view of a place whose own type is the one expected (a
        // variant of `v : Any` passed where an `Any` goes) is the place, so
        // a borrowed value isn't moved out. Copy members convert as usual.
        let members = self.ck.prog.union_members(e.ty);
        let variant =
            |m: &Ty| matches!(m, Ty::Named(id) if self.ck.prog.ty(*id).variant_of.is_some());
        let copy = |m: &Ty| matches!(m, Ty::Named(id) if self.ck.prog.ty(*id).is_copy);
        let variant_value = members.iter().all(variant) && !members.iter().all(copy);
        if variant_value {
            let mut inner = &e;
            while let ExprKind::Field { recv, .. } | ExprKind::Convert(recv) = &inner.kind {
                if !self.ck.prog.is_union(recv.ty) || self.key_of(recv).is_none() {
                    break;
                }
                if recv.ty == expected {
                    return (**recv).clone();
                }
                inner = recv;
            }
        }
        // A member of the union as it is.
        if self.ck.prog.is_union(expected)
            && !self.ck.prog.is_abstract_class(expected)
            && self.ck.prog.union_members(expected).contains(&e.ty)
        {
            let span = e.span;
            return ex(ExprKind::Convert(Box::new(e)), expected, span);
        }
        // A struct as an interface value (SPEC §5), a subclass as its
        // abstract class, or either inside a union that holds one.
        if let Some(iface) = self.dyn_target(e.ty, expected) {
            let span = e.span;
            let d = ex(ExprKind::Dyn(Box::new(e)), iface, span);
            return if iface == expected {
                d
            } else {
                ex(ExprKind::Convert(Box::new(d)), expected, span)
            };
        }
        if self.ck.prog.is_union(expected) && self.ck.prog.is_subtype(e.ty, expected) {
            let span = e.span;
            return ex(ExprKind::Convert(Box::new(e)), expected, span);
        }
        let (got, want) = (self.name(e.ty), self.name(expected));
        let numeric = |p: Option<Prim>| p.is_some_and(|p| p.int_range().is_some() || p.is_float());
        let (gp, wp) = (self.ck.prog.prim_of(e.ty), self.ck.prog.prim_of(expected));
        if numeric(gp) && numeric(wp) {
            let method = match wp {
                Some(Prim::Int8) => "to_i8",
                Some(Prim::Int16) => "to_i16",
                Some(Prim::Int32) => "to_i32",
                Some(Prim::Int64) => "to_i64",
                Some(Prim::UInt8) => "to_u8",
                Some(Prim::UInt16) => "to_u16",
                Some(Prim::UInt32) => "to_u32",
                Some(Prim::UInt64) => "to_u64",
                Some(Prim::Float32) => "to_f32",
                _ => "to_f64",
            };
            let file = e.span.file;
            let d = Diagnostic::new(&E0408, format!("expected {want} for {what}, found {got}"))
                .at(e.span)
                .label(format!("this is {got}"))
                .note("Rain never converts between numeric types implicitly");
            let mut d = d;
            d.fix = Some(Fix {
                message: format!("convert with `.{method}`"),
                edits: vec![
                    Edit {
                        span: Span::at(file, e.span.start as usize),
                        replacement: "(".into(),
                    },
                    Edit {
                        span: Span::at(file, e.span.end as usize),
                        replacement: format!(").{method}"),
                    },
                ],
                applicability: Applicability::Suggestion,
            });
            self.err(d);
        } else if let Some(sizes) = self.size_difference(expected, e.ty) {
            // Types alike but for an integer argument (SPEC §5).
            let pairs: Vec<String> = sizes
                .iter()
                .map(|(w, g)| format!("{} and {}", self.name(*w), self.name(*g)))
                .collect();
            self.err(
                Diagnostic::new(
                    &E0514,
                    format!(
                        "expected {want} for {what}, found {got}: the sizes differ ({})",
                        pairs.join("; ")
                    ),
                )
                .at(e.span)
                .label(format!("this is {got}"))
                .help("a static array's size is part of its type; make the code generic over it (`forall N : Int64`) to take any size"),
            );
        } else {
            self.err(
                Diagnostic::new(&E0403, format!("expected {want} for {what}, found {got}"))
                    .at(e.span)
                    .label(format!("this is {got}")),
            );
        }
        Expr { ty: Ty::Error, ..e }
    }

    /// `a[3]` or `a[3] = x` on a `StaticArray` of a known size of 3 or
    /// less: sure to panic, so E0515 (SPEC §4). `[]?` isn't checked.
    fn check_static_index(&mut self, e: Expr) -> Expr {
        if let ExprKind::Call {
            func,
            recv: Some(r),
            args,
            ..
        } = &e.kind
            && matches!(self.ck.prog.func(*func).name.as_str(), "[]" | "[]=")
            && let Some((_, Ty::Int(n))) = self.ck.prog.static_array_parts(r.ty)
            && let Some(Some(Expr {
                kind: ExprKind::Int(i),
                span: ispan,
                ..
            })) = args.first()
            && (*i < 0 || *i >= i128::from(n))
        {
            let (i, ispan) = (*i, *ispan);
            let rt = self.name(r.ty);
            self.err(
                Diagnostic::new(&E0515, format!("index {i} is out of range for a {rt}"))
                    .at(ispan)
                    .label(if n == 0 {
                        "it has no elements".to_string()
                    } else {
                        format!("indexes run from 0 to {}", n - 1)
                    })
                    .help("this would panic when it runs (R0107); `[]?` gives nil instead"),
            );
        }
        e
    }

    /// The integer arguments in which `want` and `got` differ, when that's
    /// their only difference (`StaticArray(Int32, 4)` and
    /// `StaticArray(Int32, 3)`).
    fn size_difference(&self, want: Ty, got: Ty) -> Option<Vec<(Ty, Ty)>> {
        fn walk(p: &Program, w: Ty, g: Ty, out: &mut Vec<(Ty, Ty)>) -> bool {
            if w == g {
                return true;
            }
            if p.is_int_arg(w) && p.is_int_arg(g) {
                out.push((w, g));
                return true;
            }
            match (p.head(w), p.head(g)) {
                (Some((a, xs)), Some((b, ys))) if a == b && xs.len() == ys.len() => {
                    xs.into_iter().zip(ys).all(|(x, y)| walk(p, x, y, out))
                }
                _ => false,
            }
        }
        let mut out = Vec::new();
        (walk(&self.ck.prog, want, got, &mut out) && !out.is_empty()).then_some(out)
    }

    /// The interface `expected` is, or holds as a union member, that a
    /// value of type `got` can become: `got` includes it.
    fn dyn_target(&mut self, got: Ty, expected: Ty) -> Option<Ty> {
        if self.ck.prog.interface_of(got).is_some() || self.ck.prog.is_union(got) {
            return None;
        }
        // The interface itself (an abstract class's union members are its
        // subclasses, not it), or a union member that is one.
        let candidates = if self.ck.prog.interface_of(expected).is_some() {
            vec![expected]
        } else {
            self.ck.prog.union_members(expected)
        };
        candidates.into_iter().find(|&m| {
            m != got && self.ck.prog.interface_of(m).is_some() && self.ck.satisfies(got, m)
        })
    }

    fn value(&mut self, e: &ast::Expr, expected: Option<Ty>) -> Expr {
        let x = self.expr(e, Want::Value(expected));
        match expected {
            Some(t) => self.coerce(x, t, "this value"),
            None => x,
        }
    }

    fn cond(&mut self, e: &ast::Expr) -> Expr {
        let mut inner = e;
        while let AK::Paren(x) = &inner.kind {
            inner = x;
        }
        // In a condition, `a || b` is the boolean or of what each operand
        // proves, a nilable one true when it isn't nil (SPEC §6); as a
        // value it's the nil default (`binary`).
        if let AK::Binary {
            op: ast::BinOp::Or,
            lhs,
            rhs,
        } = &inner.kind
        {
            let l = self.cond(lhs);
            let x = self.logic(ast::BinOp::Or, l, lhs, rhs, inner.span);
            return Expr { span: e.span, ..x };
        }
        let (x, new_binding) = self.cond_operand(e);
        if self.try_never_true(inner, &x) {
            return Expr { ty: Ty::Error, ..x };
        }
        self.cond_finish(x, new_binding)
    }

    /// E0414 for `if why = try check(x)` where `try` leaves only `Nil`:
    /// the error it would have bound returns from the method instead.
    /// Whether it was reported.
    fn try_never_true(&mut self, cond: &ast::Expr, x: &Expr) -> bool {
        let mut value = cond;
        if let AK::Assign { value: v, .. } = &value.kind {
            value = v;
        }
        let AK::Try(inner) = &value.kind else {
            return false;
        };
        if x.ty != self.prim(Prim::Nil) {
            return false;
        }
        let what = if let AK::Assign { target, .. } = &cond.kind
            && let AK::Ident(n) = &target.kind
        {
            format!("`{n}` is always nil here")
        } else {
            "the condition is always nil".to_string()
        };
        self.err(
            Diagnostic::new(&E0414, "this condition is never true: `try` leaves only nil")
                .at(value.span)
                .label(format!("`try` returns early with the error, so {what}"))
                .help("to look at the error, leave `try` out so the condition binds it; to pass it on, write `try` as a statement of its own")
                .fix(
                    "leave `try` out",
                    Span::new(value.span.file, value.span.start as usize, inner.span.start as usize),
                    "",
                    Applicability::Suggestion,
                ),
        );
        true
    }

    /// An operand of a condition, checked: its value, and whether it
    /// assigns a variable first bound here (`if name = names[2]?`).
    fn cond_operand(&mut self, e: &ast::Expr) -> (Expr, bool) {
        // `if name = names[2]?`: a variable first assigned here may be lent.
        // So may one bound in an operand of `&&`, `||` or `!`, which needs
        // parentheses: `if (a = x) && (b = y)` (SPEC §4).
        let mut inner = e;
        while let AK::Paren(x) = &inner.kind {
            inner = x;
        }
        let new_binding = match &inner.kind {
            AK::Assign { target, .. } => match &target.kind {
                AK::Ident(n) => self.local_quiet(n).is_none(),
                _ => false,
            },
            _ => false,
        };
        (self.expr(e, Want::Value(None)), new_binding)
    }

    /// A checked operand as a condition: a `Bool`, or a nilable value's
    /// test that it isn't nil.
    fn cond_finish(&mut self, x: Expr, new_binding: bool) -> Expr {
        if let ExprKind::Assign(id, _) = &x.kind
            && (new_binding || self.arm_locals.contains(id))
        {
            self.locals[id.0 as usize].binding = true;
        }
        let b = self.prim(Prim::Bool);
        if x.ty == b || matches!(x.ty, Ty::Error | Ty::Never) {
            return x;
        }
        let x = if self.ck.prog.is_nilable(self.unview(x.clone()).ty) {
            self.unview(x)
        } else {
            x
        };
        // A nilable value is true when it isn't nil (SPEC §6).
        if self.ck.prog.is_nilable(x.ty) {
            let members = self.ck.prog.union_members(x.ty);
            if members.contains(&b) {
                let got = self.name(x.ty);
                self.err(
                    Diagnostic::new(
                        &E0414,
                        format!(
                            "a {got} can't be a condition: false and nil would both count as false"
                        ),
                    )
                    .at(x.span)
                    .help("compare explicitly, for example `flag == true` or `!flag.nil?`"),
                );
                return Expr { ty: Ty::Error, ..x };
            }
            let nil = self.prim(Prim::Nil);
            let present: Vec<usize> = (0..members.len()).filter(|&i| members[i] != nil).collect();
            let span = x.span;
            return match &x.kind {
                // `if user = find(id)`: test the variable just assigned.
                ExprKind::Assign(id, _) => {
                    let id = *id;
                    let read = self.read_local(id, span);
                    let test = ex(
                        ExprKind::IsMember {
                            value: Box::new(read),
                            members: present,
                        },
                        b,
                        span,
                    );
                    ex(ExprKind::Block(vec![x, test]), b, span)
                }
                _ => ex(
                    ExprKind::IsMember {
                        value: Box::new(x),
                        members: present,
                    },
                    b,
                    span,
                ),
            };
        }
        let got = self.name(x.ty);
        let help = match self.ck.prog.prim_of(x.ty) {
            Some(p) if p.int_range().is_some() || p.is_float() => {
                "compare explicitly, for example `count > 0` or `!count.zero?`"
            }
            Some(Prim::String) => "test explicitly, for example `!text.empty?`",
            _ => "use a comparison that produces a Bool",
        };
        self.err(
            Diagnostic::new(&E0414, format!("condition must be Bool, found {got}"))
                .at(x.span)
                .label(format!("this is {got}"))
                .help(help),
        );
        Expr { ty: Ty::Error, ..x }
    }

    // ----- statements -----

    fn block(&mut self, stmts: &[ast::Expr], want: Want, span: Span) -> Expr {
        let nil = self.prim(Prim::Nil);
        if stmts.is_empty() {
            return ex(ExprKind::Nil, nil, span);
        }
        let mut out = Vec::new();
        for (i, s) in stmts.iter().enumerate() {
            let last = i + 1 == stmts.len();
            let w = if last { want } else { Want::Discard };
            let outer = self.stmt.replace(s.span);
            let e = self.expr(s, w);
            self.stmt = outer;
            if let Want::Discard = w {
                self.check_discarded(s, &e);
            }
            out.push(e);
        }
        // A block whose last statement never finishes (`return`, `next`,
        // `panic`) never finishes either, even when its value is discarded:
        // flow typing after an `if` relies on that to drop the branch.
        let ty = match want {
            Want::Discard if out.last().expect("non-empty").ty == Ty::Never => Ty::Never,
            Want::Discard => nil,
            _ => out.last().expect("non-empty").ty,
        };
        let span = Span::new(
            span.file,
            stmts[0].span.start as usize,
            stmts.last().expect("non-empty").span.end as usize,
        );
        if out.len() == 1 {
            let mut e = out.pop().expect("one");
            if let Want::Discard = want
                && !matches!(e.ty, Ty::Never)
            {
                e = ex(ExprKind::Block(vec![e]), nil, span);
            }
            return e;
        }
        ex(ExprKind::Block(out), ty, span)
    }

    /// E0510: a call whose value can be an `Error`, used as a statement,
    /// would drop the error unseen (SPEC §7). `_ = call` drops it on purpose.
    fn check_discarded(&mut self, s: &ast::Expr, e: &Expr) {
        if !matches!(s.kind, AK::Call { .. }) || matches!(e.ty, Ty::Error | Ty::Never) {
            return;
        }
        let errs = self.error_members(e.ty);
        if errs.is_empty() {
            return;
        }
        let members = self.ck.prog.union_members(e.ty);
        let names: Vec<String> = errs
            .iter()
            .map(|&i| self.ck.prog.ty_name(members[i]))
            .collect();
        let ty = self.ck.prog.ty_name(e.ty);
        self.err(
            Diagnostic::new(
                &E0510,
                format!("the {} this call can return would be dropped (its value is {ty})", names.join(" or ")),
            )
                .at(s.span)
                .help("pass it on with `try`, handle it with `case ... in`, or drop it on purpose with `_ = ...`")
                .fix(
                    "drop it on purpose",
                    Span::new(s.span.file, s.span.start as usize, s.span.start as usize),
                    "_ = ",
                    Applicability::Suggestion,
                ),
        );
    }

    // ----- expressions -----

    fn expr(&mut self, e: &ast::Expr, want: Want) -> Expr {
        let span = e.span;
        let nil = self.prim(Prim::Nil);
        match &e.kind {
            AK::Nil => ex(ExprKind::Nil, nil, span),
            AK::Bool(b) => ex(ExprKind::Bool(*b), self.prim(Prim::Bool), span),
            AK::Int(text) => self.int_lit(text, false, span, want.expected()),
            AK::Float(text) => self.float_lit(text, false, span, want.expected()),
            AK::Char(c) => ex(ExprKind::Char(*c), self.prim(Prim::Char), span),
            AK::Str(lit) | AK::Heredoc { lit, .. } => self.string(lit, span),
            AK::Symbol(name) => self.symbol(name, want, span),
            AK::Regex { source, flags } => self.regex_lit(source, flags, span),
            AK::Array { elems, of } => self.array_lit(elems, of.as_ref(), want, span),
            AK::Hash { entries, of } => self.hash_lit(entries, of.as_ref(), want, span),
            AK::Tuple(elems) => self.tuple_lit(elems, want, span),
            AK::Range {
                from,
                to,
                exclusive,
            } => self.range_lit(from.as_deref(), to.as_deref(), *exclusive, want, span),
            AK::Ident(name) => match self.local(name) {
                Some(id) => self.read_local(id, span),
                None => {
                    let n = ast::Name {
                        text: name.clone(),
                        span,
                    };
                    self.call_args(None, &n, Vec::new(), span)
                }
            },
            AK::Field(_) if !self.procs.is_empty() => self.self_in_proc(span),
            AK::Field(name) => self.field_read(None, name, span),
            AK::OtherField { recv, name } => self.field_read(Some(recv), &name.text, span),
            AK::Path(p) => self.path_value(p, span),
            AK::SelfValue if !self.procs.is_empty() => self.self_in_proc(span),
            AK::SelfValue => {
                if self.instance {
                    let t = self.self_ty.expect("instance has a type");
                    let me = self.ck.self_type(t);
                    ex(ExprKind::SelfRef, me, span)
                } else {
                    self.err(
                        Diagnostic::new(&E0417, "`self` is only a value inside an instance method")
                            .at(span)
                            .help("a class method (`def self.name`) has no `self`; call instance methods on a value"),
                    );
                    Self::error(span)
                }
            }
            AK::ImplicitObj => Self::error(span),
            AK::Call {
                recv,
                name,
                args,
                block,
                ..
            } => {
                if recv.is_none() && name.text == "sizeof" && self.local_quiet("sizeof").is_none() {
                    return self.size_of(args, span);
                }
                if recv.is_none() && name.text == "old" && self.clause.kind.is_some() {
                    return self.old_value(args, span);
                }
                if let Some(r) = recv {
                    if name.text == "nil?" && args.is_empty() {
                        return self.nil_test(r, span);
                    }
                    if name.text == "is_a?"
                        && let [ast::Arg::Type(t)] = args.as_slice()
                    {
                        return self.is_a(r, t, span);
                    }
                }
                let mut call_args = Vec::new();
                for a in args {
                    match self.call_arg(a) {
                        Some(x) => call_args.push(x),
                        None => return Self::error(span),
                    }
                }
                if let Some(b) = block {
                    call_args.push(CallArg {
                        name: None,
                        value: ArgIn::Block(b),
                        span: b.span,
                    });
                }
                match recv {
                    None if name.text.starts_with(|c: char| c.is_ascii_uppercase()) => {
                        self.const_call(None, name, call_args, span)
                    }
                    Some(r) if name.text.starts_with(|c: char| c.is_ascii_uppercase()) => {
                        self.const_call(Some(r), name, call_args, span)
                    }
                    // `arena do ... end` (unless something else is named
                    // `arena`).
                    None if name.text == "arena"
                        && args.is_empty()
                        && self.local_quiet("arena").is_none()
                        && let Some(b) = block =>
                    {
                        self.arena_block(None, b, span)
                    }
                    // `spawn_detached { ... }`.
                    None if name.text == "spawn_detached"
                        && self.local_quiet("spawn_detached").is_none()
                        && block.is_some() =>
                    {
                        self.detach_block(call_args, span)
                    }
                    // `scope do |s| ... end` (unless something else is
                    // named `scope`).
                    None if name.text == "scope"
                        && self.local_quiet("scope").is_none()
                        && block.is_some() =>
                    {
                        self.scope_block(call_args, span)
                    }
                    None => self.call_args(None, name, call_args, span),
                    Some(r) => self.method_call_ast(r, name, call_args, span),
                }
            }
            AK::Index {
                recv,
                args,
                nilable,
            } if !*nilable && self.is_static_array_path(recv) => {
                self.static_array_lit(args, want, span)
            }
            AK::Index {
                recv,
                args,
                nilable,
            } => {
                // `a[1..3]` slices (`slice`, `slice_or_nil`): Rain has no
                // overloading by type, so ranges get their own method.
                let range = match args.as_slice() {
                    [ast::Arg::Pos(a)] => match &a.kind {
                        AK::Range { .. } => true,
                        AK::Ident(n) => self.local(n).is_some_and(|id| {
                            let t = self.locals[id.0 as usize].ty;
                            self.ck.prog.head(t).map(|h| h.0) == self.ck.core_type_named("Range")
                        }),
                        _ => false,
                    },
                    _ => false,
                };
                let text = match (range, *nilable) {
                    (true, false) => "slice",
                    (true, true) => "slice_or_nil",
                    (false, false) => "[]",
                    (false, true) => "[]?",
                };
                let name = ast::Name {
                    text: text.into(),
                    span,
                };
                let mut call_args = Vec::new();
                for a in args {
                    match self.call_arg(a) {
                        Some(x) => call_args.push(x),
                        None => return Self::error(span),
                    }
                }
                let e = self.method_call_ast(recv, &name, call_args, span);
                self.check_static_index(e)
            }
            AK::Binary { op, lhs, rhs } => self.binary(*op, lhs, rhs, span),
            AK::Unary { op, expr } => self.unary(*op, expr, span, want),
            AK::Ternary { cond, then, els } => {
                let c = self.cond(cond);
                self.branches(
                    c,
                    std::slice::from_ref(then),
                    Some(std::slice::from_ref(els)),
                    want,
                    span,
                )
            }
            AK::Assign { target, value } => self.assign(target, value, span),
            AK::OpAssign { target, op, value } => self.op_assign(target, op, value, span),
            AK::MultiAssign { targets, values } => self.multi_assign(targets, values, span),
            AK::LocalDecl { name, ty, value } => {
                let t = self.ck.resolve_ty(ty, self.scope);
                let v = self.value(value, Some(t));
                if self.local(&name.text).is_some() {
                    self.err(
                        Diagnostic::new(
                            &rain_diagnostics::codes::E0410,
                            format!("`{}` is already a local variable", name.text),
                        )
                        .at(name.span)
                        .help("assign to it without the type, or use a new name"),
                    );
                }
                let vt = match &v.kind {
                    ExprKind::Convert(inner) => inner.ty,
                    _ => v.ty,
                };
                let id = self.declare(&name.text, t, name.span);
                self.narrow_after_assign(id, vt);
                ex(ExprKind::Assign(id, Box::new(v)), t, span)
            }
            AK::If {
                cond,
                then,
                elsifs,
                els,
                ..
            } => {
                let c = self.cond(cond);
                // Nest elsifs as else-ifs, from the last: all at once, as
                // a long chain copied again for each of them took memory
                // that grew with its square.
                let mut nested: Option<ast::Expr> = None;
                for (cond, body) in elsifs.iter().rev() {
                    let from = cond.span.start as usize;
                    nested = Some(ast::Expr::new(
                        AK::If {
                            cond: Box::new(cond.clone()),
                            then: body.clone(),
                            elsifs: Vec::new(),
                            els: match nested {
                                Some(rest) => Some(vec![rest]),
                                None => els.clone(),
                            },
                            suffix: false,
                        },
                        Span::new(span.file, from, span.end as usize),
                    ));
                }
                let els = match &nested {
                    Some(rest) => Some(std::slice::from_ref(rest)),
                    None => els.as_deref(),
                };
                self.branches(c, then, els, want, span)
            }
            AK::Unless {
                cond, then, els, ..
            } => {
                let c = self.cond(cond);
                let ty = c.ty;
                let not = ex(ExprKind::Not(Box::new(c)), ty, cond.span);
                self.branches(not, then, els.as_deref(), want, span)
            }
            AK::While { cond, body, until } => {
                // Locals the loop assigns lose their narrowing: the body
                // and condition run again after the assignment.
                let mut stmts: Vec<&ast::Expr> = body.iter().collect();
                stmts.push(cond);
                let assigned = self.assigned_locals(&stmts);
                self.forget_for_loop(&assigned);
                let mut c = self.cond(cond);
                if *until {
                    let ty = c.ty;
                    c = ex(ExprKind::Not(Box::new(c)), ty, cond.span);
                }
                let before = self.narrow.clone();
                let (yes, _) = self.facts(&c);
                self.apply(&yes);
                self.jumps.push(Jump::Loop);
                let b = self.block(body, Want::Discard, span);
                self.jumps.pop();
                self.narrow = before;
                self.forget_for_loop(&assigned);
                ex(
                    ExprKind::While {
                        cond: Box::new(c),
                        body: Box::new(b),
                    },
                    nil,
                    span,
                )
            }
            AK::CaseWhen {
                subject,
                whens,
                els,
            } => self.case_when(subject.as_deref(), whens, els.as_deref(), want, span),
            AK::CaseIn { subject, arms, els } => {
                self.case_in(subject, arms, els.as_deref(), want, span)
            }
            AK::Return(v) => self.ret(v.as_deref(), span),
            AK::Next(v) | AK::Break(v) => {
                let is_break = matches!(e.kind, AK::Break(_));
                let word = if is_break { "break" } else { "next" };
                let Some(&jump) = self.jumps.last() else {
                    self.err(
                        Diagnostic::new(&E0418, format!("`{word}` outside a loop or block"))
                            .at(span)
                            .help("`break` and `next` belong inside `while`, `until` or a block"),
                    );
                    return Self::error(span);
                };
                let (value, block) = match jump {
                    Jump::Scope => {
                        self.err(
                            Diagnostic::new(&E0704, format!("`{word}` can't leave a scope's block"))
                                .at(span)
                                .help("a scope waits for its fibers before it has a value; let the block end, or put the loop inside it (SPEC §9)"),
                        );
                        return Self::error(span);
                    }
                    Jump::Loop => {
                        if let Some(v) = v {
                            self.err(
                                Diagnostic::new(&E0418, format!("`{word}` in a loop takes no value"))
                                    .at(v.span)
                                    .help("loops have no value; a value is for `next` and `break` in a block"),
                            );
                            return Self::error(span);
                        }
                        (None, false)
                    }
                    Jump::Block { block, call } => {
                        let want = if is_break { Some(call) } else { block };
                        let nil = self.prim(Prim::Nil);
                        let value = match (v, want) {
                            (Some(x), Some(t)) => {
                                let x = self.value(x, Some(t));
                                Some(Box::new(x))
                            }
                            (Some(x), None) => {
                                let x = self.expr(x, Want::Discard);
                                Some(Box::new(x))
                            }
                            (None, Some(t)) if t != nil && t != Ty::Error => {
                                let tn = self.name(t);
                                self.err(
                                    Diagnostic::new(
                                        &E0403,
                                        format!("`{word}` here needs a {tn} value"),
                                    )
                                    .at(span),
                                );
                                None
                            }
                            (None, _) => None,
                        };
                        (value, true)
                    }
                };
                ex(
                    if is_break {
                        ExprKind::Break { value, block }
                    } else {
                        ExprKind::Next { value, block }
                    },
                    Ty::Never,
                    span,
                )
            }
            AK::Yield { args, .. } => self.yield_expr(args, span),
            AK::Try(inner) => self.try_expr(inner, span),
            AK::Super(args) => self.super_call(args, span),
            AK::Unsafe(body) => {
                self.unsafe_depth += 1;
                let x = self.block(body, want, span);
                self.unsafe_depth -= 1;
                x
            }
            AK::Proc {
                params, ret, body, ..
            } => self.proc_lit(params, ret.as_ref(), body, want, span),
            AK::Paren(inner) => {
                let x = self.expr(inner, want);
                Expr { span, ..x }
            }
            AK::Magic(m) => {
                let file = self.ck.input.map.file(span.file);
                match m.as_str() {
                    "__LINE__" => ex(
                        ExprKind::Int(file.line_col(span.start).line as i128),
                        self.prim(Prim::Int64),
                        span,
                    ),
                    "__DIR__" => {
                        let dir = file
                            .name
                            .rsplit_once('/')
                            .map_or(".".to_string(), |(d, _)| d.to_string());
                        ex(ExprKind::Str(dir), self.prim(Prim::String), span)
                    }
                    _ => ex(
                        ExprKind::Str(file.name.clone()),
                        self.prim(Prim::String),
                        span,
                    ),
                }
            }
            AK::Require { .. } => ex(ExprKind::Nil, nil, span),
            AK::Def(_)
            | AK::TypeDecl(_)
            | AK::Enum(_)
            | AK::Lib { .. }
            | AK::Alias { .. }
            | AK::Test { .. } => {
                self.err(
                    Diagnostic::new(&E0418, "declarations can't appear inside a method")
                        .at(span)
                        .help("move it to the top level or into a type"),
                );
                Self::error(span)
            }
            AK::EnumMember(_)
            | AK::FieldDecl(_)
            | AK::Include(_)
            | AK::Contract(_)
            | AK::Delegate { .. }
            | AK::PrivateNew { .. }
            | AK::PrivateConst(_) => Self::error(span),
            AK::Error => Self::error(span),
        }
    }

    // ----- literals -----

    fn int_lit(&mut self, text: &str, negate: bool, span: Span, expected: Option<Ty>) -> Expr {
        let Some((value, suffix)) = parse_int(text) else {
            self.err(
                Diagnostic::new(
                    &E0409,
                    format!("`{text}` is too large for any integer type"),
                )
                .at(span),
            );
            return Self::error(span);
        };
        let signed = if negate {
            -(value as i128)
        } else {
            value as i128
        };
        if value > i128::MAX as u128 {
            self.err(
                Diagnostic::new(
                    &E0409,
                    format!("`{text}` is too large for any integer type"),
                )
                .at(span),
            );
            return Self::error(span);
        }
        let float_of = |cx: &mut Self, p: Prim| -> Expr {
            let exact = if p == Prim::Float32 {
                1u128 << 24
            } else {
                1u128 << 53
            };
            if signed.unsigned_abs() > exact {
                cx.err(
                    Diagnostic::new(
                        &E0409,
                        format!("`{text}` can't be represented exactly as a {}", p.name()),
                    )
                    .at(span)
                    .help("write it as a float literal"),
                );
                return Self::error(span);
            }
            let ty = cx.prim(p);
            ex(ExprKind::Float(signed as f64), ty, span)
        };
        let ty = match suffix {
            Some(s) => match s.trim_start_matches('_') {
                "f64" => return float_of(self, Prim::Float64),
                "f32" => return float_of(self, Prim::Float32),
                other => match Prim::from_suffix(other) {
                    Some(p) => self.prim(p),
                    None => return self.unsupported(span, &format!("`{other}` integers"), "never"),
                },
            },
            None => match expected.and_then(|t| self.ck.prog.prim_of(t)) {
                Some(p) if p.int_range().is_some() => self.prim(p),
                Some(p @ (Prim::Float64 | Prim::Float32)) => return float_of(self, p),
                _ => self.prim(Prim::Int64),
            },
        };
        let (lo, hi) = self
            .ck
            .prog
            .prim_of(ty)
            .and_then(Prim::int_range)
            .expect("integer type");
        if signed < lo || signed > hi {
            let name = self.name(ty);
            let help = if name == "Int64" || name == "UInt64" {
                "use a smaller value"
            } else {
                "use an Int64 (no suffix), or a smaller value"
            };
            self.err(
                Diagnostic::new(
                    &E0409,
                    format!(
                        "`{}{text}` doesn't fit in {name}",
                        if negate { "-" } else { "" }
                    ),
                )
                .at(span)
                .label(format!("{name} holds {lo} to {hi}"))
                .help(help),
            );
            return Self::error(span);
        }
        ex(ExprKind::Int(signed), ty, span)
    }

    fn float_lit(&mut self, text: &str, negate: bool, span: Span, expected: Option<Ty>) -> Expr {
        let clean: String = text.chars().filter(|&c| c != '_').collect();
        let (num, suffix) = match clean.find('f') {
            Some(i) => (clean[..i].to_string(), Some(&clean[i..])),
            None => (clean.clone(), None),
        };
        let p = match suffix {
            Some("f32") => Prim::Float32,
            Some(_) => Prim::Float64,
            None => match expected.and_then(|t| self.ck.prog.prim_of(t)) {
                Some(Prim::Float32) => Prim::Float32,
                _ => Prim::Float64,
            },
        };
        let fits = |v: f64| v.is_finite() && (p == Prim::Float64 || (v as f32).is_finite());
        match num.parse::<f64>() {
            Ok(v) if fits(v) => {
                let v = if p == Prim::Float32 {
                    f64::from(v as f32)
                } else {
                    v
                };
                ex(
                    ExprKind::Float(if negate { -v } else { v }),
                    self.prim(p),
                    span,
                )
            }
            _ => {
                self.err(
                    Diagnostic::new(&E0409, format!("`{text}` doesn't fit in {}", p.name()))
                        .at(span),
                );
                Self::error(span)
            }
        }
    }

    fn string(&mut self, lit: &ast::StrLit, span: Span) -> Expr {
        let string = self.prim(Prim::String);
        if let [ast::StrPart::Text(t)] = lit.parts.as_slice() {
            return ex(ExprKind::Str(t.clone()), string, span);
        }
        let mut parts = Vec::new();
        for p in &lit.parts {
            match p {
                ast::StrPart::Text(t) => parts.push(ex(ExprKind::Str(t.clone()), string, span)),
                ast::StrPart::Interp(e) => {
                    let v = self.expr(e, Want::Value(None));
                    parts.push(self.stringify(v, "interpolate"));
                }
            }
        }
        ex(ExprKind::Interp(parts), string, span)
    }

    /// Converts a value to String with its `to_s` method.
    /// For a call of a doc test's `rain_doc_expect(x, expected)` where
    /// `x`'s type has `inspect` (each member's, for a union): a call of
    /// `rain_doc_expect_text(x's inspect, expected)` instead, so `# =>
    /// value` compares the value's `inspect` (SPEC §16).
    fn doc_expect_inspect(&mut self, fid: FuncId, slots: &mut [Option<Expr>]) -> Option<FuncId> {
        let f = self.ck.prog.func(fid);
        if f.name != "rain_doc_expect" || f.owner != Owner::Free {
            return None;
        }
        let ty = slots.first()?.as_ref()?.ty;
        let members = if self.ck.prog.is_union(ty) && self.ck.prog.enum_of(ty).is_none() {
            self.ck.prog.union_members(ty)
        } else {
            vec![ty]
        };
        let nil = self.prim(Prim::Nil);
        // Each member shown by its `inspect` (or `to_s`); at least one
        // must have its own `inspect`, or the interpreter's rendering is
        // as good.
        // A method counts when what it requires of the type's parameters
        // holds (`Array(P)#inspect` needs `P : Inspectable`).
        let iface = self.ck.core_type_named("Inspectable").map(Ty::Named);
        let has = |cx: &mut Self, m: Ty, name: &str| {
            cx.methods_of(m, name).iter().any(|g| {
                cx.ck.prog.func(*g).params.is_empty()
                    && (!cx.ck.prog.requires.contains_key(g)
                        || iface.is_some_and(|i| cx.ck.satisfies(m, i)))
            })
        };
        let mut any = false;
        let mut all = true;
        for m in &members {
            if *m == nil {
                continue;
            }
            let i = has(self, *m, "inspect");
            any |= i;
            all &= i || has(self, *m, "to_s");
        }
        // `nil` alone, or with members shown by `to_s` only (`Nil | IoError`),
        // goes through the text path too, so release mode can compare it.
        let all = all && (any || members.contains(&nil));
        if !all {
            return None;
        }
        let text = *self.ck.prog.free_funcs[self.scope.drop]
            .get("rain_doc_expect_text")?
            .first()?;
        let v = slots[0].take()?;
        // A union is read once per member test, so it goes in a temporary
        // first; anything else is read once, where it is.
        if members.len() == 1 && !self.ck.prog.is_union(v.ty) {
            slots[0] = Some(self.inspected(v));
            return Some(text);
        }
        let sp = v.span;
        let (mut parts, place) = self.as_place(v);
        parts.push(self.inspected(place));
        let string = self.prim(Prim::String);
        slots[0] = Some(ex(ExprKind::Block(parts), string, sp));
        Some(text)
    }

    /// A place reading the value of `v` that can be read more than once:
    /// `v` itself if it's a place; for a field or getter of something that
    /// isn't, the same field of a temporary holding that thing (so a lent
    /// value isn't kept: `Box.new(payload: "x").payload`); otherwise a
    /// temporary holding `v`. The statements setting the temporaries come
    /// first.
    fn as_place(&mut self, v: Expr) -> (Vec<Expr>, Expr) {
        if self.is_place(&v) {
            return (Vec::new(), v);
        }
        let (t, sp) = (v.ty, v.span);
        match v.kind {
            ExprKind::Field { recv, index } => {
                let (setup, r) = self.as_place(*recv);
                let field = ExprKind::Field {
                    recv: Box::new(r),
                    index,
                };
                (setup, ex(field, t, sp))
            }
            ExprKind::Call {
                func,
                recv: Some(recv),
                args,
                targs,
                block,
            } if matches!(self.ck.prog.func(func).body, FuncBody::Getter(_)) => {
                let (setup, r) = self.as_place(*recv);
                let call = ExprKind::Call {
                    func,
                    recv: Some(Box::new(r)),
                    args,
                    targs,
                    block,
                };
                (setup, ex(call, t, sp))
            }
            kind => {
                let id = self.temp(t, sp);
                let set = ex(ExprKind::Assign(id, Box::new(ex(kind, t, sp))), t, sp);
                (vec![set], ex(ExprKind::Local(id), t, sp))
            }
        }
    }

    /// Replaces the positional arguments from index `s` (a splat
    /// parameter's) with one array literal of them.
    fn gather_splat<'x>(
        &mut self,
        fid: FuncId,
        s: usize,
        before: usize,
        args: Vec<CallArg<'x>>,
        map: &BTreeMap<ParamId, Ty>,
        call: Span,
    ) -> Vec<CallArg<'x>> {
        let mut kept = Vec::new();
        let mut rest = Vec::new();
        let mut pos = 0;
        for a in args {
            if a.name.is_none() && !matches!(a.value, ArgIn::Block(_)) {
                pos += 1;
                if pos > before {
                    rest.push(a);
                    continue;
                }
            }
            kept.push(a);
        }
        let pty = self.ck.prog.func(fid).params[s].ty;
        let pty = self.ck.prog.subst(pty, map);
        let elem = self.ck.prog.array_elem(pty).unwrap_or(Ty::Error);
        let mut want = (!self.ck.prog.has_params(elem)).then_some(elem);
        if rest.is_empty() && want.is_none() {
            // Nothing fixes a generic element type; the call reports it.
            return kept;
        }
        let at = rest.first().map_or(call, |a| a.span);
        let mut items = Vec::new();
        for a in rest {
            let v = match a.value {
                ArgIn::Ast(e) | ArgIn::Mut(e) => self.expr(e, Want::Value(want)),
                ArgIn::Typed(v) => v,
                ArgIn::Block(_) => continue,
            };
            let v = match want {
                Some(t) => self.coerce(v, t, "a splat argument"),
                None => v,
            };
            want = want.or(Some(v.ty));
            items.push(v);
        }
        let ety = want.unwrap_or(Ty::Error);
        let aty = if ety == Ty::Error {
            Ty::Error
        } else {
            self.ck.prog.array_of(ety)
        };
        let lit = ex(ExprKind::ArrayLit(items), aty, at);
        let arg = CallArg {
            name: None,
            value: ArgIn::Typed(lit),
            span: at,
        };
        let insert_at = kept
            .iter()
            .take_while(|a| a.name.is_none() && !matches!(a.value, ArgIn::Block(_)))
            .count()
            .min(before);
        kept.insert(insert_at, arg);
        kept
    }

    /// A value as `assert_eq` shows it (`debug`: strings quoted, `nil` as
    /// `nil`) or `puts` prints it (`to_s`; `nil` as ""), others by `to_s`;
    /// a union by whichever member it holds. `v` must be a place or
    /// otherwise safe to read more than once.
    fn show(&mut self, v: Expr, debug: bool) -> Expr {
        let string = self.prim(Prim::String);
        let nil = self.prim(Prim::Nil);
        let span = v.span;
        if v.ty == nil {
            let text = if debug { "nil" } else { "" };
            return ex(ExprKind::Str(text.into()), string, span);
        }
        if !self.ck.prog.is_union(v.ty) || self.ck.prog.enum_of(v.ty).is_some() {
            if v.ty == string && debug {
                let n = ast::Name {
                    text: "inspect".into(),
                    span,
                };
                return self.method_call(v, &n, Vec::new(), span);
            }
            return self.stringify(v, "show");
        }
        // `if is_member(0) then show(member 0) elsif ... else show(last)`.
        let members = self.ck.prog.union_members(v.ty);
        let mut out: Option<Expr> = None;
        for (i, m) in members.iter().enumerate().rev() {
            let part = self.view(v.clone(), *m);
            let shown = self.show(part, debug);
            out = Some(match out {
                None => shown,
                Some(rest) => {
                    let test = ex(
                        ExprKind::IsMember {
                            value: Box::new(v.clone()),
                            members: vec![i],
                        },
                        self.prim(Prim::Bool),
                        span,
                    );
                    ex(
                        ExprKind::If {
                            cond: Box::new(test),
                            then: Box::new(shown),
                            els: Some(Box::new(rest)),
                        },
                        string,
                        span,
                    )
                }
            });
        }
        out.unwrap_or_else(|| Self::error(span))
    }

    fn stringify(&mut self, v: Expr, what: &str) -> Expr {
        let string = self.prim(Prim::String);
        if v.ty == string || matches!(v.ty, Ty::Error | Ty::Never) {
            return v;
        }
        let candidates = self.methods_of(v.ty, "to_s");
        let found = Some(candidates).and_then(|fs| {
            fs.iter()
                .copied()
                .find(|f| self.ck.prog.func(*f).params.is_empty())
        });
        match found {
            Some(f) if self.ck.prog.func(f).ret == string => {
                let span = v.span;
                let n = ast::Name {
                    text: "to_s".into(),
                    span,
                };
                self.resolve_call(vec![f], Some(v), &n, Vec::new(), span, None, None)
            }
            _ => {
                let name = self.name(v.ty);
                // A union has no methods of its own: say how to narrow it,
                // not to give it a `to_s` it can't have.
                let d = if self.ck.prog.is_nilable(v.ty) {
                    Diagnostic::new(&E0405, format!("can't {what} a {name}: it may be nil"))
                        .at(v.span)
                        .help(
                            "give it a value for nil, as in `#{x || 0}` or `#{x || \"\"}`, or check it first: `if x`",
                        )
                } else if matches!(v.ty, Ty::Union(_)) {
                    Diagnostic::new(
                        &E0405,
                        format!("can't {what} a {name}: narrow it to one type first"),
                    )
                    .at(v.span)
                    .help("narrow it with `case x in ...` or `if x.is_a?(T)`")
                } else {
                    Diagnostic::new(
                        &E0405,
                        format!("can't {what} a {name}: it has no `to_s : String` method"),
                    )
                    .at(v.span)
                    .help(format!("add `def to_s : String` to {name}"))
                };
                self.err(d);
                Self::error(v.span)
            }
        }
    }

    // ----- names -----

    fn path_value(&mut self, p: &ast::Path, span: Span) -> Expr {
        // `N`, an integer parameter: its value, an `Int64` (SPEC §5).
        if let Some(q) = self.int_param_named(p) {
            let to = self.ck.prog.params[q.0 as usize].span;
            self.ck
                .saw_span(p.names[0].span, Some(to), self.scope, true, false);
            let i64t = self.ck.prog.prim(Prim::Int64);
            return ex(ExprKind::IntParam(q), i64t, span);
        }
        match self.ck.resolve_path_value(p, self.scope) {
            Some(Item::Const(c)) => {
                let ty = self.ck.ensure_const(c);
                if ty != Ty::Error {
                    self.ck.keep_by_clone(c);
                }
                ex(ExprKind::Const(c), ty, span)
            }
            Some(Item::Type(t)) => {
                if self.ck.prog.ty(t).kind == TypeKind::Unsupported {
                    return Self::error(span);
                }
                // `Color::Red`: a variant without a payload.
                if self.ck.prog.ty(t).variant_of.is_some() {
                    return self.variant_value(t, Vec::new(), span);
                }
                let name = p.text();
                self.err(
                    Diagnostic::new(&E0417, format!("`{name}` is a type, not a value"))
                        .at(span)
                        .help(format!("create a value with `{name}.new(...)`")),
                );
                Self::error(span)
            }
            Some(Item::Drop(_)) | Some(Item::Alias(_)) => {
                self.err(
                    Diagnostic::new(&E0417, format!("`{}` is not a value", p.text())).at(span),
                );
                Self::error(span)
            }
            None => Self::error(span),
        }
    }

    /// The integer parameter in scope this path names (`N`), if any.
    fn int_param_named(&self, p: &ast::Path) -> Option<ParamId> {
        if p.global || p.names.len() != 1 {
            return None;
        }
        let (_, q) = self
            .ck
            .generic_env
            .iter()
            .rev()
            .find(|(n, _)| *n == p.names[0].text)?;
        self.ck.prog.params[q.0 as usize].int.then_some(*q)
    }

    fn field_index(&self, t: TypeId, name: &str) -> Option<usize> {
        self.ck
            .prog
            .ty(t)
            .fields
            .iter()
            .position(|f| f.name == name)
    }

    fn unknown_field(&mut self, t: TypeId, name: &str, span: Span) -> Expr {
        let names: Vec<String> = self
            .ck
            .prog
            .ty(t)
            .fields
            .iter()
            .map(|f| f.name.clone())
            .collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let tn = self.ck.prog.ty(t).name.clone();
        let mut d = Diagnostic::new(&E0405, format!("{tn} has no field `@{name}`")).at(span);
        if let Some(c) = closest(name, &refs) {
            d = d.fix(
                format!("use `@{c}`"),
                span,
                format!("@{c}"),
                Applicability::Suggestion,
            );
        }
        self.err(d);
        Self::error(span)
    }

    /// `@name` (recv `None`) or `recv.@name`.
    fn field_read(&mut self, recv: Option<&ast::Expr>, name: &str, span: Span) -> Expr {
        let (recv_expr, t) = match self.field_target(recv, name, span) {
            Ok(x) => x,
            Err(e) => return e,
        };
        match self.field_index(t, name) {
            Some(i) => {
                let ty = self.field_ty(recv_expr.ty, t, i);
                let read = ex(
                    ExprKind::Field {
                        recv: Box::new(recv_expr),
                        index: i,
                    },
                    ty,
                    span,
                );
                self.narrowed(read)
            }
            None => self.unknown_field(t, name, span),
        }
    }

    /// The object whose field is accessed and its type, checking privacy.
    fn field_target(
        &mut self,
        recv: Option<&ast::Expr>,
        name: &str,
        span: Span,
    ) -> Result<(Expr, TypeId), Expr> {
        match recv {
            None => {
                if !self.instance {
                    let msg = if self.self_ty.is_some() {
                        format!("`@{name}` can't be used in a class method; there is no instance")
                    } else {
                        format!("`@{name}` can only be used inside a struct's instance methods")
                    };
                    self.err(Diagnostic::new(&E0415, msg).at(span));
                    return Err(Self::error(span));
                }
                let t = self.self_ty.expect("instance");
                let me = self.ck.self_type(t);
                Ok((ex(ExprKind::SelfRef, me, span), t))
            }
            Some(r) => {
                let rv = self.expr(r, Want::Value(None));
                let Some((t, _)) = self.ck.prog.head(rv.ty) else {
                    return Err(Self::error(span));
                };
                if self.self_ty != Some(t) {
                    let tn = self.name(rv.ty);
                    let mut d = Diagnostic::new(&E0415, format!("`@{name}` is private to {tn}"))
                        .at(span)
                        .label("used outside the type");
                    let has_getter = self.ck.prog.ty(t).methods.contains_key(name);
                    d = if has_getter {
                        let dot = Span::new(span.file, r.span.end as usize, span.end as usize);
                        d.fix(
                            format!("use the accessor `.{name}`"),
                            dot,
                            format!(".{name}"),
                            Applicability::Auto,
                        )
                    } else {
                        d.help(format!(
                            "declare it with `getter {name} : Type` in {tn} to read it from outside"
                        ))
                    };
                    self.err(d);
                    return Err(Self::error(span));
                }
                Ok((rv, t))
            }
        }
    }

    // ----- calls -----

    fn call_arg<'e>(&mut self, a: &'e ast::Arg) -> Option<CallArg<'e>> {
        let span = a.span();
        match a {
            ast::Arg::Pos(e) => Some(CallArg {
                name: None,
                value: ArgIn::Ast(e),
                span,
            }),
            ast::Arg::Mut(e) => Some(CallArg {
                name: None,
                value: ArgIn::Mut(e),
                span,
            }),
            ast::Arg::Named(n, e) => Some(CallArg {
                name: Some(n),
                value: ArgIn::Ast(e),
                span,
            }),
            ast::Arg::Type(t) => {
                // A bare constant parsed as a type argument: a value here.
                if let ast::TypeKind::Named { path, args } = &t.kind
                    && args.is_empty()
                {
                    let v = self.path_value(path, t.span);
                    return Some(CallArg {
                        name: None,
                        value: ArgIn::Typed(v),
                        span,
                    });
                }
                self.unsupported(span, "type arguments", "M6");
                None
            }
            ast::Arg::Splat(_) => {
                self.unsupported(span, "splat arguments", "M6");
                None
            }
            ast::Arg::ShortBlock(_) | ast::Arg::BlockPass(_) => {
                self.unsupported(span, "blocks", "M6");
                None
            }
        }
    }

    /// `Name(...)` or `recv::Name(...)`: generic types and enum variants.
    fn const_call(
        &mut self,
        recv: Option<&ast::Expr>,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        // `Shape::Circle(1.0)`: a variant, built like a call.
        if let Some(AK::Path(p)) = recv.map(|r| &r.kind)
            && let Some(Item::Type(t)) = self.ck.resolve_path_value(p, self.scope)
            && let Some(v) = self.variant_named(t, &name.text)
        {
            self.ck.saw(name.span, Item::Type(v), self.scope, false);
            return self.variant_value(v, args, span);
        }
        self.check_args_only(args);
        let path = match recv.map(|r| &r.kind) {
            Some(AK::Path(p)) => {
                let mut p = p.clone();
                p.names.push(name.clone());
                p
            }
            _ => ast::Path {
                global: false,
                names: vec![name.clone()],
                span: name.span,
            },
        };
        match self.ck.resolve_path_value(&path, self.scope) {
            Some(Item::Type(t)) if self.ck.prog.ty(t).kind == TypeKind::Unsupported => {
                Self::error(span)
            }
            Some(Item::Type(_)) => {
                self.err(
                    Diagnostic::new(&E0417, format!("`{}(...)` isn't a call", path.text()))
                        .at(span)
                        .help(format!(
                            "create a value with `{}.new(...)`; generic types arrive in M6",
                            path.text()
                        )),
                );
                Self::error(span)
            }
            Some(_) => {
                self.err(
                    Diagnostic::new(&E0417, format!("`{}` can't be called", path.text())).at(span),
                );
                Self::error(span)
            }
            None => Self::error(span),
        }
    }

    fn method_call_ast(
        &mut self,
        recv: &ast::Expr,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        // `s.spawn ...` on a scope's handle.
        if let AK::Ident(n) = &recv.kind
            && let Some(id) = self.local_quiet(n)
            && self.ck.prog.prim_of(self.locals[id.0 as usize].ty) == Some(Prim::Scope)
            && name.text == "spawn"
        {
            return self.spawn_call(id, args, span);
        }
        // `Box(Int64).new(...)` or `Ns::Box(Int64).new(...)`: a class
        // method with explicit type arguments.
        if let AK::Call {
            recv: trecv,
            name: tname,
            args: targs,
            block: None,
            ..
        } = &recv.kind
            && tname.text.starts_with(|c: char| c.is_ascii_uppercase())
            && trecv.as_ref().is_none_or(|r| matches!(r.kind, AK::Path(_)))
            // `Shape::Circle(1.0).area`: an enum variant, not a type.
            && !trecv.as_deref().is_some_and(|r| {
                matches!(&r.kind, AK::Path(p) if matches!(
                    self.ck.resolve_path_value(p, self.scope),
                    Some(Item::Type(t)) if self.variant_named(t, &tname.text).is_some()
                ))
            })
        {
            let path = match trecv.as_deref().map(|r| &r.kind) {
                Some(AK::Path(p)) => {
                    let mut p = p.clone();
                    p.names.push(tname.clone());
                    p
                }
                _ => ast::Path {
                    names: vec![tname.clone()],
                    global: false,
                    span: tname.span,
                },
            };
            if let Some(Item::Type(t)) = self.ck.resolve_path_value(&path, self.scope) {
                let mut tys = Vec::new();
                for a in targs {
                    let ty = match a {
                        ast::Arg::Type(ty) => self.ck.resolve_ty_arg(ty, self.scope),
                        // `Hash({Char, Char}, Int64)`: a tuple type parses as a
                        // tuple of values here (it starts with `{`); and
                        // `StaticArray(Int32, 4)`'s `4` as a number.
                        ast::Arg::Pos(e) => match expr_as_type(e) {
                            Some(ty) => self.ck.resolve_ty_arg(&ty, self.scope),
                            None => {
                                self.err(
                                    Diagnostic::new(&E0402, "expected a type argument")
                                        .at(e.span)
                                        .help("write a type: `Array(Int64)`, `Hash(String, {Char, Char})`"),
                                );
                                Ty::Error
                            }
                        },
                        _ => Ty::Error,
                    };
                    tys.push(ty);
                }
                let applied = self.ck.apply_type(t, tys.clone(), recv.span, &tname.text);
                if applied == Ty::Error {
                    self.check_args_only(args);
                    return Self::error(span);
                }
                return self.class_call_with(t, Some(tys), name, args, span);
            }
        }
        // `Type.method`, `Namespace.function`, or a call on a value.
        if let AK::Path(p) = &recv.kind {
            match self.ck.resolve_path_value(p, self.scope) {
                Some(Item::Type(t)) => {
                    if self.ck.prog.ty(t).kind == TypeKind::Unsupported {
                        self.check_args_only(args);
                        return Self::error(span);
                    }
                    // A drop's main type also reaches the drop's functions.
                    if let Some(d) = self.ck.main_type_drop(t)
                        && !self.ck.prog.ty(t).class_methods.contains_key(&name.text)
                        && self.ck.prog.free_funcs[d].contains_key(&name.text)
                    {
                        if let Some(n) = p.names.last() {
                            self.ck.saw_through_drop(n.span);
                        }
                        return self.drop_call(d, name, args, span);
                    }
                    return self.class_call(t, name, args, span);
                }
                Some(Item::Drop(d)) => return self.drop_call(d, name, args, span),
                Some(Item::Const(_)) => {}
                Some(Item::Alias(_)) => {
                    self.err(
                        Diagnostic::new(
                            &E0417,
                            format!(
                                "`{}` is an alias; call methods on the type it names",
                                p.text()
                            ),
                        )
                        .at(recv.span),
                    );
                    return Self::error(span);
                }
                None => {
                    self.check_args_only(args);
                    return Self::error(span);
                }
            }
        }
        let rv = self.expr(recv, Want::Value(None));
        self.method_call(rv, name, args, span)
    }

    fn check_args_only(&mut self, args: Vec<CallArg<'_>>) {
        for a in args {
            match a.value {
                ArgIn::Ast(e) | ArgIn::Mut(e) => {
                    self.expr(e, Want::Value(None));
                }
                ArgIn::Block(b) => self.block_not_taken(b, None),
                ArgIn::Typed(_) => {}
            }
        }
    }

    /// A block given to something that doesn't yield: reported, and its
    /// body still checked.
    fn block_not_taken(&mut self, b: &ast::Block, name: Option<&str>) {
        if let Some(n) = name {
            self.err(
                Diagnostic::new(&E0404, format!("`{n}` doesn't take a block"))
                    .at(b.span)
                    .help("a block goes to a method that `yield`s, or becomes the proc for the one proc parameter the arguments leave unfilled (SPEC §8)"),
            );
        }
        let saved = self.names.len();
        for p in &b.params {
            self.declare(&p.name.text, Ty::Error, p.name.span);
        }
        self.jumps.push(Jump::Block {
            block: None,
            call: Ty::Error,
        });
        let _ = self.block(&b.body, Want::Discard, b.span);
        self.jumps.pop();
        self.names.truncate(saved);
    }

    /// A call on a value.
    fn method_call(
        &mut self,
        recv: Expr,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        if let Ty::Union(_) = recv.ty {
            return self.union_method(recv, name, args, span);
        }
        if matches!(recv.ty, Ty::Error | Ty::Never) {
            self.check_args_only(args);
            return Self::error(span);
        }
        if matches!(name.text.as_str(), "[]" | "[]?")
            && self.ck.tuple_arity(recv.ty).is_some()
            && !matches!(args.as_slice(), [CallArg { name: None, value: ArgIn::Ast(a), .. }] if matches!(a.kind, AK::Int(_)) && name.text == "[]")
        {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(
                    &E0405,
                    "a tuple's values are read with a literal index, like `t[0]`",
                )
                .at(span)
                .help("each value may have its own type, so the index must be known when checking"),
            );
            return Self::error(span);
        }
        // `t[0]` on a tuple: its `item0`.
        if name.text == "[]"
            && let Some(n) = self.ck.tuple_arity(recv.ty)
            && let [
                CallArg {
                    name: None,
                    value: ArgIn::Ast(a),
                    ..
                },
            ] = args.as_slice()
            && let AK::Int(text) = &a.kind
        {
            let i: usize = text.replace('_', "").parse().unwrap_or(usize::MAX);
            if i >= n {
                self.err(
                    Diagnostic::new(
                        &E0405,
                        format!("this tuple has {n} values, so there's no value {i}"),
                    )
                    .at(a.span),
                );
                return Self::error(span);
            }
            let item = ast::Name {
                text: format!("item{i}"),
                span: name.span,
            };
            return self.method_call(recv, &item, Vec::new(), span);
        }
        if name.text == "wait"
            && args.is_empty()
            && let Some((t, targs)) = self.ck.prog.head(recv.ty)
            && self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Fiber)
        {
            return self.wait_call(recv, targs[0], span);
        }
        if matches!(name.text.as_str(), "value" | "value=" | "[]" | "[]=" | "+")
            && let Some((t, targs)) = self.ck.prog.head(recv.ty)
            && self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Pointer)
            && self.ck.prog.prim_of(targs[0]) == Some(Prim::Void)
        {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(
                    &E0903,
                    "a `Void*` is opaque: nothing can be read or written through it",
                )
                .at(name.span)
                .help("declare the C function with the pointer type it really returns (SPEC §12)"),
            );
            return Self::error(span);
        }
        if name.text == "to_unsafe"
            && args.is_empty()
            && self
                .ck
                .prog
                .head(recv.ty)
                .is_some_and(|(t, _)| self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Array))
        {
            self.err(
                Diagnostic::new(&E0908, "`to_unsafe` can only be an argument of a C call")
                    .at(span)
                    .help("pass it straight to the C function: `LibZ.compress(buf.to_unsafe, ...)` (SPEC §12)"),
            );
            return Self::error(span);
        }
        if name.text == "par_map"
            && let Some((t, targs)) = self.ck.prog.head(recv.ty)
            && self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Array)
            && let [
                CallArg {
                    value: ArgIn::Block(b),
                    ..
                },
            ] = args.as_slice()
        {
            let b = *b;
            return self.par_map(recv, targs[0], b, span);
        }
        if name.text == "use"
            && self.ck.prog.prim_of(recv.ty) == Some(Prim::Arena)
            && let [
                CallArg {
                    value: ArgIn::Block(b),
                    ..
                },
            ] = args.as_slice()
        {
            let b = *b;
            return self.arena_block(Some(recv), b, span);
        }
        if let Ty::Proc(_) = recv.ty {
            if name.text == "call" || name.text == "call_catching" {
                return self.proc_call(recv, args, span, name.text == "call_catching");
            }
            self.check_args_only(args);
            let pn = self.name(recv.ty);
            self.err(
                Diagnostic::new(&E0405, format!("{pn} has no method `{}`", name.text))
                    .at(name.span)
                    .help("run a proc with `.call(...)`, or `.call_catching(...)` to get a panic inside it as a `Panic`"),
            );
            return Self::error(span);
        }
        if matches!(name.text.as_str(), "add" | "sub")
            && let Some((t, targs)) = self.ck.prog.head(recv.ty)
            && self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Atomic)
            && self.ck.prog.prim_of(targs[0]) == Some(Prim::Bool)
        {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(&E0405, format!("Atomic(Bool) has no `{}`", name.text))
                    .at(name.span)
                    .help("use `set`, `swap` or `compare_and_set`"),
            );
            return Self::error(span);
        }
        let candidates = self.methods_of(recv.ty, &name.text);
        if let Some(iface) = self.ck.prog.interface_of(recv.ty)
            && name.text.starts_with("into_")
            && !candidates.is_empty()
        {
            self.check_args_only(args);
            let iname = self.ck.prog.ty(iface).name.clone();
            self.err(
                Diagnostic::new(&E0509, format!("can't call `{}` through a {iname} value: it takes `own self`", name.text))
                    .at(name.span)
                    .help("narrow it to a concrete type first, or call it where the concrete type is known (SPEC §5)"),
            );
            return Self::error(span);
        }
        if self.ck.prog.enum_of(recv.ty).is_some()
            && matches!(name.text.as_str(), "==" | "!=")
            && candidates.is_empty()
            && args.len() == 1
        {
            return self.enum_compare(recv, name, args, span);
        }
        // One member of an enum (flow typing narrowed it to one) compared
        // with a value of the enum: as the enum.
        if let Ty::Named(v) = recv.ty
            && let Some((e, _)) = self.ck.prog.ty(v).variant_of
            && self.ck.prog.ty(v).fields.is_empty()
            && matches!(name.text.as_str(), "==" | "!=")
            && candidates.is_empty()
            && args.len() == 1
        {
            let ety = Ty::Named(e);
            let whole = ex(ExprKind::Convert(Box::new(recv)), ety, span);
            return self.enum_compare(whole, name, args, span);
        }
        let Some((t, _)) = self.ck.prog.head(recv.ty) else {
            // A generic parameter: only its constraints' methods.
            if candidates.is_empty() {
                self.check_args_only(args);
                let tn = self.name(recv.ty);
                let cs: Vec<String> = match recv.ty {
                    Ty::Param(p) => self.ck.prog.params[p.0 as usize]
                        .constraints
                        .iter()
                        .map(|c| self.ck.prog.ty_name(*c))
                        .collect(),
                    _ => Vec::new(),
                };
                let help = if cs.is_empty() {
                    format!(
                        "`{tn}` has no constraints, so it has no methods; add one with `forall {tn} : Interface`"
                    )
                } else {
                    format!("`{tn}` only has the methods of {}", cs.join(" and "))
                };
                self.err(
                    Diagnostic::new(&E0405, format!("`{tn}` has no method `{}` here", name.text))
                        .at(name.span)
                        .help(help),
                );
                return Self::error(span);
            }
            return self.resolve_call(candidates, Some(recv), name, args, span, None, None);
        };
        if candidates.is_empty() {
            self.check_args_only(args);
            let tn = self.ck.prog.ty(t).name.clone();
            let mut names: Vec<String> = self.ck.prog.ty(t).methods.keys().cloned().collect();
            names.sort();
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let op = !name
                .text
                .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
            let mut d = Diagnostic::new(
                &E0405,
                if op {
                    format!("{tn} has no operator `{}`", name.text)
                } else {
                    format!("{tn} has no method `{}`", name.text)
                },
            )
            .at(name.span);
            if self
                .ck
                .prog
                .ty(t)
                .fields
                .iter()
                .any(|f| f.name == name.text)
            {
                d = d.help(format!("`@{}` is a private field; declare it with `getter {} : Type` to read it from outside", name.text, name.text));
            } else if self.ck.prog.ty(t).class_methods.contains_key(&name.text) {
                d = d.help(format!(
                    "`{}` is a class method; call it as `{tn}.{}`",
                    name.text, name.text
                ));
            } else if let Some((bang, what)) = self.bang_result(&recv) {
                d = d.help(format!(
                    "`{bang}` changes {what} in place and returns Nil; call `{}` on {what} instead",
                    name.text
                ));
            } else if name.text == "clone" {
                // Often reached for to hand a value to another method:
                // `mut` lends it for writing, `own` gives it away.
                d = d.help(format!(
                    "a struct or class gets `clone` from `@[Derive(Clone)]` on its declaration; to let a method change this {tn} instead, declare the parameter `mut x : {tn}` and pass `mut x`, or `own x : {tn}` to hand it over"
                ));
            } else if name.text == "[]=" && names.iter().any(|n| n == "set") {
                // `ENV["X"] = v`: a constant can't take `[]=`, so its
                // setter is a method.
                d = d.help(format!(
                    "{tn} sets a value with a method: `.set(key, value)`, as in `ENV.set(\"X\", v)`"
                ));
            } else if matches!(name.text.as_str(), "hex" | "to_hex" | "hexstring") && tn == "Array"
            {
                d = d.help(
                    "bytes as hex digits are `Digest.hex(bytes)` (`require \"digest\"`), and back with `Digest.unhex(text)`",
                );
            } else if let Some(c) = other_name(&name.text)
                && names.iter().any(|n| n == c)
            {
                d = d.help(format!("Rain spells `{}` as `{c}`", name.text)).fix(
                    format!("use `{c}`"),
                    name.span,
                    c,
                    Applicability::Suggestion,
                );
            } else if let Some(c) = names.iter().find(|n| **n == format!("{}!", name.text)) {
                // The one `!` method of the name called: `rain fix` applies
                // it (a receiver it can't change is the next check's error).
                d = d
                    .help(format!(
                        "`{c}` changes {} in place: Rain's methods that change their receiver end in `!`",
                        format_args!("the {}", words(&tn))
                    ))
                    .fix(
                        format!("use `{c}`"),
                        name.span,
                        c.clone(),
                        Applicability::Auto,
                    );
            } else if let Some(c) = closest(&name.text, &refs)
                && !op
            {
                d = d.fix(
                    format!("use `{c}`"),
                    name.span,
                    c,
                    Applicability::Suggestion,
                );
            }
            self.err(d);
            return Self::error(span);
        }
        self.resolve_call(candidates, Some(recv), name, args, span, Some(t), None)
    }

    /// A Nil receiver that is the result of a `!` method (`a.concat!(b)`):
    /// the method's name and what it changed ("the array").
    fn bang_result(&self, recv: &Expr) -> Option<(String, String)> {
        if self.ck.prog.prim_of(recv.ty) != Some(Prim::Nil) {
            return None;
        }
        let ExprKind::Call {
            func,
            recv: Some(inner),
            ..
        } = &recv.kind
        else {
            return None;
        };
        let bang = &self.ck.prog.func(*func).name;
        if !bang.ends_with('!') {
            return None;
        }
        let (t, _) = self.ck.prog.head(inner.ty)?;
        Some((
            bang.clone(),
            format!("the {}", words(&self.ck.prog.ty(t).name)),
        ))
    }

    fn class_call(
        &mut self,
        t: TypeId,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        self.class_call_with(t, None, name, args, span)
    }

    /// A class method call, with the type's generic arguments if written.
    fn class_call_with(
        &mut self,
        t: TypeId,
        class_args: Option<Vec<Ty>>,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        // `Shape::Circle(1.0)`: a variant, built like a call.
        if let Some(v) = self.variant_named(t, &name.text) {
            self.ck.saw(name.span, Item::Type(v), self.scope, false);
            return self.variant_value(v, args, span);
        }
        if name.text == "new" && self.ck.prog.ty(t).is_abstract {
            self.check_args_only(args);
            let tn = self.ck.prog.ty(t).name.clone();
            let subs: Vec<String> = self
                .ck
                .prog
                .subclasses(t)
                .iter()
                .map(|c| format!("`{}`", self.ck.prog.ty(*c).name))
                .collect();
            let mut d =
                Diagnostic::new(&E0602, format!("{tn} is abstract, so it can't be created"))
                    .at(span);
            d = if subs.is_empty() {
                d.help(format!(
                    "declare a class that inherits from it, `class Name < {tn}`, and create that"
                ))
            } else {
                d.help(format!("create one of its subclasses: {}", subs.join(", ")))
            };
            self.err(d);
            return Self::error(span);
        }
        let candidates = self
            .ck
            .prog
            .ty(t)
            .class_methods
            .get(&name.text)
            .cloned()
            .unwrap_or_default();
        // `Color::Red.to_s`: a member without data is a value.
        if candidates.is_empty()
            && self.ck.prog.ty(t).variant_of.is_some()
            && self.ck.prog.ty(t).fields.is_empty()
        {
            let v = self.variant_value(t, Vec::new(), name.span);
            return self.method_call(v, name, args, span);
        }
        if candidates.is_empty() {
            self.check_args_only(args);
            let tn = self.ck.prog.ty(t).name.clone();
            let mut d =
                Diagnostic::new(&E0405, format!("{tn} has no class method `{}`", name.text))
                    .at(name.span);
            if self.ck.prog.ty(t).methods.contains_key(&name.text) {
                d = d.help(format!(
                    "`{}` is an instance method; call it on a {tn} value",
                    name.text
                ));
            } else if matches!(self.ck.prog.ty(t).kind, TypeKind::Primitive(_))
                && name.text == "new"
            {
                d = d.help(format!("{tn} values are written as literals"));
            }
            self.err(d);
            return Self::error(span);
        }
        self.resolve_call(candidates, None, name, args, span, Some(t), class_args)
    }

    fn drop_call(
        &mut self,
        d: usize,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        let candidates: Vec<FuncId> = self.ck.prog.free_funcs[d]
            .get(&name.text)
            .cloned()
            .unwrap_or_default();
        let public: Vec<FuncId> = candidates
            .iter()
            .copied()
            .filter(|f| !self.ck.prog.func(*f).private)
            .collect();
        let ns = self.ck.input.drops[d].namespace.clone();
        if public.is_empty() {
            self.check_args_only(args);
            let msg = if candidates.is_empty() {
                format!("drop `{ns}` has no function `{}`", name.text)
            } else {
                format!(
                    "`{ns}.{}` is private to drop `{}`",
                    name.text, self.ck.input.drops[d].name
                )
            };
            let code = if candidates.is_empty() {
                &E0405
            } else {
                &E0412
            };
            self.err(Diagnostic::new(code, msg).at(name.span));
            return Self::error(span);
        }
        self.resolve_call(public, None, name, args, span, None, None)
    }

    /// L0005: a call without a receiver reached a method of type `t`, but
    /// the drop also has a function of that name, which the method hides
    /// here. `receiver` is how to name the method (`self`, or the type for
    /// a class method).
    fn hidden_function(&mut self, t: TypeId, name: &ast::Name, receiver: &str) {
        let drop = self.scope.drop;
        if self.ck.core == Some(drop) || !self.ck.prog.free_funcs[drop].contains_key(&name.text) {
            return;
        }
        let ns = self.ck.input.drops[drop].namespace.clone();
        let ty = self.ck.prog.ty(t).name.clone();
        self.err(
            Diagnostic::new(
                &L0005,
                format!(
                    "`{n}` here is `{ty}`'s own `{n}`, which hides the drop's function `{n}`",
                    n = name.text
                ),
            )
            .at(name.span)
            .help(format!(
                "to call the drop's function, write `{ns}.{n}(...)`; to keep calling the method, write `{receiver}.{n}(...)` (or rename one of them)",
                n = name.text
            )),
        );
    }

    /// A call without a receiver: `puts`, a method of `self`, a class
    /// method of the current type, or a top-level function.
    fn call_args(
        &mut self,
        _recv: Option<()>,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        if let Some(t) = self.self_ty {
            let me = self.ck.self_type(t);
            let own = if self.instance {
                self.methods_of(me, &name.text)
            } else {
                Vec::new()
            };
            if !own.is_empty() {
                let c = own;
                self.hidden_function(t, name, "self");
                let recv = ex(ExprKind::SelfRef, me, span);
                return self.resolve_call(c, Some(recv), name, args, span, Some(t), None);
            }
            if let Some(c) = self.ck.prog.ty(t).class_methods.get(&name.text).cloned()
                && !self.instance
            {
                let ty_name = self.ck.prog.ty(t).name.clone();
                self.hidden_function(t, name, &ty_name);
                return self.resolve_call(c, None, name, args, span, Some(t), None);
            }
        }
        // Top-level functions: this drop's (visible from this file), then core's.
        let drop = self.scope.drop;
        if let Some(c) = self.ck.prog.free_funcs[drop].get(&name.text).cloned() {
            let file_ids: Vec<rain_diagnostics::FileId> =
                c.iter().map(|f| self.ck.prog.func(*f).file).collect();
            let my = self.ck.input.drops[drop].files[self.scope.file].id;
            let req: Vec<rain_diagnostics::FileId> = self.ck.input.drops[drop].files
                [self.scope.file]
                .requires
                .iter()
                .map(|&i| self.ck.input.drops[drop].files[i].id)
                .collect();
            let core = self.ck.core == Some(drop);
            if !core && !file_ids.iter().any(|f| *f == my || req.contains(f)) {
                let target = self.ck.input.drops[drop]
                    .files
                    .iter()
                    .position(|f| f.id == file_ids[0])
                    .unwrap_or(0);
                let d =
                    self.ck
                        .require_fix(self.scope, target, name.span, &format!("`{}`", name.text));
                self.err(d);
                self.check_args_only(args);
                return Self::error(span);
            }
            return self.resolve_call(c, None, name, args, span, None, None);
        }
        if let Some(core) = self.ck.core
            && core != drop
            && let Some(c) = self.ck.prog.free_funcs[core].get(&name.text).cloned()
        {
            return self.resolve_call(c, None, name, args, span, None, None);
        }
        if name.text == "pointerof" {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(&E0908, "`pointerof` can only be an argument of a C call")
                    .at(span)
                    .help("pass it straight to the C function: `LibSqlite.open(path, pointerof(db))` (SPEC §12)"),
            );
            return Self::error(span);
        }
        if name.text == "puts" {
            return self.puts(args, span);
        }
        if name.text == "p" && args.len() == 1 && self.local("p").is_none() {
            return self.p(args, span);
        }
        if name.text == "assert" {
            return self.assert(args, span);
        }
        if name.text == "panic" {
            return self.panic(args, span);
        }
        if name.text == "template" {
            return self.template(args, span);
        }
        if name.text == "embed" || name.text == "embed_text" {
            return self.embed(args, span, name.text == "embed_text");
        }
        if name.text == "assert_eq" {
            return self.assert_eq(args, span);
        }
        if let Some(id) = self.local(&name.text) {
            let _ = id;
            self.check_args_only(args);
            self.err(
                Diagnostic::new(
                    &E0417,
                    format!("`{}` is a local variable, not a method", name.text),
                )
                .at(name.span),
            );
            return Self::error(span);
        }
        self.check_args_only(args);
        self.unknown_name(name);
        Self::error(span)
    }

    fn unknown_name(&mut self, name: &ast::Name) {
        let mut names: Vec<String> = self
            .names
            .iter()
            .map(|(n, _)| n.clone())
            .filter(|n| !n.starts_with('%'))
            .collect();
        names.extend(self.ck.visible_names(self.scope, false));
        names.extend(self.ck.prog.free_funcs[self.scope.drop].keys().cloned());
        if let Some(t) = self.self_ty {
            names.extend(self.ck.prog.ty(t).methods.keys().cloned());
            names.extend(self.ck.prog.ty(t).class_methods.keys().cloned());
        }
        names.push("puts".into());
        names.push("assert".into());
        names.push("assert_eq".into());
        names.push("panic".into());
        names.push("p".into());
        names.sort();
        names.dedup();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut d = Diagnostic::new(&E0401, format!("unknown name `{}`", name.text))
            .at(name.span)
            .label("not a local variable, method or function in scope");
        if let Some(c) = closest(&name.text, &refs) {
            d = d.fix(
                format!("use `{c}`"),
                name.span,
                c,
                Applicability::Suggestion,
            );
        }
        self.err(d);
    }

    fn assert(&mut self, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let nil = self.prim(Prim::Nil);
        if args.len() != 1 || args[0].name.is_some() {
            self.check_args_only(args);
            self.err(Diagnostic::new(&E0404, "`assert` takes one Bool").at(span));
            return Self::error(span);
        }
        let arg = args.into_iter().next().expect("one");
        let c = match arg.value {
            ArgIn::Ast(e) | ArgIn::Mut(e) => self.cond(e),
            ArgIn::Typed(v) => v,
            ArgIn::Block(b) => {
                self.block_not_taken(b, Some("assert"));
                return Self::error(span);
            }
        };
        ex(ExprKind::Assert(Box::new(c)), nil, span)
    }

    /// `panic(message)`: ends the program with R0112 (SPEC §16).
    /// `template("page.ecr")`: the template's text as Rain statements
    /// appending to a fresh string, checked here so it sees this scope's
    /// variables; the value is the string.
    fn template(&mut self, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let lit = match args.as_slice() {
            [
                CallArg {
                    name: None,
                    value: ArgIn::Ast(e),
                    ..
                },
            ] => match &e.kind {
                AK::Str(l) => match l.parts.as_slice() {
                    [ast::StrPart::Text(t)] => Some(t.clone()),
                    [] => Some(String::new()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let Some(path) = lit else {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(
                    &E0218,
                    "`template` takes the template's path as a plain string",
                )
                .at(span)
                .help("write the path literally, like `template(\"views/page.ecr\")`"),
            );
            return Self::error(span);
        };
        let found = self.ck.input.drops[self.scope.drop].files[self.scope.file]
            .templates
            .iter()
            .find(|(p, _)| *p == path)
            .map(|(_, id)| *id);
        // A missing file was reported when the drop was loaded.
        let Some(tid) = found else {
            return Self::error(span);
        };
        let text = self.ck.input.map.file(tid).text.clone();
        self.templates += 1;
        let buf = format!("__template{}", self.templates);
        let generated = match crate::template::generate(&text, tid, &buf) {
            Ok(g) => g,
            Err((msg, at)) => {
                self.err(
                    Diagnostic::new(&E0218, msg)
                        .at(Span::new(tid, at, (at + 2).min(text.len())))
                        .help("close it with `%>`"),
                );
                return Self::error(span);
            }
        };
        let parsed = rain_syntax::parse_mapped(&generated.src, &|a, b| generated.map(a, b));
        if !parsed.errors.is_empty() {
            for e in parsed.errors {
                self.err(e);
            }
            return Self::error(span);
        }
        let items: &[ast::Expr] = &parsed.file.items;
        let string = self.prim(Prim::String);
        let b = self.block(items, Want::Value(Some(string)), span);
        for lint in &generated.lints {
            self.template_lint(&b, lint);
        }
        Expr { span, ..b }
    }

    /// E0221 (inside `<script>`, an `on*` attribute, a URL's start or
    /// `srcdoc`) or
    /// L0006 (elsewhere) for a `<%= x %>` in a context HTML escaping doesn't
    /// protect,
    /// unless `x` is a number, `Bool` or `nil`, whose text is safe
    /// anywhere.
    fn template_lint(&mut self, b: &Expr, lint: &crate::template::Lint) {
        fn find<'e>(e: &'e Expr, span: Span, prog: &Program) -> Option<&'e Expr> {
            if let ExprKind::Call { func, .. } = &e.kind
                && e.span == span
                && prog.funcs[func.0 as usize].name == "html_escape"
            {
                return Some(e);
            }
            e.children().into_iter().find_map(|c| find(c, span, prog))
        }
        // `(x).to_s.html_escape`: the value is `to_s`'s receiver.
        let value = find(b, lint.span, &self.ck.prog).and_then(|e| match &e.kind {
            ExprKind::Call { recv: Some(r), .. } => match &r.kind {
                ExprKind::Call { recv: Some(v), .. } => Some(v.ty),
                _ => Some(r.ty),
            },
            _ => None,
        });
        let safe = [
            Prim::Int8,
            Prim::Int16,
            Prim::Int32,
            Prim::Int64,
            Prim::UInt8,
            Prim::UInt16,
            Prim::UInt32,
            Prim::UInt64,
            Prim::Float32,
            Prim::Float64,
            Prim::Bool,
            Prim::Nil,
        ];
        if value.is_some_and(|t| t == Ty::Error || safe.iter().any(|p| t == self.prim(*p))) {
            return;
        }
        let (msg, help) = lint.message();
        let code = if lint.is_error() { &E0221 } else { &L0006 };
        self.err(Diagnostic::new(code, msg).at(lint.span).help(help));
    }

    /// `embed("pattern")` and `embed_text("file")` (SPEC §11): the files
    /// the drop's loading found for the pattern, as an `EmbeddedFiles` of
    /// their keys and ids, or one file's text. The contents stay out of the
    /// checked code: each backend reads them by id.
    fn embed(&mut self, args: Vec<CallArg<'_>>, span: Span, text: bool) -> Expr {
        let what = if text { "embed_text" } else { "embed" };
        let lit = match args.as_slice() {
            [
                CallArg {
                    name: None,
                    value: ArgIn::Ast(e),
                    ..
                },
            ] => match &e.kind {
                AK::Str(l) => match l.parts.as_slice() {
                    [ast::StrPart::Text(t)] => Some(t.clone()),
                    [] => Some(String::new()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let Some(pattern) = lit else {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(&E0220, format!("`{what}` takes its pattern as a plain string"))
                    .at(span)
                    .help(format!(
                        "write the path literally, like `{what}(\"../public/**\")`; files are found when the program is built"
                    )),
            );
            return Self::error(span);
        };
        let found = self.ck.input.drops[self.scope.drop].files[self.scope.file]
            .embeds
            .iter()
            .find(|(p, t, _)| *p == pattern && *t == text)
            .map(|(_, _, files)| files.clone());
        // A pattern that matched nothing was reported when the drop was
        // loaded.
        let Some(files) = found else {
            return Self::error(span);
        };
        let src = if text {
            format!("EmbeddedFiles.read_text({})\n", rain_literal(&files[0].1))
        } else {
            let keys: Vec<String> = files.iter().map(|(k, _)| rain_literal(k)).collect();
            let ids: Vec<String> = files.iter().map(|(_, i)| rain_literal(i)).collect();
            format!(
                "EmbeddedFiles.new([{}], [{}])\n",
                keys.join(", "),
                ids.join(", ")
            )
        };
        let parsed = rain_syntax::parse_mapped(&src, &|_, _| span);
        if !parsed.errors.is_empty() {
            for e in parsed.errors {
                self.err(e);
            }
            return Self::error(span);
        }
        let items: &[ast::Expr] = &parsed.file.items;
        let want = if text {
            Want::Value(Some(self.prim(Prim::String)))
        } else {
            Want::Value(None)
        };
        let b = self.block(items, want, span);
        Expr { span, ..b }
    }

    fn panic(&mut self, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let string = self.prim(Prim::String);
        if args.len() != 1 || args[0].name.is_some() {
            self.check_args_only(args);
            self.err(Diagnostic::new(&E0404, "`panic` takes one String").at(span));
            return Self::error(span);
        }
        let arg = args.into_iter().next().expect("one");
        let m = match arg.value {
            ArgIn::Ast(e) | ArgIn::Mut(e) => self.expr(e, Want::Value(Some(string))),
            ArgIn::Typed(v) => v,
            ArgIn::Block(b) => {
                self.block_not_taken(b, Some("panic"));
                return Self::error(span);
            }
        };
        let m = self.coerce(m, string, "the message");
        if m.ty == Ty::Error {
            return Self::error(span);
        }
        ex(ExprKind::Panic(Box::new(m)), Ty::Never, span)
    }

    fn assert_eq(&mut self, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let nil = self.prim(Prim::Nil);
        if args.len() != 2 || args.iter().any(|a| a.name.is_some()) {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(
                    &E0404,
                    "`assert_eq` takes two values: `assert_eq(actual, expected)`",
                )
                .at(span),
            );
            return Self::error(span);
        }
        let mut it = args.into_iter();
        let (a, e) = (it.next().expect("two"), it.next().expect("two"));
        let actual = match a.value {
            ArgIn::Ast(x) | ArgIn::Mut(x) => self.expr(x, Want::Value(None)),
            ArgIn::Typed(v) => v,
            ArgIn::Block(b) => {
                self.block_not_taken(b, Some("assert_eq"));
                return Self::error(span);
            }
        };
        // A union actual (`T?`) is compared with a value of one of its
        // members, as `==` on a union allows: `assert_eq(s.to_f64, 1.5)`.
        let union = self.ck.prog.is_union(actual.ty);
        let members = self.ck.prog.union_members(actual.ty);
        let want = if union {
            let others: Vec<Ty> = members.iter().copied().filter(|m| *m != nil).collect();
            match (&e.value, others.as_slice()) {
                (ArgIn::Ast(x), _) if matches!(x.kind, AK::Nil) => None,
                (_, [one]) => Some(*one),
                _ => None,
            }
        } else {
            Some(actual.ty)
        };
        let expected = match e.value {
            ArgIn::Ast(x) | ArgIn::Mut(x) => self.expr(x, Want::Value(want)),
            ArgIn::Typed(v) => v,
            ArgIn::Block(b) => {
                self.block_not_taken(b, Some("assert_eq"));
                return Self::error(span);
            }
        };
        let expected = if union && members.contains(&expected.ty) {
            expected
        } else {
            self.coerce(
                expected,
                actual.ty,
                "the expected value (it must have the actual value's type)",
            )
        };
        if matches!(actual.ty, Ty::Error | Ty::Never) || expected.ty == Ty::Error {
            return Self::error(span);
        }
        let (espan, ty) = (expected.span, actual.ty);
        // A place (a variable, a field) is read where it is, so it stays
        // usable; anything else is evaluated once into a temporary.
        let mut sets = Vec::new();
        let mut once = |cx: &mut Self, v: Expr| -> Expr {
            // A constant is read where it is too: it can't change.
            if cx.is_place(&v) || matches!(v.kind, ExprKind::Const(_)) {
                return v;
            }
            // A value lent by a getter or an index (`Location.fixed(1).name`)
            // is kept as a copy.
            let lent = match &v.kind {
                ExprKind::Call { func, .. } => {
                    matches!(cx.ck.prog.func(*func).body, FuncBody::Getter(_))
                        || (matches!(cx.ck.prog.func(*func).body, FuncBody::Intrinsic)
                            && matches!(cx.ck.prog.func(*func).name.as_str(), "[]" | "[]?"))
                }
                _ => false,
            };
            let v = if lent
                && cx
                    .methods_of(v.ty, "clone")
                    .iter()
                    .any(|f| cx.ck.prog.func(*f).params.is_empty())
            {
                let sp = v.span;
                let n = ast::Name {
                    text: "clone".into(),
                    span: sp,
                };
                cx.method_call(v, &n, Vec::new(), sp)
            } else {
                v
            };
            let (t, sp) = (v.ty, v.span);
            let id = cx.temp(t, sp);
            sets.push(ex(ExprKind::Assign(id, Box::new(v)), t, sp));
            ex(ExprKind::Local(id), t, sp)
        };
        let a_read = once(self, actual);
        let e_read = once(self, expected);
        if union {
            let eq = ast::Name {
                text: "==".into(),
                span,
            };
            let arg = CallArg {
                name: None,
                value: ArgIn::Typed(e_read.clone()),
                span: espan,
            };
            let cond = self.method_call(a_read.clone(), &eq, vec![arg], span);
            let actual_s = self.show(a_read.clone(), true);
            let expected_s = self.show(e_read.clone(), true);
            if cond.ty == Ty::Error || actual_s.ty == Ty::Error || expected_s.ty == Ty::Error {
                return Self::error(span);
            }
            let check = ex(
                ExprKind::AssertEq {
                    cond: Box::new(cond),
                    actual: Box::new(actual_s),
                    expected: Box::new(expected_s),
                    quote: false,
                },
                nil,
                span,
            );
            sets.push(check);
            return ex(ExprKind::Block(sets), nil, span);
        }
        let eq = ast::Name {
            text: "==".into(),
            span,
        };
        let arg = CallArg {
            name: None,
            value: ArgIn::Typed(e_read.clone()),
            span: espan,
        };
        let cond = self.method_call(a_read.clone(), &eq, vec![arg], span);
        let actual_s = self.stringify(a_read.clone(), "show");
        let expected_s = self.stringify(e_read.clone(), "show");
        if cond.ty == Ty::Error || actual_s.ty == Ty::Error {
            return Self::error(span);
        }
        let quote = ty == self.prim(Prim::String);
        let check = ex(
            ExprKind::AssertEq {
                cond: Box::new(cond),
                actual: Box::new(actual_s),
                expected: Box::new(expected_s),
                quote,
            },
            nil,
            span,
        );
        sets.push(check);
        ex(ExprKind::Block(sets), nil, span)
    }

    /// `p value`: prints the value as `inspect` writes it (each member of a
    /// union by its own `inspect`, `nil` as `nil`).
    fn p(&mut self, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let nil = self.prim(Prim::Nil);
        let arg = args.into_iter().next().expect("one");
        let v = match arg.value {
            ArgIn::Ast(e) | ArgIn::Mut(e) => self.expr(e, Want::Value(None)),
            ArgIn::Typed(v) => v,
            ArgIn::Block(b) => {
                self.block_not_taken(b, Some("p"));
                return Self::error(span);
            }
        };
        if v.ty == Ty::Error {
            return Self::error(span);
        }
        // A place is read where it is (it stays usable); a union read from
        // anything else goes in a temporary, since each member test reads
        // it.
        if self.is_place(&v) || !self.ck.prog.is_union(v.ty) {
            let s = self.inspected(v);
            if s.ty == Ty::Error {
                return Self::error(span);
            }
            return ex(ExprKind::Puts(Some(Box::new(s))), nil, span);
        }
        let (t, sp) = (v.ty, v.span);
        let id = self.temp(t, sp);
        let set = ex(ExprKind::Assign(id, Box::new(v)), t, sp);
        let s = self.inspected(ex(ExprKind::Local(id), t, sp));
        if s.ty == Ty::Error {
            return Self::error(span);
        }
        let out = ex(ExprKind::Puts(Some(Box::new(s))), nil, span);
        ex(ExprKind::Block(vec![set, out]), nil, span)
    }

    /// A value's `inspect` (its `to_s` if it has none); a union's by the
    /// member it holds. `v` must be safe to read more than once.
    fn inspected(&mut self, v: Expr) -> Expr {
        let string = self.prim(Prim::String);
        let nil = self.prim(Prim::Nil);
        let span = v.span;
        if v.ty == nil {
            return ex(ExprKind::Str("nil".into()), string, span);
        }
        if !self.ck.prog.is_union(v.ty) || self.ck.prog.enum_of(v.ty).is_some() {
            let has = self
                .methods_of(v.ty, "inspect")
                .iter()
                .any(|f| self.ck.prog.func(*f).params.is_empty());
            if has {
                let n = ast::Name {
                    text: "inspect".into(),
                    span,
                };
                return self.method_call(v, &n, Vec::new(), span);
            }
            let has_to_s = self
                .methods_of(v.ty, "to_s")
                .iter()
                .any(|f| self.ck.prog.func(*f).params.is_empty());
            if !has_to_s {
                // Neither `inspect` nor `to_s`: the type's name, as `#<User>`.
                let text = format!("#<{}>", self.name(v.ty));
                return ex(
                    ExprKind::Block(vec![v, ex(ExprKind::Str(text), string, span)]),
                    string,
                    span,
                );
            }
            return self.stringify(v, "show");
        }
        let members = self.ck.prog.union_members(v.ty);
        let mut out: Option<Expr> = None;
        for (i, m) in members.iter().enumerate().rev() {
            let part = self.view(v.clone(), *m);
            let shown = self.inspected(part);
            out = Some(match out {
                None => shown,
                Some(rest) => {
                    let test = ex(
                        ExprKind::IsMember {
                            value: Box::new(v.clone()),
                            members: vec![i],
                        },
                        self.prim(Prim::Bool),
                        span,
                    );
                    ex(
                        ExprKind::If {
                            cond: Box::new(test),
                            then: Box::new(shown),
                            els: Some(Box::new(rest)),
                        },
                        string,
                        span,
                    )
                }
            });
        }
        out.unwrap_or_else(|| Self::error(span))
    }

    fn puts(&mut self, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let nil = self.prim(Prim::Nil);
        if args.len() > 1 {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(&E0404, "`puts` takes one value")
                    .at(span)
                    .help("interpolate several values into one string: `puts \"#{a} #{b}\"`"),
            );
            return Self::error(span);
        }
        let Some(arg) = args.into_iter().next() else {
            return ex(ExprKind::Puts(None), nil, span);
        };
        if let Some(n) = arg.name {
            self.err(
                Diagnostic::new(&E0416, format!("`puts` has no parameter `{}`", n.text)).at(n.span),
            );
        }
        let v = match arg.value {
            ArgIn::Ast(e) | ArgIn::Mut(e) => self.expr(e, Want::Value(None)),
            ArgIn::Typed(v) => v,
            ArgIn::Block(b) => {
                self.block_not_taken(b, Some("puts"));
                return Self::error(span);
            }
        };
        if self.ck.prog.is_union(v.ty) && self.ck.prog.enum_of(v.ty).is_none() && self.is_place(&v)
        {
            let s = self.show(v, false);
            if s.ty == Ty::Error {
                return Self::error(span);
            }
            return ex(ExprKind::Puts(Some(Box::new(s))), nil, span);
        }
        if self.ck.prog.is_union(v.ty) && self.ck.prog.enum_of(v.ty).is_none() {
            // `puts maybe`: each member's `to_s`, nil as an empty line.
            let (t, sp) = (v.ty, v.span);
            let id = self.temp(t, sp);
            let set = ex(ExprKind::Assign(id, Box::new(v)), t, sp);
            let s = self.show(ex(ExprKind::Local(id), t, sp), false);
            if s.ty == Ty::Error {
                return Self::error(span);
            }
            let p = ex(ExprKind::Puts(Some(Box::new(s))), nil, span);
            return ex(ExprKind::Block(vec![set, p]), nil, span);
        }
        let s = self.stringify(v, "print");
        ex(ExprKind::Puts(Some(Box::new(s))), nil, span)
    }

    /// Picks the overload by argument count, binds arguments to parameters,
    /// and checks visibility and constructor rules.
    #[allow(clippy::too_many_arguments)]
    fn resolve_call(
        &mut self,
        candidates: Vec<FuncId>,
        recv: Option<Expr>,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
        owner: Option<TypeId>,
        class_args: Option<Vec<Ty>>,
    ) -> Expr {
        // The block, if any, is the last argument.
        let mut args = args;
        let block = match args.last().map(|a| matches!(a.value, ArgIn::Block(_))) {
            Some(true) => match args.pop().map(|a| a.value) {
                Some(ArgIn::Block(b)) => Some(b),
                _ => None,
            },
            _ => None,
        };
        let n = args.len();
        // Each candidate's parameter defaults, which one declared later
        // hasn't had checked yet: until then its defaults are missing, so
        // a call leaving them out wouldn't fit it.
        if candidates.len() > 1 {
            for g in &candidates {
                if let Some(Some(i)) = self.ck.fn_source.get(g.0 as usize).copied() {
                    self.ck.check_defaults(i);
                }
            }
        }
        let yields = |cx: &Self, g: &FuncId| {
            cx.ck.prog.func(*g).block.is_some() || cx.ck.infer_block.contains(g)
        };
        // A block given to a method that doesn't yield may be an argument:
        // the proc for a proc parameter (SPEC §8).
        let fits = |cx: &Self, g: &FuncId| {
            let f = cx.ck.prog.func(*g);
            let n = if block.is_some() && !yields(cx, g) {
                n + 1
            } else {
                n
            };
            match cx.ck.prog.splats.get(g) {
                // The splat parameter takes any number of arguments.
                Some(_) => f.min_args().saturating_sub(1) <= n,
                None => f.min_args() <= n && n <= f.max_args(),
            }
        };
        // Among those the count fits, one that takes a block when one is
        // given (and doesn't when none is): `File.open(path) { |f| ... }`.
        let chosen = candidates
            .iter()
            .copied()
            .find(|g| fits(self, g) && yields(self, g) == block.is_some())
            .or_else(|| candidates.iter().copied().find(|g| fits(self, g)));
        // With a single definition, bind anyway: the specific problem (a
        // missing field, an argument given twice) is more useful than a count.
        let chosen = chosen.or(if candidates.len() == 1 {
            Some(candidates[0])
        } else {
            None
        });
        let Some(fid) = chosen else {
            self.check_args_only(args);
            let mut counts: Vec<String> = candidates
                .iter()
                .map(|f| {
                    let f = self.ck.prog.func(*f);
                    if f.min_args() == f.max_args() {
                        f.min_args().to_string()
                    } else {
                        format!("{} to {}", f.min_args(), f.max_args())
                    }
                })
                .collect();
            counts.sort();
            counts.dedup();
            let s = if n == 1 { "" } else { "s" };
            self.err(
                Diagnostic::new(
                    &E0404,
                    format!(
                        "`{}` takes {} argument(s), but {n} {} given",
                        name.text,
                        counts.join(" or "),
                        if n == 1 { "was" } else { "were" }
                    ),
                )
                .at(span)
                .label(format!("{n} argument{s}")),
            );
            return Self::error(span);
        };
        // The callee's parameter defaults, which a function (or a type's
        // `new`) declared later hasn't had checked yet.
        if let Some(Some(i)) = self.ck.fn_source.get(fid.0 as usize).copied() {
            self.ck.check_defaults(i);
        }
        if let FuncBody::Constructor(_) = self.ck.prog.func(fid).body
            && let Owner::Class(t) = self.ck.prog.func(fid).owner
        {
            self.ck.ensure_field_defaults(t);
        }
        // Visibility.
        let f = self.ck.prog.func(fid).clone();
        if f.name == "finalize" && matches!(f.owner, Owner::Instance(_)) {
            self.check_args_only(args);
            self.err(
                Diagnostic::new(&E0310, "`finalize` runs automatically and can't be called")
                    .at(name.span)
                    .help("it runs when the value's owner goes away; to end a value early, let it go out of scope or move it into a method that consumes it"),
            );
            return Self::error(span);
        }
        if f.private {
            let inside = match f.owner {
                _ if f.private_drop => f.drop == self.scope.drop,
                Owner::Instance(t) | Owner::Class(t) => self.self_ty == Some(t),
                Owner::Free => f.drop == self.scope.drop,
            };
            if !inside && f.private_drop {
                // `private(drop)`: name the drop it belongs to.
                let dn = self.ck.input.drops[f.drop].name.clone();
                // Named as the caller writes it: another drop's types carry
                // its namespace.
                let ns = &self.ck.input.drops[f.drop].namespace;
                let tn = |t: TypeId| {
                    let n = &self.ck.prog.ty(t).name;
                    if ns.is_empty() || n.starts_with(&format!("{ns}::")) {
                        n.clone()
                    } else {
                        format!("{ns}::{n}")
                    }
                };
                let what = match (f.owner, &f.body) {
                    (_, FuncBody::Constructor(t)) => format!("`{}.new`", tn(*t)),
                    (Owner::Instance(t), _) => format!("`{}#{}`", tn(t), f.name),
                    (Owner::Class(t), _) => format!("`{}.{}`", tn(t), f.name),
                    (Owner::Free, _) => format!("`{ns}.{}`", f.name),
                };
                self.check_args_only(args);
                self.err(
                    Diagnostic::new(&E0412, format!("{what} is private to drop `{dn}`"))
                        .at(name.span)
                        .note(format!(
                            "it's declared `private(drop)`: only code in the `{dn}` drop uses it"
                        )),
                );
                return Self::error(span);
            }
            if !inside {
                let msg = if let FuncBody::Constructor(t) = f.body {
                    let tn = self.ck.prog.ty(t).name.clone();
                    self.check_args_only(args);
                    self.err(
                        Diagnostic::new(&E0412, format!("`{tn}.new` is private"))
                            .at(span)
                            .note(format!(
                                "{tn} declares `private new`, so only its own methods construct it"
                            ))
                            .help(self.constructor_hint(t)),
                    );
                    return Self::error(span);
                } else {
                    "private methods can only be called from the type's own methods"
                };
                self.ck.private_err(&f.name, name.span, msg);
            }
        }
        let is_ctor = matches!(f.body, FuncBody::Constructor(_));
        let outside_ctor = is_ctor && owner.is_some_and(|t| self.self_ty != Some(t));
        // Generic parameters: those the receiver (or `Type(Args).`) fixes,
        // and those to infer from the arguments.
        let recv_ty = recv.as_ref().map(|r| r.ty);
        let (mut map, inferable) = self.generic_binding(fid, recv_ty, class_args);
        // A block given to a method that doesn't yield: the proc for the
        // one proc parameter the arguments leave unfilled (SPEC §8).
        let mut block = block;
        let mut ok = true;
        let block_param = match block {
            Some(b) => {
                let yielding = yields(self, &fid);
                match self.block_target(
                    fid,
                    &args,
                    outside_ctor,
                    f.drop == self.scope.drop,
                    yielding,
                    b,
                ) {
                    BlockTarget::Param(i) => {
                        block = None;
                        Some((i, b))
                    }
                    BlockTarget::Yield => None,
                    BlockTarget::Ambiguous => {
                        // A method that yields still checks the block as its own.
                        if !yielding {
                            self.block_not_taken(b, None);
                            block = None;
                        }
                        ok = false;
                        None
                    }
                }
            }
            None => None,
        };
        let skip = block_param.map(|(i, _)| i);
        // A splat parameter: the positional arguments from its index on
        // become one array argument.
        let args = match self.ck.prog.splats.get(&fid).copied() {
            Some(s) => {
                let before = s - usize::from(skip.is_some_and(|i| i < s));
                self.gather_splat(fid, s, before, args, &map, span)
            }
            None => args,
        };
        // Where each positional argument goes, for L0002's fix: naming one
        // means naming those after it too, or they'd shift to the wrong
        // parameters (`f(x, flag: true, y)` gives `y` to `flag` again).
        let positional: Vec<(usize, Span, bool)> = {
            let mut n = 0;
            let mut out = Vec::new();
            for a in &args {
                if a.name.is_none() {
                    if Some(n) == skip {
                        n += 1;
                    }
                    out.push((n, a.span, matches!(a.value, ArgIn::Block(_))));
                    n += 1;
                }
            }
            out
        };
        // Bind arguments.
        let mut slots: Vec<Option<Expr>> = vec![None; f.params.len()];
        let mut given: Vec<Option<Span>> = vec![None; f.params.len()];
        let mut next_pos = 0;
        for a in args {
            let idx = match a.name {
                None => {
                    // Positional arguments go around the block's parameter.
                    if Some(next_pos) == skip {
                        next_pos += 1;
                    }
                    let i = next_pos;
                    next_pos += 1;
                    // `copy(a, b, true)`: say what the flag is (L0002).
                    if let ArgIn::Ast(e) = a.value
                        && let AK::Bool(_) = e.kind
                        && let Some(p) = f.params.get(i)
                        // A flag: a parameter declared `Bool` (a generic
                        // `T` that happens to be one names nothing).
                        && p.ty == self.ck.prog.prim(Prim::Bool)
                        // `Any::Bool(true)`: an enum member's one value says
                        // what it is.
                        && !matches!(f.body, FuncBody::Constructor(v)
                            if self.ck.prog.ty(v).variant_of.is_some() && f.params.len() == 1)
                        && f.name
                            .starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
                        && !f.name.ends_with('=')
                        && Some(self.scope.drop) != self.ck.prog.core_drop
                    {
                        let mut d = Diagnostic::new(
                            &L0002,
                            format!(
                                "name this argument: `{}: {}`",
                                p.name,
                                if matches!(e.kind, AK::Bool(true)) {
                                    "true"
                                } else {
                                    "false"
                                }
                            ),
                        )
                        .at(e.span)
                        .fix(
                            format!("name it `{}:`", p.name),
                            Span::at(e.span.file, e.span.start as usize),
                            format!("{}: ", p.name),
                            Applicability::Auto,
                        );
                        // The positional arguments after it get their names too.
                        let later: Vec<(usize, Span)> = positional
                            .iter()
                            .filter(|(j, _, block)| *j > i && !block)
                            .map(|(j, s, _)| (*j, *s))
                            .collect();
                        if let Some(fix) = d.fix.as_mut()
                            && !later.is_empty()
                        {
                            fix.message =
                                format!("name it `{}:`, and the arguments after it", p.name);
                            for (j, s) in later {
                                if let Some(q) = f.params.get(j) {
                                    fix.edits.push(Edit {
                                        span: Span::at(s.file, s.start as usize),
                                        replacement: format!("{}: ", q.name),
                                    });
                                }
                            }
                        }
                        self.err(d);
                    }
                    i
                }
                Some(n) => match f.params.iter().position(|p| p.name == n.text) {
                    Some(i) => i,
                    None => {
                        let names: Vec<&str> = f.params.iter().map(|p| p.name.as_str()).collect();
                        let mut d = Diagnostic::new(
                            &E0416,
                            format!("`{}` has no parameter `{}`", f.name, n.text),
                        )
                        .at(n.span);
                        if let Some(c) = closest(&n.text, &names) {
                            d = d.fix(format!("use `{c}:`"), n.span, c, Applicability::Suggestion);
                        } else if !names.is_empty() {
                            d = d.note(format!(
                                "parameters: {}",
                                names
                                    .iter()
                                    .map(|n| format!("`{n}`"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ));
                        }
                        self.err(d);
                        if let ArgIn::Ast(e) | ArgIn::Mut(e) = a.value {
                            self.expr(e, Want::Value(None));
                        }
                        ok = false;
                        continue;
                    }
                },
            };
            if idx >= f.params.len() {
                if ok {
                    let max = f.params.len();
                    self.err(
                        Diagnostic::new(
                            &E0404,
                            format!(
                                "`{}` takes at most {max} argument(s), but {n} were given",
                                f.name
                            ),
                        )
                        .at(a.span)
                        .label("one too many"),
                    );
                }
                if let ArgIn::Ast(e) | ArgIn::Mut(e) = a.value {
                    self.expr(e, Want::Value(None));
                }
                ok = false;
                continue;
            }
            if let Some(prev) = given[idx] {
                self.err(
                    Diagnostic::new(&E0416, format!("`{}` is given twice", f.params[idx].name))
                        .at(a.span)
                        .secondary(prev, "first given here"),
                );
                ok = false;
                continue;
            }
            given[idx] = Some(a.span);
            if outside_ctor {
                let t = owner.expect("ctor owner");
                let field = &self.ck.prog.ty(t).fields[idx];
                if !field.settable_from_outside(f.drop == self.scope.drop) {
                    let tn = self.ck.prog.ty(t).name.clone();
                    let fname = field.name.clone();
                    self.err(
                        Diagnostic::new(&E0411, format!("`{fname}` is private to {tn} and has a default, so only {tn}'s own methods can set it"))
                            .at(a.span)
                            .help("leave it out to get the default, or add a constructor method to the type"),
                    );
                    ok = false;
                }
            }
            let mut ty = self.ck.prog.subst(f.params[idx].ty, &map);
            let open =
                self.ck.prog.has_params(ty) && inferable.iter().any(|p| self.mentions(ty, *p));
            let is_mut_param = f.params[idx].mode == ast::Mode::Mut;
            let pname = f.params[idx].name.clone();
            // A proc whose parameter types are known but whose return type
            // is one the call infers: checked against those parameter
            // types, its return type inferred, as a `yield` block's is.
            let open_ret = open && self.open_proc_ret(ty, &inferable);
            let want = if open && !open_ret { None } else { Some(ty) };
            let is_c_call = matches!(self.ck.prog.func(fid).body, FuncBody::Extern(_));
            let mut_arg = matches!(a.value, ArgIn::Mut(_));
            let v = match a.value {
                ArgIn::Ast(e) if is_c_call && self.c_pointer_arg(e).is_some() => {
                    self.c_pointer_arg(e).expect("checked");
                    self.pointer_arg(e)
                }
                ArgIn::Ast(e) => {
                    let mut inner = e;
                    while let AK::Paren(x) = &inner.kind {
                        inner = x;
                    }
                    if let AK::Proc { .. } = inner.kind {
                        self.kept_hint = Some(KeptBy {
                            call: Some((self.call_display(fid), pname.clone())),
                            var: None,
                            block: false,
                        });
                        self.infer_proc_ret = open_ret;
                    } else if let AK::Ident(name) = &inner.kind
                        && let Some(id) = self.local(name)
                        && matches!(self.locals[id.0 as usize].ty, Ty::Proc(_))
                    {
                        // A proc put in a variable first: its messages name
                        // this call once the body is checked.
                        let call = self.call_display(fid);
                        self.proc_vars.push((id, call, pname.clone()));
                    }
                    let v = self.expr(e, Want::Value(want));
                    self.kept_hint = None;
                    self.infer_proc_ret = false;
                    if is_mut_param {
                        self.err(
                            Diagnostic::new(
                                &E0309,
                                format!(
                                    "`{pname}` is a `mut` parameter, so the call must say `mut`"
                                ),
                            )
                            .at(e.span)
                            .label("lent for writing")
                            .note("SPEC §2: changing an argument is visible at the call site")
                            .fix(
                                "add `mut`",
                                Span::at(e.span.file, e.span.start as usize),
                                "mut ",
                                Applicability::Auto,
                            ),
                        );
                    }
                    v
                }
                ArgIn::Mut(e) => {
                    let v = self.expr(e, Want::Value(want));
                    if !is_mut_param {
                        let kw = Span::new(
                            e.span.file,
                            (e.span.start as usize).saturating_sub(4),
                            e.span.start as usize,
                        );
                        self.err(
                            Diagnostic::new(&E0309, format!("`{pname}` isn't a `mut` parameter, so the argument can't be `mut`"))
                                .at(kw)
                                .fix("remove `mut`", kw, "", Applicability::Auto),
                        );
                    }
                    self.lent_mut(v, is_mut_param)
                }
                ArgIn::Typed(v) => v,
                ArgIn::Block(_) => unreachable!("the block was taken off the arguments"),
            };
            if open {
                self.unify(ty, v.ty, &mut map, &inferable);
                ty = self.ck.prog.subst(ty, &map);
            }
            let what = format!("argument `{}` of `{}`", f.params[idx].name, f.name);
            // Any pointer goes where C takes a `Void*`, as in C.
            let v = if is_c_call && self.ck.is_pointer(v.ty) && self.is_void_pointer(ty) {
                Expr { ty, ..v }
            } else {
                v
            };
            // A `mut` argument is changed in place, so it can't be converted
            // to a wider union: the change would go to a temporary.
            if is_mut_param
                && mut_arg
                && !open
                && v.ty != ty
                && v.ty != Ty::Error
                && ty != Ty::Error
                && self.ck.prog.is_union(ty)
            {
                let (want, got) = (self.name(ty), self.name(v.ty));
                self.err(
                    Diagnostic::new(
                        &E0403,
                        format!("expected {want} for `mut` {what}, found {got}"),
                    )
                    .at(v.span)
                    .help("a `mut` argument is changed in place, so its type must be the parameter's: declare the variable with that type, or pass a local of it and copy the result back"),
                );
                slots[idx] = Some(v);
                continue;
            }
            slots[idx] = Some(self.coerce(v, ty, &what));
        }
        if let Some((idx, b)) = block_param {
            let mut ty = self.ck.prog.subst(f.params[idx].ty, &map);
            let open_ret = self.open_proc_ret(ty, &inferable);
            let kept = KeptBy {
                call: Some((self.call_display(fid), f.params[idx].name.clone())),
                var: None,
                block: true,
            };
            match self.ck.prog.proc_parts(ty) {
                Some(want) if given[idx].is_none() => {
                    given[idx] = Some(b.span);
                    let v = self.block_proc(b, want, open_ret, kept);
                    if open_ret {
                        self.unify(ty, v.ty, &mut map, &inferable);
                        ty = self.ck.prog.subst(ty, &map);
                    }
                    let what = format!("the block for `{}` of `{}`", f.params[idx].name, f.name);
                    slots[idx] = Some(self.coerce(v, ty, &what));
                }
                _ => {
                    self.block_not_taken(b, Some(&f.name));
                    ok = false;
                }
            }
        }
        for (i, p) in f.params.iter().enumerate() {
            if given[i].is_none() && p.default.is_none() && ok {
                let what = if is_ctor { "field" } else { "argument" };
                self.err(
                    Diagnostic::new(
                        if is_ctor { &E0411 } else { &E0404 },
                        format!("missing {what} `{}` in the call to `{}`", p.name, f.name),
                    )
                    .at(span)
                    .label(format!("`{}` has no default", p.name)),
                );
                ok = false;
            }
        }
        // Pointers and C strings are read, written and made only in
        // `unsafe` (SPEC §12).
        let fdef = self.ck.prog.func(fid);
        let fowner = match fdef.owner {
            Owner::Instance(t) | Owner::Class(t) => Some(t),
            Owner::Free => None,
        };
        let pointer_op =
            fowner.is_some_and(|t| self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Pointer));
        let from_c = fowner
            .is_some_and(|t| self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::String))
            && fdef.name == "from_c";
        if (pointer_op || from_c) && self.unsafe_depth == 0 {
            self.err(
                Diagnostic::new(
                    &E0907,
                    format!("`{}` works on a raw pointer; it needs `unsafe`", name.text),
                )
                .at(span)
                .help("put the statement inside `unsafe do ... end` (SPEC §12)"),
            );
            ok = false;
        }
        if let FuncBody::Extern(e) = self.ck.prog.func(fid).body {
            let lib = owner.map_or(String::new(), |t| self.ck.prog.ty(t).name.clone());
            if self.unsafe_depth == 0 {
                self.err(
                    Diagnostic::new(
                        &E0902,
                        format!(
                            "`{lib}.{}` is a C function; calling it needs `unsafe`",
                            name.text
                        ),
                    )
                    .at(span)
                    .label("C call outside `unsafe`")
                    .help("put the statement that calls it inside `unsafe do ... end`"),
                );
                ok = false;
            }
            if self.ck.prog.externs[e].variadic {
                self.err(
                    Diagnostic::new(
                        &E0904,
                        format!("`{lib}.{}` takes a variable number of arguments, which can't be called yet", name.text),
                    )
                    .at(span)
                    .help("variadic C calls arrive with the wider C interop in M8"),
                );
                ok = false;
            }
        }
        self.infer_from_constraints(&mut map, &inferable);
        let block_arg = self.call_block(fid, name, block, &mut map, &inferable, span, &mut ok);
        let ret = self.ck.ensure_ret(fid, name.span);
        let ret = self.ck.prog.subst(ret, &map);
        // Every inferable parameter the signature needs must be known now,
        // and satisfy its constraints (reported here, at the call).
        let unknown: Vec<ParamId> = inferable
            .iter()
            .copied()
            .filter(|p| !map.contains_key(p))
            .collect();
        if ok && !unknown.is_empty() && self.mentions_any(ret, &unknown) {
            let names: Vec<String> = unknown
                .iter()
                .map(|p| format!("`{}`", self.ck.prog.params[p.0 as usize].name))
                .collect();
            self.err(
                Diagnostic::new(
                    &E0505,
                    format!(
                        "can't tell what {} is in this call to `{}`",
                        names.join(" and "),
                        f.name
                    ),
                )
                .at(span)
                .help("pass an argument that fixes it"),
            );
            ok = false;
        }
        let known: Vec<ParamId> = inferable
            .iter()
            .copied()
            .filter(|p| map.contains_key(p))
            .collect();
        let vals: Vec<Ty> = known.iter().map(|p| map[p]).collect();
        if ok && !known.is_empty() {
            self.ck
                .check_constraints(&known, &vals, span, &format!("this call to `{}`", f.name));
        }
        // What the method requires of its owner's parameters, as the
        // receiver fixes them.
        if ok && let Some(reqs) = self.ck.prog.requires.get(&fid).cloned() {
            for (o, r) in reqs {
                let Some(&arg) = map.get(&o) else { continue };
                let cs = self.ck.prog.params[r.0 as usize].constraints.clone();
                for c in cs {
                    let c = self.ck.prog.subst(c, &map);
                    if !self.ck.satisfies(arg, c) {
                        let (an, cn) = (self.name(arg), self.name(c));
                        let pn = self.ck.prog.params[o.0 as usize].name.clone();
                        self.err(
                            Diagnostic::new(
                                &E0506,
                                format!(
                                    "`{}` needs {pn} to include {cn}, and {an} doesn't",
                                    f.name
                                ),
                            )
                            .at(name.span)
                            .help(format!("`{}` is only for elements that are {cn}", f.name)),
                        );
                        ok = false;
                    }
                }
            }
        }
        // `Atomic.new(x)`: what an atomic can hold, as when it's written out.
        if ok
            && let Owner::Class(t) = f.owner
            && self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Atomic)
            && let Some(v) = vals.first()
            && !self.ck.prog.has_params(*v)
            && !matches!(
                self.ck.prog.prim_of(*v),
                Some(Prim::Int32 | Prim::Int64 | Prim::Bool)
            )
        {
            let vn = self.name(*v);
            self.err(
                Diagnostic::new(
                    &E0506,
                    format!("`Atomic` holds an Int32, Int64 or Bool, not {vn}"),
                )
                .at(span)
                .help("share other values with `Shared(T)`"),
            );
        }
        let targs: Vec<Ty> = self
            .ck
            .prog
            .generic_params(fid)
            .into_iter()
            .map(|p| map.get(&p).copied().unwrap_or(Ty::Param(p)))
            .collect();
        if !ok {
            return ex(ExprKind::Error, ret, span);
        }
        // A method that may change its receiver ends what flow typing knew
        // about it and its fields.
        if let Some(r) = &recv
            && (changes_self(&name.text)
                || matches!(self.ck.prog.func(fid).body, FuncBody::Setter(_)))
        {
            let r = r.clone();
            self.invalidate_inside(&r);
        }
        let getter = matches!(self.ck.prog.func(fid).body, FuncBody::Getter(_));
        // A doc test's check of a value whose type has `inspect` compares
        // that (`rain test`'s generated `rain_doc_expect_inspect`).
        let (fid, targs) = match self.doc_expect_inspect(fid, &mut slots) {
            Some(g) => (g, Vec::new()),
            None => (fid, targs),
        };
        let call = ex(
            ExprKind::Call {
                func: fid,
                recv: recv.map(Box::new),
                args: slots,
                targs,
                block: block_arg,
            },
            ret,
            span,
        );
        if getter { self.narrowed(call) } else { call }
    }

    /// The call as messages name it: `Http::Server.new`, `Router#get`,
    /// `serve`.
    fn call_display(&mut self, fid: FuncId) -> String {
        let f = self.ck.prog.func(fid);
        let (owner, name) = (f.owner, f.name.clone());
        let d = self.scope.drop;
        match owner {
            Owner::Class(t) => format!("{}.{name}", self.ck.prog.qualified_name(t, d)),
            Owner::Instance(t) => format!("{}#{name}", self.ck.prog.qualified_name(t, d)),
            Owner::Free => name,
        }
    }

    /// Which parameter of `fid` a block given with `args` fills (SPEC §8):
    /// the one proc (or nilable proc) parameter the arguments leave
    /// unfilled; with several, the one without a default; with none
    /// without a default, the only one with one. A method that yields
    /// takes the block for its `yield`, unless a proc parameter it needs
    /// is missing too (ambiguous). When the positional arguments fill
    /// every proc parameter, the block may still take the one proc
    /// parameter no argument names, and the positional arguments go
    /// around it: `at_first(5) { |n| ... }` for
    /// `def at_first(f : Int64 -> String, n : Int64)`.
    fn block_target(
        &mut self,
        fid: FuncId,
        args: &[CallArg<'_>],
        outside_ctor: bool,
        same_drop: bool,
        yielding: bool,
        b: &ast::Block,
    ) -> BlockTarget {
        let f = self.ck.prog.func(fid).clone();
        let positional = args.iter().filter(|a| a.name.is_none()).count();
        let named: Vec<bool> = f
            .params
            .iter()
            .map(|p| {
                args.iter()
                    .any(|a| a.name.is_some_and(|n| n.text == p.name))
            })
            .collect();
        // Parameters after a splat are only ever named.
        let reach = match self.ck.prog.splats.get(&fid) {
            Some(&s) => positional.min(s),
            None => positional,
        };
        let (required, optional) =
            self.ck
                .prog
                .block_candidates(fid, &|i| named[i] || i < reach, outside_ctor, same_drop);
        let ambiguous: Vec<usize> = match (yielding, required.len(), optional.len()) {
            (true, 0, _) => return BlockTarget::Yield,
            (true, _, _) => required.clone(),
            (false, 1, _) => return BlockTarget::Param(required[0]),
            (false, 0, 1) => return BlockTarget::Param(optional[0]),
            (false, 0, 0) => {
                // The positional arguments went to every proc parameter:
                // the one no argument names, if there is one, and if the
                // rest still fit around it.
                let (r2, o2) =
                    self.ck
                        .prog
                        .block_candidates(fid, &|i| named[i], outside_ctor, same_drop);
                let unnamed = named.iter().filter(|n| !**n).count();
                let splat = self.ck.prog.splats.contains_key(&fid);
                match (&r2[..], &o2[..]) {
                    ([i], _) | ([], [i]) if splat || positional < unnamed => {
                        return BlockTarget::Param(*i);
                    }
                    _ => {
                        let (r3, o3) =
                            self.ck
                                .prog
                                .block_candidates(fid, &|_| false, outside_ctor, same_drop);
                        if r3.is_empty() && o3.is_empty() {
                            // No proc parameter for it: the call reports
                            // that the method doesn't take a block.
                            return BlockTarget::Yield;
                        }
                        let call = self.call_display(fid);
                        let list = r3
                            .iter()
                            .chain(&o3)
                            .map(|&i| format!("`{}`", f.params[i].name))
                            .collect::<Vec<_>>()
                            .join(", ");
                        self.err(
                            Diagnostic::new(
                                &E0404,
                                format!("`{call}` doesn't take a block here: the arguments already give its proc ({list})"),
                            )
                            .at(b.span)
                            .help("pass the proc either as an argument or as the block, not both"),
                        );
                        return BlockTarget::Ambiguous;
                    }
                }
            }
            (false, 0, _) => optional.clone(),
            (false, _, _) => required.clone(),
        };
        let call = self.call_display(fid);
        let list = ambiguous
            .iter()
            .map(|&i| format!("`{}`", f.params[i].name))
            .collect::<Vec<_>>()
            .join(", ");
        let msg = if yielding {
            format!(
                "`{call}` both yields to a block and takes a proc ({list}): it's unclear which this block is"
            )
        } else {
            format!("`{call}` takes more than one proc ({list}): it's unclear which this block is")
        };
        self.err(Diagnostic::new(&E0404, msg).at(b.span).help(format!(
            "pass the proc as a named argument instead: `{}: ->(...) {{ ... }}`",
            f.params[ambiguous[0]].name
        )));
        BlockTarget::Ambiguous
    }

    /// Checks the block given to a call of `fid` against the block it yields
    /// to: its parameters get the yielded types, and its value must match
    /// what the block returns (inferring a generic return such as `map`'s
    /// `U`). The body may run any number of times, like a loop's.
    #[allow(clippy::too_many_arguments)]
    fn call_block(
        &mut self,
        fid: FuncId,
        name: &ast::Name,
        block: Option<&ast::Block>,
        map: &mut BTreeMap<ParamId, Ty>,
        inferable: &[ParamId],
        span: Span,
        ok: &mut bool,
    ) -> Option<Box<BlockArg>> {
        let mut sig = self.ck.prog.func(fid).block.clone();
        if sig.is_none() && block.is_some() && self.ck.infer_block.contains(&fid) {
            self.ck.ensure_body(fid);
            sig = self.ck.prog.func(fid).block.clone();
        }
        let fname = self.ck.prog.func(fid).name.clone();
        match (sig, block) {
            (None, None) => None,
            (None, Some(b)) => {
                self.block_not_taken(b, Some(&fname));
                *ok = false;
                None
            }
            (Some(_), None) => {
                self.err(
                    Diagnostic::new(&E0404, format!("`{fname}` needs a block"))
                        .at(span)
                        .help(format!(
                            "pass one: `{}(...) do |x| ... end` or `{} {{ |x| ... }}`",
                            name.text, name.text
                        )),
                );
                *ok = false;
                None
            }
            (Some(sig), Some(b)) => {
                let nil = self.prim(Prim::Nil);
                let ptys: Vec<Ty> = sig
                    .params
                    .iter()
                    .map(|t| self.ck.prog.subst(*t, map))
                    .collect();
                if b.params.len() > ptys.len() {
                    self.err(
                        Diagnostic::new(
                            &E0404,
                            format!(
                                "`{fname}`'s block takes {} parameter{}, but this one has {}",
                                ptys.len(),
                                if ptys.len() == 1 { "" } else { "s" },
                                b.params.len()
                            ),
                        )
                        .at(b.span),
                    );
                    *ok = false;
                }
                let saved = self.names.len();
                let ids: Vec<LocalId> = b
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let t = ptys.get(i).copied().unwrap_or(Ty::Error);
                        self.declare(&p.name.text, t, p.name.span)
                    })
                    .collect();
                let what = format!("`{fname}`");
                let uses: Vec<BlockUse> = b
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        // One too many is reported above.
                        let taken = sig.muts.get(i).copied().unwrap_or(p.mutable);
                        self.block_use(p, taken, &what)
                    })
                    .collect();
                let bret = self.ck.prog.subst(sig.ret, map);
                let ignored = sig.ret == nil;
                let open = self.mentions_any(bret, inferable);
                let r = self.ck.ensure_ret(fid, name.span);
                let call_ret = self.ck.prog.subst(r, map);
                let call_ret = if self.mentions_any(call_ret, inferable) {
                    Ty::Error
                } else {
                    call_ret
                };
                let stmts: Vec<&ast::Expr> = b.body.iter().collect();
                let assigned = self.assigned_locals(&stmts);
                self.forget_for_loop(&assigned);
                let before = self.narrow.clone();
                self.jumps.push(Jump::Block {
                    block: (!ignored && !open).then_some(bret),
                    call: call_ret,
                });
                let body = if ignored {
                    self.block(&b.body, Want::Discard, b.span)
                } else if open {
                    let v = self.block(&b.body, Want::Value(None), b.span);
                    self.unify(bret, v.ty, map, inferable);
                    let t = self.ck.prog.subst(bret, map);
                    self.coerce(v, t, "the block's value")
                } else {
                    let v = self.block(&b.body, Want::Value(Some(bret)), b.span);
                    self.coerce(v, bret, "the block's value")
                };
                self.jumps.pop();
                self.narrow = before;
                self.forget_for_loop(&assigned);
                self.names.truncate(saved);
                Some(Box::new(BlockArg {
                    params: ids,
                    uses,
                    body,
                    span: b.span,
                }))
            }
        }
    }

    /// `yield args`: runs the block of the method being defined. A private
    /// method without a declared block type gets it from its first
    /// `yield`, with the block's value ignored.
    fn yield_expr(&mut self, args: &[ast::Arg], span: Span) -> Expr {
        let nil = self.prim(Prim::Nil);
        let Some(fid) = self.func else {
            self.err(
                Diagnostic::new(&E0418, "`yield` is only for methods that take a block").at(span),
            );
            return Self::error(span);
        };
        let mut values = Vec::new();
        let sig = self.ck.prog.func(fid).block.clone();
        let exprs: Vec<(&ast::Expr, bool)> = args
            .iter()
            .filter_map(|a| match a {
                ast::Arg::Pos(e) => Some((e, false)),
                ast::Arg::Mut(e) => Some((e, true)),
                _ => None,
            })
            .collect();
        if exprs.len() != args.len() {
            self.err(Diagnostic::new(&E0404, "`yield` takes plain values").at(span));
            return Self::error(span);
        }
        match sig {
            Some(sig) => {
                if exprs.len() != sig.params.len() {
                    let fname = self.ck.prog.func(fid).name.clone();
                    self.err(
                        Diagnostic::new(
                            &E0404,
                            format!(
                                "`{fname}`'s block takes {} value{}, but this `yield` passes {}",
                                sig.params.len(),
                                if sig.params.len() == 1 { "" } else { "s" },
                                exprs.len()
                            ),
                        )
                        .at(span),
                    );
                    return Self::error(span);
                }
                for ((e, given), (t, taken)) in exprs.iter().zip(sig.params.iter().zip(&sig.muts)) {
                    let v = if *given || *taken {
                        self.block_value(e, *given, Some(*t), *taken, "the block")
                    } else {
                        self.value(e, Some(*t))
                    };
                    values.push(v);
                }
                ex(ExprKind::Yield(values, sig.muts), sig.ret, span)
            }
            None if self.ck.infer_block.contains(&fid) => {
                let muts: Vec<bool> = exprs.iter().map(|(_, m)| *m).collect();
                for (e, m) in exprs {
                    values.push(self.block_value(e, m, None, m, "the block"));
                }
                let params = values.iter().map(|v| v.ty).collect();
                self.ck.prog.funcs[fid.0 as usize].block = Some(BlockSig {
                    params,
                    muts: muts.clone(),
                    ret: nil,
                });
                ex(ExprKind::Yield(values, muts), nil, span)
            }
            None => {
                let fname = self.ck.prog.func(fid).name.clone();
                self.err(
                    Diagnostic::new(&E0418, format!("`{fname}` yields but takes no block"))
                        .at(span)
                        .help(format!("declare its block: `def {fname}(& : T -> Nil)`")),
                );
                Self::error(span)
            }
        }
    }

    /// For a call to `fid`: the generic parameters already fixed (by the
    /// receiver's type, or `Type(Args).method`) and those to infer from the
    /// arguments.
    fn generic_binding(
        &mut self,
        fid: FuncId,
        recv_ty: Option<Ty>,
        class_args: Option<Vec<Ty>>,
    ) -> (BTreeMap<ParamId, Ty>, Vec<ParamId>) {
        let f = self.ck.prog.func(fid).clone();
        let mut map = BTreeMap::new();
        let mut inferable = Vec::new();
        if let Owner::Instance(t) | Owner::Class(t) = f.owner {
            let td = self.ck.prog.ty(t).clone();
            if let Some(s) = td.self_param {
                // An interface's method on a value of a type that includes
                // it: `Self` is that type, the interface's parameters come
                // from the include.
                if let Some(rt) = recv_ty {
                    map.insert(s, rt);
                    let ifaces = self.ck.interfaces_of(rt);
                    if let Some((_, args)) = ifaces
                        .into_iter()
                        .filter_map(|i| self.ck.prog.head(i))
                        .find(|(m, _)| *m == t)
                    {
                        map.extend(td.params.iter().copied().zip(args));
                    }
                } else {
                    inferable.extend(td.params.iter().copied());
                }
            } else {
                match (recv_ty.and_then(|r| self.ck.prog.head(r)), class_args) {
                    (Some((_, args)), _) if !args.is_empty() => {
                        map.extend(td.params.iter().copied().zip(args));
                    }
                    (_, Some(args)) => map.extend(td.params.iter().copied().zip(args)),
                    _ => inferable.extend(td.params.iter().copied()),
                }
            }
        }
        inferable.extend(f.type_params.iter().copied());
        (map, inferable)
    }

    /// Matches a parameter type against an argument's type, recording what
    /// each inferable generic parameter must be.
    fn unify(&mut self, pat: Ty, act: Ty, map: &mut BTreeMap<ParamId, Ty>, inferable: &[ParamId]) {
        match pat {
            Ty::Param(p) if inferable.contains(&p) => {
                if !map.contains_key(&p) && !matches!(act, Ty::Error | Ty::Never) {
                    map.insert(p, act);
                }
            }
            Ty::App(_) => {
                if let (Some((t1, a1)), Some((t2, a2))) =
                    (self.ck.prog.head(pat), self.ck.prog.head(act))
                    && t1 == t2
                {
                    for (x, y) in a1.into_iter().zip(a2) {
                        self.unify(x, y, map, inferable);
                    }
                }
            }
            Ty::Proc(p) => {
                // `T -> U` against `Int64 -> String`: parameters, then the
                // return type.
                if let Some(a) = self.ck.prog.proc_parts(act)
                    && let Ty::Proc(_) = act
                {
                    let p = self.ck.prog.procs[p.0 as usize].clone();
                    if p.params.len() == a.params.len() {
                        for (x, y) in p.types().zip(a.types()) {
                            self.unify(*x, *y, map, inferable);
                        }
                    }
                }
            }
            Ty::Union(_) => {
                // `T?` against `Int64?` or `Int64`: match the members that
                // aren't parameters, then the rest.
                let pm = self.ck.prog.union_members(pat);
                let am = self.ck.prog.union_members(act);
                let fixed: Vec<Ty> = pm
                    .iter()
                    .copied()
                    .filter(|m| !self.ck.prog.has_params(*m))
                    .collect();
                let rest_a: Vec<Ty> = am.into_iter().filter(|m| !fixed.contains(m)).collect();
                let rest_p: Vec<Ty> = pm
                    .into_iter()
                    .filter(|m| self.ck.prog.has_params(*m))
                    .collect();
                if rest_p.len() == 1 && !rest_a.is_empty() {
                    let a = self.ck.prog.union_of(rest_a);
                    self.unify(rest_p[0], a, map, inferable);
                }
            }
            _ => {}
        }
    }

    fn mentions(&self, ty: Ty, p: ParamId) -> bool {
        match ty {
            Ty::Param(q) => q == p,
            Ty::App(a) => self.ck.prog.apps[a.0 as usize]
                .1
                .iter()
                .any(|x| self.mentions(*x, p)),
            Ty::Union(u) => self.ck.prog.unions[u.0 as usize]
                .iter()
                .any(|x| self.mentions(*x, p)),
            Ty::Proc(q) => {
                let t = &self.ck.prog.procs[q.0 as usize];
                t.types().any(|x| self.mentions(*x, p))
            }
            _ => false,
        }
    }

    /// Generic parameters a call can't fix from its arguments, fixed by
    /// another parameter's constraint instead: in `def zip(own other : I)
    /// forall I : Iterator(U), U`, an `ArrayIterator(String)` for `I`
    /// includes `Iterator(String)`, so `U` is a `String`.
    fn infer_from_constraints(&mut self, map: &mut BTreeMap<ParamId, Ty>, inferable: &[ParamId]) {
        loop {
            let before = map.len();
            for &p in inferable {
                let Some(&actual) = map.get(&p) else { continue };
                let Some((t, args)) = self.ck.prog.head(actual) else {
                    continue;
                };
                let cs = self.ck.prog.params[p.0 as usize].constraints.clone();
                for c in cs {
                    if !inferable
                        .iter()
                        .any(|q| !map.contains_key(q) && self.mentions(c, *q))
                    {
                        continue;
                    }
                    let Some((ch, _)) = self.ck.prog.head(c) else {
                        continue;
                    };
                    let td = self.ck.prog.ty(t);
                    let env: BTreeMap<ParamId, Ty> = td
                        .params
                        .iter()
                        .copied()
                        .zip(args.iter().copied())
                        .collect();
                    let incs = td.includes.clone();
                    for inc in incs {
                        if self.ck.prog.head(inc).is_some_and(|(h, _)| h == ch) {
                            let inc = self.ck.prog.subst(inc, &env);
                            self.unify(c, inc, map, inferable);
                        }
                    }
                }
            }
            if map.len() == before {
                break;
            }
        }
    }

    /// Whether `ty` is a proc type (or a nilable one) whose parameter types
    /// the call already knows and whose return type mentions a generic
    /// parameter it still infers: a block or `->` given for it has its
    /// return type inferred, and fixes that parameter.
    fn open_proc_ret(&self, ty: Ty, inferable: &[ParamId]) -> bool {
        let Some(t) = self.ck.prog.proc_parts(ty) else {
            return false;
        };
        !t.params.iter().any(|x| self.mentions_any(*x, inferable))
            && self.mentions_any(t.ret, inferable)
    }

    fn mentions_any(&self, ty: Ty, ps: &[ParamId]) -> bool {
        ps.iter().any(|p| self.mentions(ty, *p))
    }

    /// [`Checker::methods_of`].
    fn methods_of(&mut self, ty: Ty, name: &str) -> Vec<FuncId> {
        self.ck.methods_of(ty, name)
    }

    /// The place `v` names, lent `mut` (an argument, a value `yield`
    /// passes), which must be a place if `check`.
    fn lent_mut(&mut self, v: Expr, check: bool) -> Expr {
        if check && !self.is_place(&v) && v.ty != Ty::Error {
            self.err(
                Diagnostic::new(&E0309, "a `mut` argument must be a variable or field")
                    .at(v.span)
                    .help("assign the value to a local first, then pass `mut` that local"),
            );
        }
        // Lent for writing: what flow typing knew about it is gone.
        self.invalidate(&v);
        // The place itself, at its declared type, not a narrowed
        // view of it: converting the view to the parameter's
        // type made a temporary, so the callee's change was lost
        // (`if x` on an `Int64?`, then `clear(mut x)`).
        let mut v = v;
        loop {
            let u = self.unview(v.clone());
            if u.ty == v.ty {
                break;
            }
            v = u;
        }
        v
    }

    /// A value given to a block or a proc whose parameter there has type
    /// `ty` and is `mut` or not, as `taken` says; `what` takes it.
    fn block_value(
        &mut self,
        e: &ast::Expr,
        given: bool,
        ty: Option<Ty>,
        taken: bool,
        what: &str,
    ) -> Expr {
        let v = self.expr(e, Want::Value(ty));
        let start = Span::at(e.span.file, e.span.start as usize);
        if taken && !given {
            self.err(
                Diagnostic::new(
                    &E0309,
                    format!("{what} takes this value `mut`, so it must be given with `mut`"),
                )
                .at(e.span)
                .label("lent for writing")
                .note("SPEC §2: changing an argument is visible at the call site")
                .fix("add `mut`", start, "mut ", Applicability::Auto),
            );
        } else if given && !taken {
            let kw = Span::new(
                e.span.file,
                (e.span.start as usize).saturating_sub(4),
                e.span.start as usize,
            );
            self.err(
                Diagnostic::new(
                    &E0309,
                    format!("{what} only reads this value, so it can't be given with `mut`"),
                )
                .at(kw)
                .fix("remove `mut`", kw, "", Applicability::Auto),
            );
        }
        if !given {
            return match ty {
                Some(t) => self.coerce(v, t, &format!("the value for {what}")),
                None => v,
            };
        }
        let v = self.lent_mut(v, true);
        // Changed in place, so it can't be converted: the change would go
        // to a temporary.
        if let Some(t) = ty
            && v.ty != t
            && v.ty != Ty::Error
            && t != Ty::Error
            && self.ck.prog.is_union(t)
        {
            let (want, got) = (self.name(t), self.name(v.ty));
            self.err(
                Diagnostic::new(
                    &E0403,
                    format!("expected {want} for the `mut` value for {what}, found {got}"),
                )
                .at(v.span)
                .help("a `mut` value is changed in place, so its type must be the parameter's: declare the variable with that type"),
            );
            return Self::error(e.span);
        }
        match ty {
            Some(t) => self.coerce(v, t, &format!("the value for {what}")),
            None => v,
        }
    }

    /// E0418 for `|mut x|` in a block whose parameter is never `mut`.
    fn no_mut(&mut self, p: &ast::BlockName, why: &str) {
        if p.mutable {
            let kw = Span::new(
                p.name.span.file,
                (p.name.span.start as usize).saturating_sub(4),
                p.name.span.start as usize,
            );
            self.err(
                Diagnostic::new(
                    &E0418,
                    format!("`{}` can't be `mut` here: {why}", p.name.text),
                )
                .at(kw)
                .fix("remove `mut`", kw, "", Applicability::Auto),
            );
        }
    }

    /// How parameter `p` of a block may use what it's lent, `mut` or not as
    /// `taken` says, in the block of `what`.
    fn block_use(&mut self, p: &ast::BlockName, taken: bool, what: &str) -> BlockUse {
        match (p.mutable, taken) {
            (true, true) => BlockUse::Mut,
            (false, true) => BlockUse::Offered,
            (false, false) => BlockUse::Read,
            (true, false) => {
                self.no_mut(p, &format!("{what} lends it for reading"));
                BlockUse::Read
            }
        }
    }

    /// Whether an expression names a place: a variable, `self`, a field,
    /// or a field reached through its generated accessor.
    fn is_place(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Local(_) | ExprKind::SelfRef => true,
            ExprKind::Field { recv, .. } => self.is_place(recv),
            ExprKind::Call {
                func,
                recv: Some(r),
                ..
            } => {
                let f = self.ck.prog.func(*func);
                let index = f.name == "[]"
                    && matches!(f.body, FuncBody::Intrinsic)
                    && matches!(f.owner, Owner::Instance(t)
                        if matches!(self.ck.prog.ty(t).kind,
                            TypeKind::Primitive(Prim::Array | Prim::StaticArray)));
                // The value inside a `Shared`, lent through the handle.
                let shared = matches!(f.name.as_str(), "borrow" | "borrow_mut")
                    && matches!(f.owner, Owner::Instance(t)
                        if self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Shared));
                shared || ((matches!(f.body, FuncBody::Getter(_)) || index) && self.is_place(r))
            }
            _ => false,
        }
    }

    fn constructor_hint(&self, t: TypeId) -> String {
        let ctors: Vec<String> = self
            .ck
            .prog
            .ty(t)
            .class_methods
            .iter()
            .filter(|(n, fs)| {
                *n != "new" && fs.iter().any(|f| self.ck.prog.func(*f).ret == Ty::Named(t))
            })
            .map(|(n, _)| format!("`{}.{n}`", self.ck.prog.ty(t).name))
            .collect();
        if ctors.is_empty() {
            "use one of the type's constructor methods".to_string()
        } else {
            format!("use {}", ctors.join(" or "))
        }
    }

    // ----- operators -----

    // ----- enums -----

    /// The variant of enum `t` called `name`, if `t` is an enum.
    fn variant_named(&self, t: TypeId, name: &str) -> Option<TypeId> {
        let td = self.ck.prog.ty(t);
        if td.kind != TypeKind::Enum {
            return None;
        }
        td.variants
            .iter()
            .copied()
            .find(|v| self.ck.prog.ty(*v).name.rsplit("::").next() == Some(name))
    }

    /// A value of variant `v`: its payload struct, built by its generated
    /// `new` from the arguments, as a value of the enum.
    fn variant_value(&mut self, v: TypeId, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let (e, _) = self.ck.prog.ty(v).variant_of.expect("a variant");
        let new = ast::Name {
            text: "new".into(),
            span,
        };
        let candidates = self
            .ck
            .prog
            .ty(v)
            .class_methods
            .get("new")
            .cloned()
            .unwrap_or_default();
        let payload = self.resolve_call(candidates, None, &new, args, span, Some(v), None);
        if payload.ty == Ty::Error {
            return payload;
        }
        ex(ExprKind::Convert(Box::new(payload)), Ty::Named(e), span)
    }

    /// `:debug` where an enum is expected: its payload-free variant `Debug`.
    fn symbol(&mut self, name: &str, want: Want, span: Span) -> Expr {
        let target = want.expected().and_then(|t| {
            self.ck
                .prog
                .union_members(t)
                .into_iter()
                .chain(std::iter::once(t))
                .find_map(|m| self.ck.prog.enum_of(m))
        });
        let Some(e) = target else {
            self.err(
                Diagnostic::new(
                    &E0417,
                    format!(
                        "`:{name}` can only stand for an enum member where an enum is expected"
                    ),
                )
                .at(span)
                .help("Rain has no symbols otherwise; use a string or an enum (SPEC §15)"),
            );
            return Self::error(span);
        };
        let camel: String = name
            .split('_')
            .map(|w| {
                let mut c = w.chars();
                c.next()
                    .map(|f| f.to_ascii_uppercase().to_string() + c.as_str())
                    .unwrap_or_default()
            })
            .collect();
        match self.variant_named(e, &camel) {
            Some(v) if self.ck.prog.ty(v).fields.is_empty() => {
                self.variant_value(v, Vec::new(), span)
            }
            _ => {
                let en = self.ck.prog.ty(e).name.clone();
                self.err(
                    Diagnostic::new(
                        &E0405,
                        format!("{en} has no member `{camel}` without a payload"),
                    )
                    .at(span),
                );
                Self::error(span)
            }
        }
    }

    /// `color == Color::Red`: whether an enum value is that payload-free
    /// variant.
    fn enum_compare(
        &mut self,
        recv: Expr,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        let b = self.prim(Prim::Bool);
        let ety = recv.ty;
        let arg = args.into_iter().next().expect("one");
        let a = match arg.value {
            ArgIn::Typed(v) => v,
            ArgIn::Ast(e) | ArgIn::Mut(e) => self.expr(e, Want::Value(Some(ety))),
            ArgIn::Block(bk) => {
                self.block_not_taken(bk, Some(&name.text));
                return Self::error(span);
            }
        };
        let variant = match &a.kind {
            ExprKind::Convert(inner) => match &inner.kind {
                ExprKind::Call { func, args, .. } if args.iter().all(Option::is_none) => {
                    match self.ck.prog.func(*func).body {
                        FuncBody::Constructor(v) => Some(v),
                        _ => None,
                    }
                }
                _ => None,
            },
            _ => None,
        };
        // Two values of an enum whose members carry no data: equal when
        // they hold the same member.
        let plain = self.ck.prog.enum_of(ety).is_some_and(|e| {
            self.ck
                .prog
                .ty(e)
                .variants
                .iter()
                .all(|v| self.ck.prog.ty(*v).fields.is_empty())
        });
        if variant.is_none() && plain && a.ty == ety {
            let n = self.ck.prog.union_members(ety).len();
            let (ra, rb) = (recv.span, a.span);
            let ta = self.temp(ety, ra);
            let tb = self.temp(ety, rb);
            let set_a = ex(ExprKind::Assign(ta, Box::new(recv)), ety, ra);
            let set_b = ex(ExprKind::Assign(tb, Box::new(a)), ety, rb);
            let mut test: Option<Expr> = None;
            for i in 0..n {
                let is = |id: LocalId, sp: Span| {
                    ex(
                        ExprKind::IsMember {
                            value: Box::new(ex(ExprKind::Local(id), ety, sp)),
                            members: vec![i],
                        },
                        b,
                        sp,
                    )
                };
                let both = ex(
                    ExprKind::And(Box::new(is(ta, ra)), Box::new(is(tb, rb))),
                    b,
                    span,
                );
                test = Some(match test {
                    None => both,
                    Some(t) => ex(ExprKind::Or(Box::new(t), Box::new(both)), b, span),
                });
            }
            let mut test = test.unwrap_or_else(|| ex(ExprKind::Bool(true), b, span));
            if name.text == "!=" {
                test = ex(ExprKind::Not(Box::new(test)), b, span);
            }
            return ex(ExprKind::Block(vec![set_a, set_b, test]), b, span);
        }
        let Some(v) = variant.filter(|v| self.ck.prog.ty(*v).fields.is_empty()) else {
            let en = self.name(ety);
            self.err(
                Diagnostic::new(
                    &E0503,
                    format!("compare a {en} with one of its members, like `x == {en}::Member`"),
                )
                .at(span)
                .help("for members with a payload, use `case ... in`"),
            );
            return Self::error(span);
        };
        let idx = self.ck.prog.ty(v).variant_of.expect("variant").1;
        let mut test = ex(
            ExprKind::IsMember {
                value: Box::new(recv),
                members: vec![idx],
            },
            b,
            span,
        );
        if name.text == "!=" {
            test = ex(ExprKind::Not(Box::new(test)), b, span);
        }
        test
    }

    // ----- arrays -----

    /// `[a, b]`, `[] of T`, or `[]` where the expected type says what it
    /// holds (SPEC §3: empty collections are inferred from the signature).
    /// `/source/flags`: the drop's hidden constant for it, compiled the
    /// first time it's read; lent, or copied with `Regex#clone` where it's
    /// kept (SPEC §15). The constant's own value, and a literal without one
    /// (from a template), compile where they're evaluated.
    fn regex_lit(&mut self, source: &str, flags: &str, span: Span) -> Expr {
        let key = (self.scope.drop, source.to_string(), flags.to_string());
        if let Some(&c) = self.ck.regex_consts.get(&key)
            && self.ck.const_state[c.0 as usize] != RetState::InProgress
        {
            let ty = self.ck.ensure_const(c);
            if ty == Ty::Error {
                return Self::error(span);
            }
            self.ck.keep_by_clone(c);
            return ex(ExprKind::Const(c), ty, span);
        }
        self.regex_compile(source, flags, span)
    }

    /// `::Regex.compile(source, ignore_case: ..., ...)`.
    fn regex_compile(&mut self, source: &str, flags: &str, span: Span) -> Expr {
        let Some(regex) = self.ck.core_type_named("Regex") else {
            return Self::error(span);
        };
        let string = self.prim(Prim::String);
        let src = ex(ExprKind::Str(source.to_string()), string, span);
        let b = self.prim(Prim::Bool);
        let names = [
            ast::Name {
                text: "ignore_case".into(),
                span,
            },
            ast::Name {
                text: "multiline".into(),
                span,
            },
            ast::Name {
                text: "extended".into(),
                span,
            },
        ];
        let mut args = vec![CallArg {
            name: None,
            value: ArgIn::Typed(src),
            span,
        }];
        for (n, letter) in names.iter().zip(['i', 'm', 'x']) {
            args.push(CallArg {
                name: Some(n),
                value: ArgIn::Typed(ex(ExprKind::Bool(flags.contains(letter)), b, span)),
                span,
            });
        }
        let new = ast::Name {
            text: "compile".into(),
            span,
        };
        self.class_call(regex, &new, args, span)
    }

    /// `{a, b}`: a `Tuple2` (std/core/tuple.rn). Each value takes the type
    /// expected of it when a tuple type is expected, and the literal widens
    /// element by element to that type when every value fits its element as
    /// a value fits an optional or a union (`{name, nil}` where
    /// `{String?, String?}` is expected; SPEC §15, Q22a).
    fn tuple_lit(&mut self, elems: &[ast::Expr], want: Want, span: Span) -> Expr {
        let n = elems.len();
        let expected: Vec<Option<Ty>> = match want.expected() {
            Some(t) if self.ck.tuple_arity(t) == Some(n) => self
                .ck
                .prog
                .head(t)
                .map(|h| h.1.into_iter().map(Some).collect())
                .unwrap_or_default(),
            _ => vec![None; n],
        };
        let mut vals: Vec<Expr> = elems
            .iter()
            .zip(expected.iter())
            .map(|(e, t)| self.expr(e, Want::Value(*t)))
            .collect();
        let mut class_args = None;
        let targets: Option<Vec<Ty>> = expected.iter().copied().collect();
        if let Some(ts) = targets
            && ts.len() == n
            && vals.iter().zip(&ts).any(|(v, t)| v.ty != *t)
            && vals.iter().zip(&ts).all(|(v, t)| self.widens_to(v.ty, *t))
        {
            vals = vals
                .into_iter()
                .zip(&ts)
                .map(|(v, t)| self.coerce(v, *t, "this tuple value"))
                .collect();
            class_args = Some(ts);
        }
        let Some(id) = self.ck.core_type_named(&format!("Tuple{n}")) else {
            self.err(
                Diagnostic::new(&E0402, format!("a tuple holds 2 to 8 values, not {n}"))
                    .at(span)
                    .help("use a struct"),
            );
            return Self::error(span);
        };
        let args = vals
            .into_iter()
            .map(|v| CallArg {
                name: None,
                span: v.span,
                value: ArgIn::Typed(v),
            })
            .collect();
        let new = ast::Name {
            text: "new".into(),
            span,
        };
        self.class_call_with(id, class_args, &new, args, span)
    }

    /// Whether a tuple literal's value of type `got` widens to the element
    /// type `want`: the same type, or a member of a union (not an abstract
    /// class) that holds it, as `coerce` converts a single value.
    fn widens_to(&self, got: Ty, want: Ty) -> bool {
        got == want
            || (self.ck.prog.is_union(want)
                && !self.ck.prog.is_abstract_class(want)
                && self.ck.prog.is_subtype(got, want))
    }

    /// `a..b`, `a...b`: `::Range.new(a, b, exclusive: ...)`. An integer
    /// literal end takes the other end's type. An open start is 0 and an
    /// open end -1, which only mean something as indices (`s[2..]` is
    /// `s[2..-1]`).
    fn range_lit(
        &mut self,
        from: Option<&ast::Expr>,
        to: Option<&ast::Expr>,
        exclusive: bool,
        want: Want,
        span: Span,
    ) -> Expr {
        let _ = want;
        let int = |text: &str| ast::Expr {
            kind: AK::Int(text.into()),
            span,
        };
        let from = from.cloned().unwrap_or_else(|| int("0"));
        let to = to.cloned().unwrap_or_else(|| ast::Expr {
            kind: AK::Unary {
                op: ast::UnOp::Neg,
                expr: Box::new(int("1")),
            },
            span,
        });
        let literal = |e: &ast::Expr| {
            matches!(&e.kind, AK::Int(_))
                || matches!(&e.kind, AK::Unary { op: ast::UnOp::Neg, expr } if matches!(expr.kind, AK::Int(_)))
        };
        let (a, b) = if literal(&from) && !literal(&to) {
            let b = self.expr(&to, Want::Value(None));
            let a = self.expr(&from, Want::Value(Some(b.ty)));
            (a, b)
        } else {
            let a = self.expr(&from, Want::Value(None));
            let b = self.expr(&to, Want::Value(Some(a.ty)));
            (a, b)
        };
        let Some(range) = self.ck.core_type_named("Range") else {
            return Self::error(span);
        };
        let name = |text: &str| ast::Name {
            text: text.into(),
            span,
        };
        let excl = ast::Expr {
            kind: AK::Bool(exclusive),
            span,
        };
        let excl_name = name("exclusive");
        let args = vec![
            CallArg {
                name: None,
                value: ArgIn::Typed(a),
                span,
            },
            CallArg {
                name: None,
                value: ArgIn::Typed(b),
                span,
            },
            CallArg {
                name: Some(&excl_name),
                value: ArgIn::Ast(&excl),
                span,
            },
        ];
        self.class_call(range, &name("new"), args, span)
    }

    fn array_lit(
        &mut self,
        elems: &[ast::Expr],
        of: Option<&ast::Type>,
        want: Want,
        span: Span,
    ) -> Expr {
        let mut elem = match of {
            Some(t) => Some(self.ck.resolve_ty(t, self.scope)),
            None => want.expected().and_then(|t| self.ck.prog.array_elem(t)),
        };
        let mut values = Vec::new();
        for e in elems {
            let v = self.expr(e, Want::Value(elem));
            let v = match elem {
                Some(t) => self.coerce(v, t, "this element (an array holds one type)"),
                None => {
                    if !matches!(v.ty, Ty::Error | Ty::Never) {
                        elem = Some(v.ty);
                    }
                    v
                }
            };
            values.push(v);
        }
        let Some(t) = elem else {
            if elems.is_empty() {
                self.err(
                    Diagnostic::new(&E0505, "can't tell what this empty array holds")
                        .at(span)
                        .help("write `[] of Type`, or use it where its type is known"),
                );
            }
            return Self::error(span);
        };
        let ty = self.ck.prog.array_of(t);
        ex(ExprKind::ArrayLit(values), ty, span)
    }

    /// Whether `recv` is the path `StaticArray`, the core type: the head
    /// of a literal `StaticArray[1, 2]`.
    fn is_static_array_path(&mut self, recv: &ast::Expr) -> bool {
        let AK::Path(p) = &recv.kind else {
            return false;
        };
        if p.names.len() != 1 || p.names[0].text != "StaticArray" {
            return false;
        }
        matches!(self.ck.resolve_path_value(p, self.scope),
            Some(Item::Type(t)) if self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::StaticArray))
    }

    /// `StaticArray[1, 2, 3]` (SPEC §4): its elements' type from the type
    /// expected here, else from the first element, as an array literal's.
    fn static_array_lit(&mut self, args: &[ast::Arg], want: Want, span: Span) -> Expr {
        let mut elem = want
            .expected()
            .and_then(|t| self.ck.prog.static_array_parts(t))
            .map(|(e, _)| e);
        let mut values = Vec::new();
        for a in args {
            let ast::Arg::Pos(e) = a else {
                self.err(
                    Diagnostic::new(&E0402, "a `StaticArray` literal takes values only")
                        .at(span)
                        .help("write `StaticArray[1, 2, 3]`"),
                );
                return Self::error(span);
            };
            let v = self.expr(e, Want::Value(elem));
            let v = match elem {
                Some(t) => self.coerce(v, t, "this element (a static array holds one type)"),
                None => {
                    if !matches!(v.ty, Ty::Error | Ty::Never) {
                        elem = Some(v.ty);
                    }
                    v
                }
            };
            values.push(v);
        }
        if values.is_empty() {
            self.err(
                Diagnostic::new(&E0505, "a `StaticArray` literal needs at least one value")
                    .at(span)
                    .help("for no values write `StaticArray(Int64, 0).new(0)`"),
            );
            return Self::error(span);
        }
        let Some(t) = elem else {
            return Self::error(span);
        };
        let sa = self.ck.prog.prims[&Prim::StaticArray];
        let ty = self.ck.prog.app(sa, vec![t, Ty::Int(values.len() as i64)]);
        ex(ExprKind::ArrayLit(values), ty, span)
    }

    /// `->(x : Int64) { ... }`: a proc that owns what it captures (SPEC §8).
    /// Its body is checked here, with its own return type and no access to
    /// the enclosing method's `self`, loops or block. A parameter without
    /// a type takes it from the proc type expected here, if one is (an
    /// argument, a typed variable, a field default, a return value, an
    /// array literal's element type).
    fn proc_lit(
        &mut self,
        params: &[ast::Param],
        ret: Option<&ast::Type>,
        body: &[ast::Expr],
        want: Want,
        span: Span,
    ) -> Expr {
        let kept = self.kept_hint.take();
        let infer_ret = std::mem::take(&mut self.infer_proc_ret);
        let expected = want.expected().and_then(|t| self.ck.prog.proc_parts(t));
        // What's expected of a parameter, `mut` or not, holds whether or not
        // its type is written.
        let offered = expected
            .as_ref()
            .filter(|t| t.params.len() == params.len())
            .map(|t| t.muts.clone());
        let mut from_expected = false;
        let mut arity_reported = false;
        let mut ps = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let ty = match &p.ty {
                Some(t) => self.ck.resolve_ty(t, self.scope),
                None => match &expected {
                    Some(t) if t.params.len() == params.len() => {
                        from_expected = true;
                        t.params[i]
                    }
                    Some(_) if arity_reported => Ty::Error,
                    Some(t) => {
                        arity_reported = true;
                        let eps = &t.params;
                        let pn = self.ck.prog.proc_name(eps, &t.muts, t.ret, None);
                        self.err(
                            Diagnostic::new(
                                &E0406,
                                format!(
                                    "proc parameter `{}` needs a type: this proc has {} parameter{}, but the `{pn}` expected here takes {}",
                                    p.name.text,
                                    params.len(),
                                    if params.len() == 1 { "" } else { "s" },
                                    eps.len()
                                ),
                            )
                            .at(p.name.span)
                            .help(format!("give it {} parameter{}, or write `{} : Type`", eps.len(), if eps.len() == 1 { "" } else { "s" }, p.name.text)),
                        );
                        Ty::Error
                    }
                    None => {
                        self.err(
                            Diagnostic::new(
                                &E0406,
                                format!("proc parameter `{}` needs a type", p.name.text),
                            )
                            .at(p.name.span)
                            .note("a parameter's type may be left out only where a proc type is expected: an argument, a typed variable, a field's default, a return value, or an array literal with `of`")
                            .help(format!("write `{} : Type` (SPEC §8)", p.name.text)),
                        );
                        Ty::Error
                    }
                },
            };
            if p.mode == ast::Mode::Own {
                self.err(
                    Diagnostic::new(&E0418, "a proc's parameters are lent, never `own`")
                        .at(p.span)
                        .help("remove `own`, or write `mut` if the proc changes it; what the proc must keep, it captures (SPEC §8)"),
                );
            }
            let mutable = p.mode == ast::Mode::Mut;
            let taken = offered.as_ref().map_or(mutable, |m| m[i]);
            let name = ast::BlockName {
                name: p.name.clone(),
                mutable,
            };
            let u = self.block_use(&name, taken, "the type expected here");
            if p.default.is_some() || p.splat {
                self.unsupported(
                    p.span,
                    "default and splat proc parameters",
                    "a later milestone",
                );
            }
            ps.push((p.name.text.clone(), p.name.span, ty, u));
        }
        // With its parameters' types taken from the expected proc type,
        // its value is checked against that type's return type.
        let declared = match ret {
            Some(t) => Some(self.ck.resolve_ty(t, self.scope)),
            None if from_expected && !infer_ret => expected.map(|e| e.ret),
            None => None,
        };
        self.proc_body(
            ps,
            declared,
            from_expected,
            body,
            kept,
            span,
            "the proc's return type",
        )
    }

    /// The block given to a call that doesn't `yield`, as the proc for its
    /// parameter in `kept`, of type
    /// `want`. Its parameters take their types from the proc type
    /// and its value is checked against the return type; it captures as a
    /// `->` proc does.
    /// With `open_ret`, the call infers the proc's return type from
    /// the block's value (`map(f : T -> U) forall U`).
    fn block_proc(&mut self, b: &ast::Block, want: ProcTy, open_ret: bool, kept: KeptBy) -> Expr {
        let eps = &want.params;
        if b.params.len() > eps.len() {
            self.err(
                Diagnostic::new(
                    &E0404,
                    format!(
                        "the block for `{}` of `{}` takes {} parameter{}, but this one has {}",
                        kept.call.as_ref().map_or("", |c| c.1.as_str()),
                        kept.keeper().unwrap_or(""),
                        eps.len(),
                        if eps.len() == 1 { "" } else { "s" },
                        b.params.len()
                    ),
                )
                .at(b.span),
            );
        }
        let mut ps = Vec::new();
        let what = kept
            .keeper()
            .map_or("the call".to_string(), |k| format!("`{k}`"));
        for (i, (t, taken)) in eps.iter().zip(&want.muts).enumerate() {
            match b.params.get(i) {
                Some(n) => {
                    let u = self.block_use(n, *taken, &what);
                    ps.push((n.name.text.clone(), n.name.span, *t, u));
                }
                // A parameter the block doesn't name: a local nothing can
                // refer to.
                None => {
                    let u = if *taken {
                        BlockUse::Offered
                    } else {
                        BlockUse::Read
                    };
                    ps.push((format!(" arg{i}"), b.span, *t, u));
                }
            }
        }
        for n in b.params.iter().skip(eps.len()) {
            ps.push((n.name.text.clone(), n.name.span, Ty::Error, BlockUse::Read));
        }
        self.proc_body(
            ps,
            (!open_ret).then_some(want.ret),
            true,
            &b.body,
            Some(kept),
            b.span,
            "the block's value",
        )
    }

    /// Checks a proc's body: its parameters (name, where, type), its
    /// declared return type if any. With `discard_nil`, a declared `Nil`
    /// return ignores the body's value, as a block's does.
    #[allow(clippy::too_many_arguments)]
    fn proc_body(
        &mut self,
        params: Vec<(String, Span, Ty, BlockUse)>,
        declared: Option<Ty>,
        discard_nil: bool,
        body: &[ast::Expr],
        kept: Option<KeptBy>,
        span: Span,
        what: &str,
    ) -> Expr {
        let base = self.locals.len() as u32;
        let saved_names = self.names.len();
        let mut ids = Vec::new();
        let mut tys = Vec::new();
        for (name, at, ty, u) in params {
            ids.push((self.declare(&name, ty, at), u));
            tys.push(ty);
        }
        // The body runs later, elsewhere: nothing narrowed, no loops or
        // block to leave, its own `return`.
        let narrow = std::mem::take(&mut self.narrow);
        let jumps = std::mem::take(&mut self.jumps);
        let returns = std::mem::take(&mut self.returns);
        let (old_ret, instance, func) = (self.ret, self.instance, self.func);
        self.ret = declared;
        self.instance = false;
        self.func = None;
        self.procs.push(ProcFrame {
            base,
            captures: Vec::new(),
            what: "a proc",
            owns: false,
            kept_by: kept,
            stmt: self.stmt,
        });
        let nil = self.prim(Prim::Nil);
        let want = if discard_nil && declared == Some(nil) {
            Want::Discard
        } else {
            Want::Value(declared)
        };
        let b = self.block(body, want, span);
        let b = if matches!(want, Want::Discard)
            && !matches!(b.ty, Ty::Never | Ty::Error)
            && b.ty != nil
        {
            let bspan = b.span;
            let n = ex(ExprKind::Nil, nil, bspan);
            ex(ExprKind::Block(vec![b, n]), nil, bspan)
        } else {
            b
        };
        let frame = self.procs.pop().expect("pushed");
        let rty = match declared {
            Some(t) => {
                let b2 = self.coerce(b, t, what);
                self.restore_proc(narrow, jumps, returns, old_ret, instance, func);
                return self.finish_proc(ids, tys, t, frame, base, saved_names, b2, span);
            }
            None => {
                let mut all: Vec<Ty> = std::mem::take(&mut self.returns);
                all.push(b.ty);
                self.ck.prog.union_of(all)
            }
        };
        self.restore_proc(narrow, jumps, returns, old_ret, instance, func);
        let rty = if rty == Ty::Never {
            self.prim(Prim::Nil)
        } else {
            rty
        };
        let mut b = self.coerce(b, rty, "the proc's value");
        self.coerce_returns(&mut b, rty);
        self.finish_proc(ids, tys, rty, frame, base, saved_names, b, span)
    }

    /// Makes every `return` value in `e`, the body of a proc, fiber or
    /// `par_map` block whose type is inferred as the union of what it
    /// returns (`rty`), a value of that union, as its last value is. Nested
    /// procs and fibers have their own `return`s; a `yield` block's return
    /// from this one.
    fn coerce_returns(&mut self, e: &mut Expr, rty: Ty) {
        match &mut e.kind {
            ExprKind::Proc { .. }
            | ExprKind::Detach { .. }
            | ExprKind::Spawn { .. }
            | ExprKind::ParMap { .. } => return,
            ExprKind::Return(Some(v)) if v.ty != rty => {
                let span = v.span;
                let inner = std::mem::replace(&mut **v, Self::error(span));
                **v = self.coerce(inner, rty, "the block's value");
                return;
            }
            _ => {}
        }
        e.for_each_child_mut(&mut |c| self.coerce_returns(c, rty));
    }

    fn restore_proc(
        &mut self,
        narrow: BTreeMap<NKey, Ty>,
        jumps: Vec<Jump>,
        returns: Vec<Ty>,
        ret: Option<Ty>,
        instance: bool,
        func: Option<FuncId>,
    ) {
        self.narrow = narrow;
        self.jumps = jumps;
        self.returns = returns;
        self.ret = ret;
        self.instance = instance;
        self.func = func;
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_proc(
        &mut self,
        params: Vec<(LocalId, BlockUse)>,
        tys: Vec<Ty>,
        ret: Ty,
        frame: ProcFrame,
        base: u32,
        saved_names: usize,
        body: Expr,
        span: Span,
    ) -> Expr {
        self.names.truncate(saved_names);
        let end = self.locals.len() as u32;
        let (params, uses): (Vec<LocalId>, Vec<BlockUse>) = params.into_iter().unzip();
        let ty = self.ck.prog.proc_of(ProcTy {
            params: tys,
            muts: uses.iter().map(|u| *u != BlockUse::Read).collect(),
            ret,
        });
        // Capturing moves the variable in (SPEC §8): it's no longer narrowed.
        for c in &frame.captures {
            let k = NKey::local(*c);
            self.narrow.retain(|n, _| !n.within(&k));
        }
        let copy_fix = frame
            .stmt
            .and_then(|st| self.copy_fix(st, &frame.captures, &body))
            .map(Box::new);
        ex(
            ExprKind::Proc {
                params,
                uses,
                captures: frame.captures,
                locals: (base, end),
                body: Box::new(body),
                kept_by: frame.kept_by.map(Box::new),
                copy_fix,
            },
            ty,
            span,
        )
    }

    /// `rain fix`'s copies for a proc made in statement `stmt`: each
    /// capture whose type can be cloned and which the proc names only by
    /// its name, and no `NAME_copy` in sight. Only for a statement that
    /// starts its line, so the copy goes on a line of its own.
    fn copy_fix(&mut self, stmt: Span, captures: &[LocalId], body: &Expr) -> Option<CopyFix> {
        let map = self.ck.input.map;
        let file = map.file(stmt.file);
        let at = file.line_col(stmt.start);
        let indent: String = file
            .line_text(at.line)
            .chars()
            .take(at.col as usize - 1)
            .collect();
        if !indent.chars().all(|c| c == ' ' || c == '\t') {
            return None;
        }
        let clone = self.ck.core_type_named("Clone").map(Ty::Named)?;
        fn walk(e: &Expr, id: LocalId, out: &mut Vec<Span>) {
            if let ExprKind::Local(l) = e.kind
                && l == id
            {
                out.push(e.span);
            }
            for c in e.children() {
                walk(c, id, out);
            }
        }
        let mut mentions = Vec::new();
        for &c in captures {
            let name = self.locals[c.0 as usize].name.clone();
            let ty = self.locals[c.0 as usize].ty;
            if self.local_quiet(&format!("{name}_copy")).is_some() || !self.ck.satisfies(ty, clone)
            {
                continue;
            }
            let mut spans = Vec::new();
            walk(body, c, &mut spans);
            spans.sort_by_key(|s| s.start);
            spans.dedup();
            if !spans.is_empty() && spans.iter().all(|s| map.snippet(*s) == name) {
                mentions.push((name, spans));
            }
        }
        (!mentions.is_empty()).then(|| CopyFix {
            at: Span::at(stmt.file, stmt.start as usize),
            indent,
            mentions,
        })
    }

    /// `p.call(args)`: runs a proc.
    /// `p.call(args)`; with `catching`, `p.call_catching(args)`, whose value
    /// is the proc's or a `Panic` (SPEC §7).
    fn proc_call(
        &mut self,
        recv: Expr,
        args: Vec<CallArg<'_>>,
        span: Span,
        catching: bool,
    ) -> Expr {
        let Ty::Proc(p) = recv.ty else {
            unreachable!("a proc")
        };
        let ProcTy {
            params: ps,
            muts,
            ret,
        } = self.ck.prog.procs[p.0 as usize].clone();
        if args.len() != ps.len() {
            let pn = self.name(recv.ty);
            self.check_args_only(args);
            self.err(
                Diagnostic::new(
                    &E0404,
                    format!(
                        "this {pn} takes {} argument{}",
                        ps.len(),
                        if ps.len() == 1 { "" } else { "s" }
                    ),
                )
                .at(span),
            );
            return Self::error(span);
        }
        if catching && muts.contains(&true) {
            self.err(
                Diagnostic::new(
                    &E0418,
                    "`call_catching` can't call a proc that takes a `mut` parameter",
                )
                .at(span)
                .note("a panic would leave what it was changing half changed, and the program would go on using it")
                .help("use `call`, or have the proc return what to change and change it after the call (SPEC §8)"),
            );
        }
        let mut out = Vec::new();
        for (a, (t, taken)) in args.into_iter().zip(ps.into_iter().zip(muts)) {
            if a.name.is_some() || matches!(a.value, ArgIn::Block(_)) {
                self.err(Diagnostic::new(&E0418, "a proc takes plain arguments").at(a.span));
                continue;
            }
            let v = match a.value {
                ArgIn::Mut(e) => self.block_value(e, true, Some(t), taken, "the proc"),
                ArgIn::Ast(e) if taken => self.block_value(e, false, Some(t), taken, "the proc"),
                ArgIn::Ast(e) => self.expr(e, Want::Value(Some(t))),
                ArgIn::Typed(v) => v,
                _ => continue,
            };
            out.push(self.coerce(v, t, "the proc's argument"));
        }
        let ty = if catching {
            let Some(panic) = self.core_type("Panic") else {
                return self.unsupported(span, "`call_catching` without the core library", "never");
            };
            self.ck.prog.union_of(vec![ret, Ty::Named(panic)])
        } else {
            ret
        };
        ex(
            ExprKind::ProcCall {
                recv: Box::new(recv),
                args: out,
                catching,
            },
            ty,
            span,
        )
    }

    /// An explicit arena used by a single `use` block reads better as
    /// `arena do ... end` (L0003).
    /// Whether values of `ty` hold an iterator over a borrowed collection
    /// (an `ArrayIterator` or `DequeIterator`), which is lent for its expression (SPEC §14,
    /// "Iterators").
    fn lent_iterator_ty(&self, ty: Ty) -> bool {
        fn walk(p: &Program, ty: Ty, depth: usize) -> bool {
            if depth > 16 {
                return false;
            }
            if p.is_union(ty) {
                return p
                    .union_members(ty)
                    .into_iter()
                    .any(|m| walk(p, m, depth + 1));
            }
            let Some((t, args)) = p.head(ty) else {
                return false;
            };
            let d = p.ty(t);
            (matches!(d.name.as_str(), "ArrayIterator" | "DequeIterator")
                && Some(d.drop) == p.core_drop)
                || args.into_iter().any(|a| walk(p, a, depth + 1))
        }
        walk(&self.ck.prog, ty, 0)
    }

    /// E0306 for an iterator over a borrowed collection that would outlive
    /// its expression: anywhere but as the receiver or an argument of a
    /// standard iterator method (the chain), or a statement's discarded
    /// value. `ok` says whether `e` itself may be one.
    fn lent_iterators(&mut self, e: &Expr, ok: bool) {
        if Some(self.scope.drop) == self.ck.prog.core_drop {
            return;
        }
        if !ok && matches!(e.kind, ExprKind::Call { .. }) && self.lent_iterator_ty(e.ty) {
            self.err(
                Diagnostic::new(
                    &E0306,
                    "this iterator borrows a collection, so it's lent for this expression only and can't be kept",
                )
                .at(e.span)
                .label("lent for this expression only")
                .help("use it up in the same expression (`.to_a`, `.first(3)`, `.each { ... }`), or iterate over an iterator that owns the collection: `xs.into_iter`, or `xs.clone.into_iter` to keep `xs` (SPEC §14)"),
            );
            return;
        }
        match &e.kind {
            ExprKind::Call {
                func, recv, args, ..
            } => {
                let f = self.ck.prog.func(*func);
                let chain = Some(f.drop) == self.ck.prog.core_drop
                    && matches!(f.owner, Owner::Instance(t) if self.ck.prog.is_iterator_type(t));
                if let Some(r) = recv {
                    self.lent_iterators(r, chain);
                }
                for a in args.iter().flatten() {
                    self.lent_iterators(a, chain);
                }
                for c in e.children() {
                    let is_arg = recv.as_deref().is_some_and(|r| std::ptr::eq(r, c))
                        || args.iter().flatten().any(|a| std::ptr::eq(a, c));
                    if !is_arg {
                        self.lent_iterators(c, false);
                    }
                }
            }
            ExprKind::Block(items) => {
                let n = items.len();
                for (i, c) in items.iter().enumerate() {
                    self.lent_iterators(c, i + 1 < n || ok);
                }
            }
            _ => {
                for c in e.children() {
                    self.lent_iterators(c, false);
                }
            }
        }
    }

    fn arena_lint(&mut self) {
        for (_, (n, span)) in std::mem::take(&mut self.arena_uses) {
            if n == 1 {
                self.err(
                    Diagnostic::new(&L0003, "this arena is used for one block: write `arena do ... end`")
                        .at(span)
                        .help("an explicit `Arena` pays off when its memory is reused by several `use` blocks (SPEC §10)"),
                );
            }
        }
    }

    /// `arena do ... end` or `a.use do ... end` (SPEC §10). The body is a
    /// boundary for `break` and `next`; leaving through `return` releases
    /// the arena too.
    fn arena_block(&mut self, arena: Option<Expr>, b: &ast::Block, span: Span) -> Expr {
        if !b.params.is_empty() {
            self.err(Diagnostic::new(&E0404, "an arena block takes no parameters").at(b.span));
        }
        if let Some(a) = &arena
            && let ExprKind::Local(id) = a.kind
        {
            let e = self.arena_uses.entry(id).or_insert((0, a.span));
            e.0 += 1;
        }
        let jumps = std::mem::take(&mut self.jumps);
        let body = self.block(&b.body, Want::Value(None), b.span);
        self.jumps = jumps;
        let ty = body.ty;
        ex(
            ExprKind::Arena {
                arena: arena.map(Box::new),
                body: Box::new(body),
            },
            ty,
            span,
        )
    }

    fn self_in_proc(&mut self, span: Span) -> Expr {
        let what = self.procs.last().map_or("a proc", |f| f.what);
        let short = what.trim_start_matches("a ");
        self.err(
            Diagnostic::new(&E0418, format!("{what} can't use `self` or its fields"))
                .at(span)
                .help(format!(
                    "copy what the {short} needs into a local before it, and use that (SPEC §8, §9)"
                )),
        );
        Self::error(span)
    }

    /// Whether the code being checked is a `scope` block's own (not a proc
    /// or spawned block inside it).
    fn in_scope_body(&self) -> bool {
        self.scope_frames
            .last()
            .is_some_and(|f| f.procs == self.procs.len())
    }

    /// The indices of the members of `ty` that are `Error`s.
    fn error_members(&mut self, ty: Ty) -> Vec<usize> {
        let Some(err) = self.core_type("Error") else {
            return Vec::new();
        };
        let err_ty = Ty::Named(err);
        let members = self.ck.prog.union_members(ty);
        (0..members.len())
            .filter(|&i| members[i] == err_ty || self.ck.satisfies(members[i], err_ty))
            .collect()
    }

    /// `scope do |s| ... end` or `scope(timeout: d) do |s| ... end` (SPEC
    /// §9). Its value is the block's, or the error of a fiber that failed
    /// and that nothing waited for, or a `TimeoutError`.
    fn scope_block(&mut self, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let mut timeout = None;
        let mut parallel = None;
        let mut block = None;
        for a in args {
            match (a.name, a.value) {
                (_, ArgIn::Block(b)) => block = Some(b),
                (Some(n), ArgIn::Ast(e)) if n.text == "timeout" && timeout.is_none() => {
                    let dur = self.core_type("Duration").map(Ty::Named);
                    timeout = Some(Box::new(self.value(e, dur)));
                }
                // Written out, so whether fibers may run on other threads
                // (and must return `Send` values) is known where it's read.
                (Some(n), ArgIn::Ast(e)) if n.text == "parallel" && parallel.is_none() => {
                    match e.kind {
                        AK::Bool(b) => parallel = Some(b),
                        _ => {
                            self.expr(e, Want::Value(None));
                            parallel = Some(false);
                            self.err(
                                Diagnostic::new(&E0404, "`parallel:` takes `true` or `false`, written out")
                                    .at(e.span)
                                    .help("write `scope(parallel: true) do |s| ... end`; choose between two scopes with `if` if it depends on a value"),
                            );
                        }
                    }
                }
                (_, v) => {
                    if let ArgIn::Ast(e) | ArgIn::Mut(e) = v {
                        self.expr(e, Want::Value(None));
                    }
                    self.err(
                        Diagnostic::new(&E0404, "`scope` takes only `timeout:`, `parallel:` and its block")
                            .at(a.span)
                            .help("write `scope do |s| ... end`, `scope(timeout: 2.seconds) do |s| ... end` or `scope(parallel: true) do |s| ... end`"),
                    );
                }
            }
        }
        let parallel = parallel.unwrap_or(false);
        let b = block.expect("a block");
        let Some(scope_t) = self.ck.prog.prims.get(&Prim::Scope).copied() else {
            return self.unsupported(span, "`scope` without the core library", "never");
        };
        let scope_ty = Ty::Named(scope_t);
        let saved_names = self.names.len();
        let s = match b.params.as_slice() {
            [p] => {
                self.no_mut(p, "a scope's handle is only read");
                self.declare(&p.name.text, scope_ty, p.name.span)
            }
            _ => {
                self.err(
                    Diagnostic::new(&E0404, "a scope's block takes one parameter, its handle")
                        .at(b.span)
                        .help("write `scope do |s| ... end` and spawn with `s.spawn { ... }`"),
                );
                self.declare("%scope", scope_ty, b.span)
            }
        };
        self.scope_frames.push(ScopeFrame {
            local: s,
            procs: self.procs.len(),
            sites: Vec::new(),
            parallel,
        });
        self.jumps.push(Jump::Scope);
        let body = self.block(&b.body, Want::Value(None), b.span);
        self.jumps.pop();
        let frame = self.scope_frames.pop().expect("pushed");
        self.names.truncate(saved_names);
        if body.ty == Ty::Error {
            return body;
        }
        // The scope's type: the block's, each site's errors, and a timeout.
        let mut all = vec![body.ty];
        let mut site_errs = Vec::new();
        for t in &frame.sites {
            let errs = self.error_members(*t);
            let members = self.ck.prog.union_members(*t);
            let e = self
                .ck
                .prog
                .union_of(errs.iter().map(|&i| members[i]).collect::<Vec<_>>());
            if !errs.is_empty() {
                all.push(e);
            }
            site_errs.push((errs, e));
        }
        let timeout_ty = match &timeout {
            Some(_) => match self.core_type("TimeoutError") {
                Some(t) => Some(t),
                None => {
                    return self.unsupported(span, "timeouts without the core library", "never");
                }
            },
            None => None,
        };
        if let Some(t) = timeout_ty {
            all.push(Ty::Named(t));
        }
        let result_ty = self.ck.prog.union_of(all);
        let int = self.prim(Prim::Int64);
        let status = self.temp(int, span);
        let failed: Vec<Option<LocalId>> = frame
            .sites
            .iter()
            .zip(&site_errs)
            .map(|(t, (errs, _))| {
                (!errs.is_empty()).then(|| {
                    let ft = self.fiber_of(*t);
                    self.temp(ft, span)
                })
            })
            .collect();
        let errs = self.error_members(body.ty);
        let body_ty = body.ty;
        let v = self.temp(body_ty, span);
        let node = ex(
            ExprKind::Scope {
                timeout,
                parallel,
                scope: s,
                body: Box::new(body),
                status,
                failed: failed.clone(),
                errs,
            },
            body_ty,
            span,
        );
        let mut stmts = vec![ex(ExprKind::Assign(v, Box::new(node)), body_ty, span)];
        // Pick the value: the block's unless the status says otherwise.
        let read_v = ex(ExprKind::Local(v), body_ty, span);
        let mut result = self.coerce(read_v, result_ty, "the scope's value");
        for (i, f) in failed.iter().enumerate().rev() {
            let Some(f) = f else { continue };
            let t = frame.sites[i];
            let ft = self.locals[f.0 as usize].ty;
            let w = self.temp(t, span);
            let wait = ex(
                ExprKind::Wait(Box::new(ex(ExprKind::Local(*f), ft, span))),
                t,
                span,
            );
            let read_w = ex(ExprKind::Local(w), t, span);
            let err_ty = site_errs[i].1;
            let as_err = if self.ck.prog.is_union(t) {
                self.view(read_w, err_ty)
            } else {
                read_w
            };
            let then = ex(
                ExprKind::Block(vec![
                    ex(ExprKind::Assign(w, Box::new(wait)), t, span),
                    self.coerce(as_err, result_ty, "the scope's value"),
                ]),
                result_ty,
                span,
            );
            let cond = self.status_is(status, 2 + i as i128, span);
            result = ex(
                ExprKind::If {
                    cond: Box::new(cond),
                    then: Box::new(then),
                    els: Some(Box::new(result)),
                },
                result_ty,
                span,
            );
        }
        if let Some(t) = timeout_ty {
            let name = ast::Name {
                text: "new".into(),
                span,
            };
            let made = self.class_call(t, &name, Vec::new(), span);
            let then = self.coerce(made, result_ty, "the scope's value");
            let cond = self.status_is(status, 1, span);
            result = ex(
                ExprKind::If {
                    cond: Box::new(cond),
                    then: Box::new(then),
                    els: Some(Box::new(result)),
                },
                result_ty,
                span,
            );
        }
        stmts.push(result);
        ex(ExprKind::Block(stmts), result_ty, span)
    }

    /// `h.wait` (SPEC §9): the fiber's value. A fiber that failed gave its
    /// error to its scope, so waiting for it gives `Cancelled` instead: the
    /// type is the value's non-error members and `Cancelled`.
    fn wait_call(&mut self, recv: Expr, t: Ty, span: Span) -> Expr {
        let errs = self.error_members(t);
        if errs.is_empty() {
            return ex(ExprKind::Wait(Box::new(recv)), t, span);
        }
        let Some(cancelled) = self.core_type("Cancelled") else {
            return self.unsupported(span, "fibers without the core library", "never");
        };
        let members = self.ck.prog.union_members(t);
        let oks: Vec<Ty> = (0..members.len())
            .filter(|i| !errs.contains(i))
            .map(|i| members[i])
            .collect();
        let ok_ty = self.ck.prog.union_of(oks.clone());
        let mut all = oks.clone();
        all.push(Ty::Named(cancelled));
        let w_ty = self.ck.prog.union_of(all);
        let b = self.prim(Prim::Bool);
        let hty = recv.ty;
        let h = self.temp(hty, span);
        let name = ast::Name {
            text: "new".into(),
            span,
        };
        let made = self.class_call(cancelled, &name, Vec::new(), span);
        let gave_up = self.coerce(made, w_ty, "the fiber's value");
        let joined = ex(
            ExprKind::Join(Box::new(ex(ExprKind::Local(h), hty, span))),
            b,
            span,
        );
        let mut stmts = vec![ex(ExprKind::Assign(h, Box::new(recv)), hty, span)];
        if oks.is_empty() {
            stmts.push(joined);
            stmts.push(gave_up);
            return ex(ExprKind::Block(stmts), w_ty, span);
        }
        let r = self.temp(t, span);
        let wait = ex(
            ExprKind::Wait(Box::new(ex(ExprKind::Local(h), hty, span))),
            t,
            span,
        );
        let read_r = ex(ExprKind::Local(r), t, span);
        let ok = self.view(read_r, ok_ty);
        let ok = self.coerce(ok, w_ty, "the fiber's value");
        let els = ex(
            ExprKind::Block(vec![ex(ExprKind::Assign(r, Box::new(wait)), t, span), ok]),
            w_ty,
            span,
        );
        stmts.push(ex(
            ExprKind::If {
                cond: Box::new(joined),
                then: Box::new(gave_up),
                els: Some(Box::new(els)),
            },
            w_ty,
            span,
        ));
        ex(ExprKind::Block(stmts), w_ty, span)
    }

    /// `spawn_detached { ... }` (SPEC §9): background work beyond any scope.
    /// Its block owns what it captures (moved in) and its value can't be an
    /// error, which nobody would see (E0707).
    fn detach_block(&mut self, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let mut block = None;
        for a in args {
            match a.value {
                ArgIn::Block(b) => block = Some(b),
                v => {
                    if let ArgIn::Ast(e) | ArgIn::Mut(e) = v {
                        self.expr(e, Want::Value(None));
                    }
                    self.err(
                        Diagnostic::new(&E0404, "`spawn_detached` takes only a block")
                            .at(a.span)
                            .help("the block captures what it needs, moving it in"),
                    );
                }
            }
        }
        let b = block.expect("a block");
        if !b.params.is_empty() {
            self.err(
                Diagnostic::new(&E0404, "a detached fiber's block takes no parameters").at(b.span),
            );
        }
        let base = self.locals.len() as u32;
        let saved_names = self.names.len();
        let narrow = self.narrow.clone();
        self.narrow
            .retain(|k, _| matches!(k.base, NBase::Local(_)) && k.fields.is_empty());
        let jumps = std::mem::take(&mut self.jumps);
        let returns = std::mem::take(&mut self.returns);
        let (old_ret, instance, func) = (self.ret, self.instance, self.func);
        self.ret = None;
        self.instance = false;
        self.func = None;
        self.procs.push(ProcFrame {
            base,
            captures: Vec::new(),
            what: "a detached fiber",
            owns: true,
            kept_by: None,
            stmt: None,
        });
        let body = self.block(&b.body, Want::Value(None), b.span);
        let frame = self.procs.pop().expect("pushed");
        let mut all: Vec<Ty> = std::mem::take(&mut self.returns);
        all.push(body.ty);
        let rty = self.ck.prog.union_of(all);
        self.restore_proc(narrow, jumps, returns, old_ret, instance, func);
        self.names.truncate(saved_names);
        let rty = if rty == Ty::Never {
            self.prim(Prim::Nil)
        } else {
            rty
        };
        let errs = self.error_members(rty);
        if !errs.is_empty() {
            let members = self.ck.prog.union_members(rty);
            let et = self
                .ck
                .prog
                .union_of(errs.iter().map(|&i| members[i]).collect::<Vec<_>>());
            let en = self.name(et);
            self.err(
                Diagnostic::new(&E0707, format!("this detached fiber can fail with {en}, and nothing would see it"))
                    .at(b.span)
                    .help("handle the error inside the block (`case ... in`), or run the work in a `scope`, which returns it (SPEC §9)"),
            );
        }
        let mut body = self.coerce(body, rty, "the fiber's value");
        self.coerce_returns(&mut body, rty);
        let end = self.locals.len() as u32;
        // Capturing moves the variable in: it's no longer narrowed.
        for c in &frame.captures {
            let k = NKey::local(*c);
            self.narrow.retain(|n, _| !n.within(&k));
        }
        let nil = self.prim(Prim::Nil);
        ex(
            ExprKind::Detach {
                captures: frame.captures,
                locals: (base, end),
                body: Box::new(body),
            },
            nil,
            span,
        )
    }

    /// `array.par_map { |x| ... }` (SPEC §9): the block's body checked like
    /// a spawned block's, with the element lent as its parameter.
    fn par_map(&mut self, recv: Expr, elem: Ty, b: &ast::Block, span: Span) -> Expr {
        let [p] = b.params.as_slice() else {
            self.err(
                Diagnostic::new(&E0404, "`par_map`'s block takes one parameter, the element")
                    .at(b.span),
            );
            return Self::error(span);
        };
        let base = self.locals.len() as u32;
        let saved_names = self.names.len();
        self.no_mut(p, "`par_map` lends each element for reading");
        let param = self.declare(&p.name.text, elem, p.name.span);
        let narrow = self.narrow.clone();
        self.narrow
            .retain(|k, _| matches!(k.base, NBase::Local(_)) && k.fields.is_empty());
        let jumps = std::mem::take(&mut self.jumps);
        let returns = std::mem::take(&mut self.returns);
        let (old_ret, instance, func) = (self.ret, self.instance, self.func);
        self.ret = None;
        self.instance = false;
        self.func = None;
        self.procs.push(ProcFrame {
            base,
            captures: Vec::new(),
            what: "a par_map block",
            owns: false,
            kept_by: None,
            stmt: None,
        });
        let body = self.block(&b.body, Want::Value(None), b.span);
        let frame = self.procs.pop().expect("pushed");
        let mut all: Vec<Ty> = std::mem::take(&mut self.returns);
        all.push(body.ty);
        let rty = self.ck.prog.union_of(all);
        self.restore_proc(narrow, jumps, returns, old_ret, instance, func);
        self.names.truncate(saved_names);
        let rty = if rty == Ty::Never {
            self.prim(Prim::Nil)
        } else {
            rty
        };
        let mut body = self.coerce(body, rty, "the block's value");
        self.coerce_returns(&mut body, rty);
        let end = self.locals.len() as u32;
        let ty = self.ck.prog.array_of(rty);
        ex(
            ExprKind::ParMap {
                array: Box::new(recv),
                param,
                captures: frame.captures,
                locals: (base, end),
                body: Box::new(body),
            },
            ty,
            span,
        )
    }

    fn is_void_pointer(&self, t: Ty) -> bool {
        self.ck.prog.head(t).is_some_and(|(id, targs)| {
            self.ck.prog.ty(id).kind == TypeKind::Primitive(Prim::Pointer)
                && self.ck.prog.prim_of(targs[0]) == Some(Prim::Void)
        })
    }

    /// The pointer an argument of a C call makes, if it's `pointerof(x)` or
    /// `array.to_unsafe` (`Some(true)` for `pointerof`).
    fn c_pointer_arg(&self, e: &ast::Expr) -> Option<bool> {
        match &e.kind {
            AK::Call {
                recv: None,
                name,
                args,
                block: None,
                ..
            } if name.text == "pointerof" && args.len() == 1 => Some(true),
            AK::Call {
                recv: Some(_),
                name,
                args,
                block: None,
                ..
            } if name.text == "to_unsafe" && args.is_empty() => Some(false),
            _ => None,
        }
    }

    /// `pointerof(x)` or `array.to_unsafe`, as an argument of a C call.
    fn pointer_arg(&mut self, e: &ast::Expr) -> Expr {
        let span = e.span;
        let Some(ptr) = self.ck.prog.prims.get(&Prim::Pointer).copied() else {
            return Self::error(span);
        };
        match &e.kind {
            AK::Call {
                recv: None, args, ..
            } => {
                let local = match args.as_slice() {
                    [ast::Arg::Pos(x)] => match &x.kind {
                        AK::Ident(n) => self.local(n),
                        _ => None,
                    },
                    _ => None,
                };
                let Some(id) = local else {
                    self.err(
                        Diagnostic::new(&E0908, "`pointerof` takes a local variable")
                            .at(span)
                            .help("assign the value to a local first (SPEC §12)"),
                    );
                    return Self::error(span);
                };
                let t = self.locals[id.0 as usize].ty;
                if !self.ck.is_c_type(t, false) {
                    let tn = self.name(t);
                    self.err(
                        Diagnostic::new(&E0903, format!("C can't see a {tn}, so it can't have a pointer to one"))
                            .at(span)
                            .help("`pointerof` takes a variable of a number, Bool, pointer or `lib` struct type (SPEC §12)"),
                    );
                    return Self::error(span);
                }
                // C may change it: what flow typing knew is gone.
                let k = NKey::local(id);
                self.narrow.retain(|n, _| !n.within(&k));
                self.note_change(k, span);
                let ty = self.ck.prog.app(ptr, vec![t]);
                ex(ExprKind::PointerOf(id), ty, span)
            }
            AK::Call { recv: Some(r), .. } => {
                let a = self.expr(r, Want::Value(None));
                let elem = match self.ck.prog.head(a.ty) {
                    Some((t, targs))
                        if self.ck.prog.ty(t).kind == TypeKind::Primitive(Prim::Array) =>
                    {
                        Some(targs[0])
                    }
                    _ => None,
                };
                let Some(elem) = elem else {
                    let tn = self.name(a.ty);
                    self.err(
                        Diagnostic::new(&E0405, format!("{tn} has no method `to_unsafe`")).at(span),
                    );
                    return Self::error(span);
                };
                if !self.ck.is_c_type(elem, false) {
                    let tn = self.name(elem);
                    self.err(
                        Diagnostic::new(&E0903, format!("C can't see {tn} elements"))
                            .at(span)
                            .help("`to_unsafe` works on arrays of numbers, Bool, pointers or `lib` structs (SPEC §12)"),
                    );
                    return Self::error(span);
                }
                if !self.is_place(&a) {
                    self.err(
                        Diagnostic::new(&E0908, "`to_unsafe` needs an array variable or field")
                            .at(span)
                            .help("assign the array to a local first (SPEC §12)"),
                    );
                    return Self::error(span);
                }
                self.invalidate(&a);
                let ty = self.ck.prog.app(ptr, vec![elem]);
                ex(ExprKind::ArrayPointer(Box::new(a)), ty, span)
            }
            _ => unreachable!("checked by c_pointer_arg"),
        }
    }

    /// `sizeof(T)`: the C size of a C type.
    fn size_of(&mut self, args: &[ast::Arg], span: Span) -> Expr {
        let int = self.prim(Prim::Int64);
        let t = match args {
            [ast::Arg::Type(t)] => Some(self.ck.resolve_ty(t, self.scope)),
            [ast::Arg::Pos(e)] => match &e.kind {
                AK::Path(p) => {
                    let ty = ast::Type {
                        kind: ast::TypeKind::Named {
                            path: p.clone(),
                            args: Vec::new(),
                        },
                        span: e.span,
                    };
                    Some(self.ck.resolve_ty(&ty, self.scope))
                }
                _ => None,
            },
            _ => None,
        };
        let Some(t) = t else {
            self.err(
                Diagnostic::new(&E0404, "`sizeof` takes one type")
                    .at(span)
                    .help("write `sizeof(Int64)` or `sizeof(LibC::Timeval)`"),
            );
            return Self::error(span);
        };
        if t == Ty::Error {
            return Self::error(span);
        }
        if !self.ck.is_c_type(t, false) {
            let tn = self.name(t);
            self.err(
                Diagnostic::new(&E0903, format!("`sizeof` measures C types, not {tn}"))
                    .at(span)
                    .help("numbers, Bool, pointers and `lib` structs have a C size (SPEC §12)"),
            );
            return Self::error(span);
        }
        ex(ExprKind::SizeOf(t), int, span)
    }

    /// `status == n`, for a scope's status local.
    fn status_is(&mut self, status: LocalId, n: i128, span: Span) -> Expr {
        let int = self.prim(Prim::Int64);
        let name = ast::Name {
            text: "==".into(),
            span,
        };
        let arg = CallArg {
            name: None,
            value: ArgIn::Typed(ex(ExprKind::Int(n), int, span)),
            span,
        };
        self.method_call(
            ex(ExprKind::Local(status), int, span),
            &name,
            vec![arg],
            span,
        )
    }

    /// `Fiber(t)`.
    fn fiber_of(&mut self, t: Ty) -> Ty {
        match self.ck.prog.prims.get(&Prim::Fiber).copied() {
            Some(f) => self.ck.prog.app(f, vec![t]),
            None => Ty::Error,
        }
    }

    /// `s.spawn(args) { |params| body }` (SPEC §9): checked like a proc's
    /// body, except that its captures are read in place and `args` move in
    /// as its parameters.
    fn spawn_call(&mut self, scope: LocalId, args: Vec<CallArg<'_>>, span: Span) -> Expr {
        let mut block = None;
        let mut values = Vec::new();
        for a in args {
            match a.value {
                ArgIn::Block(b) => block = Some(b),
                ArgIn::Ast(e) if a.name.is_none() => values.push(self.expr(e, Want::Value(None))),
                ArgIn::Typed(v) if a.name.is_none() => values.push(v),
                v => {
                    if let ArgIn::Ast(e) | ArgIn::Mut(e) = v {
                        self.expr(e, Want::Value(None));
                    }
                    self.err(
                        Diagnostic::new(
                            &E0418,
                            "`spawn` takes plain values to move into the fiber",
                        )
                        .at(a.span)
                        .help("write `s.spawn(value) { |v| ... }`"),
                    );
                }
            }
        }
        let Some(b) = block else {
            self.err(
                Diagnostic::new(&E0404, "`spawn` needs a block: the fiber's code")
                    .at(span)
                    .help("write `s.spawn { ... }`"),
            );
            return Self::error(span);
        };
        // Only in the scope's own block: its sites make up the scope's type.
        let frame = self
            .scope_frames
            .iter()
            .rposition(|f| f.local == scope)
            .filter(|&i| self.scope_frames[i].procs == self.procs.len());
        let Some(fi) = frame else {
            let name = self.locals[scope.0 as usize].name.clone();
            self.err(
                Diagnostic::new(&E0703, format!("`{name}.spawn` only works in its scope's own block"))
                    .at(span)
                    .help("spawn from the scope's block; to start more work from a fiber, give it its own `scope` (SPEC §9)"),
            );
            return Self::error(span);
        };
        if b.params.len() != values.len() {
            self.err(
                Diagnostic::new(
                    &E0404,
                    format!(
                        "the block takes {} parameter(s), but `spawn` passes {} value(s)",
                        b.params.len(),
                        values.len()
                    ),
                )
                .at(b.span)
                .help(
                    "each value passed to `spawn` becomes one block parameter, owned by the fiber",
                ),
            );
            return Self::error(span);
        }
        let base = self.locals.len() as u32;
        let saved_names = self.names.len();
        let mut params = Vec::new();
        for (p, v) in b.params.iter().zip(&values) {
            self.no_mut(p, "the fiber owns what `spawn` passes it");
            params.push(self.declare(&p.name.text, v.ty, p.name.span));
        }
        // The body runs elsewhere: no loops to leave, its own `return`.
        // What's narrowed stays so, since what the fiber reads can't change
        // until the scope ends (E0702); only variables, not `self`.
        let narrow = self.narrow.clone();
        self.narrow
            .retain(|k, _| matches!(k.base, NBase::Local(_)) && k.fields.is_empty());
        let jumps = std::mem::take(&mut self.jumps);
        let returns = std::mem::take(&mut self.returns);
        let (old_ret, instance, func) = (self.ret, self.instance, self.func);
        self.ret = None;
        self.instance = false;
        self.func = None;
        self.procs.push(ProcFrame {
            base,
            captures: Vec::new(),
            what: "a spawned block",
            owns: false,
            kept_by: None,
            stmt: None,
        });
        let body = self.block(&b.body, Want::Value(None), b.span);
        let pframe = self.procs.pop().expect("pushed");
        let mut all: Vec<Ty> = std::mem::take(&mut self.returns);
        all.push(body.ty);
        let rty = self.ck.prog.union_of(all);
        self.restore_proc(narrow, jumps, returns, old_ret, instance, func);
        self.names.truncate(saved_names);
        let rty = if rty == Ty::Never {
            self.prim(Prim::Nil)
        } else {
            rty
        };
        let mut body = self.coerce(body, rty, "the fiber's value");
        self.coerce_returns(&mut body, rty);
        let end = self.locals.len() as u32;
        // What the fiber reads stays narrowed after it, too: neither the
        // fiber nor the code around it can change it until the scope ends
        // (E0702), and the fiber reads it in place.
        let errs = self.error_members(rty);
        let site = self.scope_frames[fi].sites.len();
        self.scope_frames[fi].sites.push(rty);
        let parallel = self.scope_frames[fi].parallel;
        let ty = self.fiber_of(rty);
        ex(
            ExprKind::Spawn {
                scope,
                parallel,
                site,
                args: values,
                params,
                captures: pframe.captures,
                locals: (base, end),
                body: Box::new(body),
                errs,
            },
            ty,
            span,
        )
    }

    /// `super(args)`: the parent class's version of the method being
    /// checked, called on `self` without dynamic dispatch (SPEC §3).
    fn super_call(&mut self, args: &[ast::Arg], span: Span) -> Expr {
        let mut call_args = Vec::new();
        for a in args {
            match self.call_arg(a) {
                Some(x) => call_args.push(x),
                None => return Self::error(span),
            }
        }
        let target = self.func.and_then(|f| {
            let def = self.ck.prog.func(f);
            let Owner::Instance(t) = def.owner else {
                return None;
            };
            let (name, arity) = (def.name.clone(), call_args.len());
            let mut a = self.ck.prog.ty(t).parent;
            while let Some(x) = a {
                if let Some(g) = self.ck.prog.ty(x).methods.get(&name).and_then(|v| {
                    v.iter().copied().find(|g| {
                        let gd = self.ck.prog.func(*g);
                        gd.params.len() == arity
                            && matches!(gd.body, FuncBody::Code(_) | FuncBody::Missing)
                    })
                }) {
                    return Some(g);
                }
                a = self.ck.prog.ty(x).parent;
            }
            None
        });
        let Some(g) = target else {
            self.check_args_only(call_args);
            let what = match self.func.map(|f| self.ck.prog.func(f).name.clone()) {
                Some(n) => format!(
                    "no parent class defines `{n}` with a body and {} argument(s)",
                    args.len()
                ),
                None => "`super` is only inside a method".to_string(),
            };
            self.err(
                Diagnostic::new(&E0606, format!("nothing for `super` to call: {what}")).at(span),
            );
            return Self::error(span);
        };
        let me = self
            .self_ty
            .map(|t| self.ck.self_type(t))
            .unwrap_or(Ty::Error);
        let recv = ex(ExprKind::SelfRef, me, span);
        let name = ast::Name {
            text: self.ck.prog.func(g).name.clone(),
            span,
        };
        let call = self.resolve_call(vec![g], Some(recv), &name, call_args, span, None, None);
        if call.ty == Ty::Error && !matches!(call.kind, ExprKind::Call { .. }) {
            return call;
        }
        let ty = call.ty;
        ex(ExprKind::Super(Box::new(call)), ty, span)
    }

    /// A type of the core library by name (`Hash`, `Error`).
    fn core_type(&self, name: &str) -> Option<TypeId> {
        let core = self.ck.prog.core_drop?;
        self.ck
            .prog
            .types
            .iter()
            .position(|t| t.name == name && t.drop == core)
            .map(|i| TypeId(i as u32))
    }

    /// `try expr` (SPEC §7): the value, unless it's one of its `Error`
    /// members, which the method returns instead. Non-errors, `Nil`
    /// included, pass through, except that a nilable value with no
    /// `Error` members passes its nil up (`try_nil`).
    fn try_expr(&mut self, inner: &ast::Expr, span: Span) -> Expr {
        if self.in_scope_body() {
            self.expr(inner, Want::Value(None));
            self.err(
                Diagnostic::new(&E0704, "`try` can't return from inside a scope's block")
                    .at(span)
                    .help("handle the error with `case ... in` and make it the block's value, or `try` inside a spawned block, where it ends the fiber (SPEC §9)"),
            );
            return Self::error(span);
        }
        let e = self.expr(inner, Want::Value(None));
        let e = self.unview(e);
        if matches!(e.ty, Ty::Error | Ty::Never) {
            return e;
        }
        let Some(err) = self.core_type("Error") else {
            return self.unsupported(span, "`try` without the core library", "never");
        };
        let err_ty = Ty::Named(err);
        let members = self.ck.prog.union_members(e.ty);
        let errs: Vec<usize> = (0..members.len())
            .filter(|&i| members[i] == err_ty || self.ck.satisfies(members[i], err_ty))
            .collect();
        if errs.is_empty() {
            if self.ck.prog.is_nilable(e.ty) {
                return self.try_nil(e, span);
            }
            if e.ty == self.prim(Prim::Nil) {
                self.err(
                    Diagnostic::new(&E0502, "`try` on Nil, which is always nil")
                        .at(e.span)
                        .help("`try` would always return here; write `return` (or `return nil`) if that's meant"),
                );
                return e;
            }
            let tn = self.name(e.ty);
            self.err(
                Diagnostic::new(&E0502, format!("`try` on {tn}, which can't be an error or nil"))
                    .at(e.span)
                    .help("`try` passes on the `Error` members of a union, like `Int64 | ParseError`, or the nil of a `T?` in a method that can return nil; remove it"),
            );
            return e;
        }
        let oks: Vec<Ty> = (0..members.len())
            .filter(|i| !errs.contains(i))
            .map(|i| members[i])
            .collect();
        let errs_ty = self.ck.prog.union_of(errs.iter().map(|&i| members[i]));
        let ok_ty = self.ck.prog.union_of(oks);
        // Where the errors go: the method's return type must take them.
        let tmp = self.temp(e.ty, e.span);
        let read = ex(ExprKind::Local(tmp), e.ty, span);
        let failed = if self.ck.prog.is_union(e.ty) {
            self.view(read, errs_ty)
        } else {
            read
        };
        let want_ret = self.ret;
        let returned = match want_ret {
            _ if self.func.is_none() && self.procs.is_empty() => {
                self.err(
                    Diagnostic::new(&E0418, "`try` needs a method to return the error from")
                        .at(span)
                        .help("handle the error here with `case ... in`, or move this code into a method that returns it"),
                );
                Self::error(span)
            }
            None => {
                self.returns.push(errs_ty);
                failed
            }
            Some(t)
                if self.ck.prog.is_subtype(errs_ty, t)
                    || self.dyn_target(errs_ty, t).is_some()
                    || t == Ty::Error =>
            {
                self.coerce(failed, t, "the method's return type")
            }
            Some(t) => {
                let (en, tn) = (self.name(errs_ty), self.name(t));
                self.err(
                    Diagnostic::new(&E0403, format!("`try` would return {en}, but the method returns {tn}"))
                        .at(span)
                        .help(format!("add {en} to the return type (`{tn} | {en}`), or handle the error here with `case ... in`")),
                );
                Self::error(span)
            }
        };
        let ret = ex(ExprKind::Return(Some(Box::new(returned))), Ty::Never, span);
        let b = self.prim(Prim::Bool);
        let mut stmts = vec![ex(ExprKind::Assign(tmp, Box::new(e.clone())), e.ty, span)];
        if ok_ty == Ty::Never {
            stmts.push(ret);
            return ex(ExprKind::Block(stmts), Ty::Never, span);
        }
        let all = self.ck.prog.union_members(e.ty);
        let cond = ex(
            ExprKind::IsMember {
                value: Box::new(ex(ExprKind::Local(tmp), e.ty, span)),
                members: errs
                    .iter()
                    .filter_map(|&i| all.iter().position(|m| *m == members[i]))
                    .collect(),
            },
            b,
            span,
        );
        stmts.push(ex(
            ExprKind::If {
                cond: Box::new(cond),
                then: Box::new(ret),
                els: None,
            },
            self.prim(Prim::Nil),
            span,
        ));
        let read = ex(ExprKind::Local(tmp), e.ty, span);
        stmts.push(self.view(read, ok_ty));
        ex(ExprKind::Block(stmts), ok_ty, span)
    }

    /// `try x` on a nilable value with no `Error` members (SPEC §7):
    /// the value without its nil, returning
    /// nil from the method when it is nil, as `x || return nil` does
    /// (only nil, not `false`). The method's return type must include
    /// `Nil`; an inferred one takes it, as it takes `try`'s errors.
    fn try_nil(&mut self, e: Expr, span: Span) -> Expr {
        let nil = self.prim(Prim::Nil);
        let all = self.ck.prog.union_members(e.ty);
        let ok_ty = self
            .ck
            .prog
            .union_of(all.iter().copied().filter(|m| *m != nil));
        let value = match self.ret {
            _ if self.func.is_none() && self.procs.is_empty() => {
                self.err(
                    Diagnostic::new(&E0418, "`try` needs a method to return nil from")
                        .at(span)
                        .help("handle nil here with `x || DEFAULT` or `if x = ...`, or move this code into a method that can return nil"),
                );
                return Self::error(span);
            }
            None => {
                self.returns.push(nil);
                Some(ex(ExprKind::Nil, nil, span))
            }
            // A method returning Nil: a plain `return`, as `return nil` is.
            Some(t) if t == nil || t == Ty::Error => None,
            Some(t) if self.ck.prog.is_nilable(t) => {
                let n = ex(ExprKind::Nil, nil, span);
                Some(self.coerce(n, t, "the method's return type"))
            }
            Some(t) => {
                let (vn, tn) = (self.name(e.ty), self.name(t));
                self.err(
                    Diagnostic::new(
                        &E0502,
                        format!("`try` on {vn} would return nil, but the method returns {tn}"),
                    )
                    .at(span)
                    .label("`try` passes nil up only from a method that can return nil")
                    .help(format!("add `| Nil` to the return type (`{tn} | Nil`), or handle nil here: `x || return VALUE`, `x || DEFAULT` or `if x = ...`")),
                );
                return Self::error(span);
            }
        };
        // The same shape as `x || return nil` (`or_default`), so a lent
        // value gets a name without a copy as it does there.
        let ret = ex(ExprKind::Return(value.map(Box::new)), Ty::Never, span);
        let (ty, vspan) = (e.ty, e.span);
        let tmp = self.temp(ty, vspan);
        let setup = ex(ExprKind::Assign(tmp, Box::new(e)), ty, vspan);
        let test = ex(
            ExprKind::IsMember {
                value: Box::new(ex(ExprKind::Local(tmp), ty, vspan)),
                members: (0..all.len()).filter(|&i| all[i] != nil).collect(),
            },
            self.prim(Prim::Bool),
            vspan,
        );
        let value = self.view(ex(ExprKind::Local(tmp), ty, vspan), ok_ty);
        let pick = ex(
            ExprKind::If {
                cond: Box::new(test),
                then: Box::new(value),
                els: Some(Box::new(ret)),
            },
            ok_ty,
            span,
        );
        ex(ExprKind::Block(vec![setup, pick]), ok_ty, span)
    }

    /// The core library's `Hash`.
    fn hash_type(&self) -> Option<TypeId> {
        let core = self.ck.prog.core_drop?;
        self.ck
            .prog
            .types
            .iter()
            .position(|t| t.name == "Hash" && t.drop == core)
            .map(|i| TypeId(i as u32))
    }

    /// `{k => v, ...}` or `{} of K => V`: a new `Hash` with each entry set
    /// in order.
    fn hash_lit(
        &mut self,
        entries: &[(ast::Expr, ast::Expr)],
        of: Option<&(ast::Type, ast::Type)>,
        want: Want,
        span: Span,
    ) -> Expr {
        let Some(hash) = self.hash_type() else {
            return self.unsupported(span, "hashes without the core library", "never");
        };
        let (mut kt, mut vt) = match of {
            Some((k, v)) => (
                Some(self.ck.resolve_ty(k, self.scope)),
                Some(self.ck.resolve_ty(v, self.scope)),
            ),
            None => match want.expected().and_then(|t| self.ck.prog.head(t)) {
                Some((h, args)) if h == hash && args.len() == 2 => (Some(args[0]), Some(args[1])),
                _ => (None, None),
            },
        };
        let mut pairs = Vec::new();
        for (ke, ve) in entries {
            let k = self.expr(ke, Want::Value(kt));
            let k = match kt {
                Some(t) => self.coerce(k, t, "this key (a hash's keys are one type)"),
                None => {
                    if !matches!(k.ty, Ty::Error | Ty::Never) {
                        kt = Some(k.ty);
                    }
                    k
                }
            };
            let v = self.expr(ve, Want::Value(vt));
            let v = match vt {
                Some(t) => self.coerce(v, t, "this value (a hash's values are one type)"),
                None => {
                    if !matches!(v.ty, Ty::Error | Ty::Never) {
                        vt = Some(v.ty);
                    }
                    v
                }
            };
            pairs.push((k, v));
        }
        let (Some(kt), Some(vt)) = (kt, vt) else {
            if entries.is_empty() {
                self.err(
                    Diagnostic::new(&E0505, "can't tell what this empty hash holds")
                        .at(span)
                        .help("write `{} of Key => Value`, or use it where its type is known"),
                );
            }
            return Self::error(span);
        };
        let ty = self.ck.apply_type(hash, vec![kt, vt], span, "Hash");
        if ty == Ty::Error {
            return Self::error(span);
        }
        let tmp = self.temp(ty, span);
        let new = ast::Name {
            text: "new".into(),
            span,
        };
        let made = self.class_call_with(hash, Some(vec![kt, vt]), &new, Vec::new(), span);
        let mut stmts = vec![ex(ExprKind::Assign(tmp, Box::new(made)), ty, span)];
        let set = ast::Name {
            text: "[]=".into(),
            span,
        };
        for (k, v) in pairs {
            let s = Span::new(k.span.file, k.span.start as usize, v.span.end as usize);
            let recv = ex(ExprKind::Local(tmp), ty, s);
            let args = vec![
                CallArg {
                    name: None,
                    value: ArgIn::Typed(k),
                    span: s,
                },
                CallArg {
                    name: None,
                    value: ArgIn::Typed(v),
                    span: s,
                },
            ];
            stmts.push(self.method_call(recv, &set, args, s));
        }
        stmts.push(ex(ExprKind::Local(tmp), ty, span));
        ex(ExprKind::Block(stmts), ty, span)
    }

    // ----- unions -----

    /// `x.nil?`, `x == nil`: whether a nilable value is nil.
    fn nil_test(&mut self, e: &ast::Expr, span: Span) -> Expr {
        let b = self.prim(Prim::Bool);
        let v = self.expr(e, Want::Value(None));
        let v = self.unview(v);
        if v.ty == Ty::Error {
            return Self::error(span);
        }
        if !self.ck.prog.is_nilable(v.ty) {
            let tn = self.name(v.ty);
            self.err(
                Diagnostic::new(&E0502, format!("this is {tn}, which is never nil"))
                    .at(v.span)
                    .help("only nilable types (`T?`, `T | Nil`) can be nil"),
            );
            return Self::error(span);
        }
        let nil = self.prim(Prim::Nil);
        let i = self
            .ck
            .prog
            .union_members(v.ty)
            .iter()
            .position(|m| *m == nil)
            .expect("nilable");
        ex(
            ExprKind::IsMember {
                value: Box::new(v),
                members: vec![i],
            },
            b,
            span,
        )
    }

    /// `x.is_a?(T)`: whether a union value currently holds a `T` (or one of
    /// `T`'s members, for a union `T`).
    fn is_a(&mut self, e: &ast::Expr, t: &ast::Type, span: Span) -> Expr {
        let b = self.prim(Prim::Bool);
        let v = self.expr(e, Want::Value(None));
        let v = self.unview(v);
        let target = self.ck.resolve_ty(t, self.scope);
        if v.ty == Ty::Error || target == Ty::Error {
            return Self::error(span);
        }
        let members = self.ck.prog.union_members(v.ty);
        // A whole enum inside a union (`Shape | Oops`) is one member;
        // otherwise an enum stands for its variants.
        let wanted = if members.contains(&target) {
            vec![target]
        } else {
            self.ck.prog.union_members(target)
        };
        let idx: Vec<usize> = (0..members.len())
            .filter(|&i| wanted.contains(&members[i]))
            .collect();
        let (vn, tn) = (self.name(v.ty), self.name(target));
        if idx.is_empty() || idx.len() == members.len() {
            let what = if idx.is_empty() { "never" } else { "always" };
            self.err(
                Diagnostic::new(
                    &E0502,
                    format!("this is {vn}, so `is_a?({tn})` is {what} true"),
                )
                .at(span)
                .help("type tests are for union values (`A | B`, `T?`)"),
            );
            return Self::error(span);
        }
        ex(
            ExprKind::IsMember {
                value: Box::new(v),
                members: idx,
            },
            b,
            span,
        )
    }

    /// A method call on a union value: `==` and `!=` with one of its
    /// members; anything else must narrow first (SPEC §6, E0503).
    fn union_method(
        &mut self,
        recv: Expr,
        name: &ast::Name,
        args: Vec<CallArg<'_>>,
        span: Span,
    ) -> Expr {
        let rn = self.name(recv.ty);
        if matches!(name.text.as_str(), "==" | "!=") && args.len() == 1 {
            let arg = args.into_iter().next().expect("one");
            let a = match arg.value {
                ArgIn::Typed(v) => v,
                ArgIn::Block(b) => {
                    self.block_not_taken(b, Some(&name.text));
                    return Self::error(span);
                }
                ArgIn::Ast(e) | ArgIn::Mut(e) => self.expr(e, Want::Value(None)),
            };
            if a.ty == Ty::Error {
                return Self::error(span);
            }
            let members = self.ck.prog.union_members(recv.ty);
            // Some members of an enum (flow typing narrowed it) against one
            // of the enum's members: `day == DayOfWeek::Friday`.
            let variant = match &a.kind {
                ExprKind::Convert(inner) => match &inner.kind {
                    ExprKind::Call { func, args, .. } if args.iter().all(Option::is_none) => {
                        match self.ck.prog.func(*func).body {
                            FuncBody::Constructor(v) => Some(v),
                            _ => None,
                        }
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some(v) = variant
                && let Some((e, _)) = self.ck.prog.ty(v).variant_of
                && members.iter().all(|m| {
                    matches!(m, Ty::Named(t) if self.ck.prog.ty(*t).variant_of.is_some_and(|(o, _)| o == e))
                })
            {
                let b = self.prim(Prim::Bool);
                let mut test = match members.iter().position(|m| *m == Ty::Named(v)) {
                    Some(i) => ex(
                        ExprKind::IsMember {
                            value: Box::new(recv),
                            members: vec![i],
                        },
                        b,
                        span,
                    ),
                    None => ex(ExprKind::Block(vec![recv, ex(ExprKind::Bool(false), b, span)]), b, span),
                };
                if name.text == "!=" {
                    test = ex(ExprKind::Not(Box::new(test)), b, span);
                }
                return test;
            }
            // Two values of the union (or a narrower union): compared by
            // the member each holds, when every member is `Equatable`
            // (SPEC §5): through `Equatable#==` on the union.
            if self.ck.prog.is_union(a.ty)
                && self.ck.prog.enum_of(a.ty).is_none()
                && self
                    .ck
                    .prog
                    .union_members(a.ty)
                    .iter()
                    .all(|m| members.contains(m))
                && let Some(it) = self.ck.core_type_named("Equatable")
                && self.ck.satisfies(recv.ty, Ty::Named(it))
            {
                let cands = self
                    .ck
                    .prog
                    .ty(it)
                    .methods
                    .get("==")
                    .cloned()
                    .unwrap_or_default();
                let eq = ast::Name {
                    text: "==".into(),
                    span: name.span,
                };
                let arg = CallArg {
                    name: None,
                    value: ArgIn::Typed(a),
                    span,
                };
                let call = self.resolve_call(cands, Some(recv), &eq, vec![arg], span, None, None);
                return if name.text == "!=" && call.ty != Ty::Error {
                    let ty = call.ty;
                    ex(ExprKind::Not(Box::new(call)), ty, span)
                } else {
                    call
                };
            }
            let Some(i) = members.iter().position(|m| *m == a.ty) else {
                let an = self.name(a.ty);
                // Two unions of the same members compare when each member
                // has `==` (above): say which one hasn't, and how to narrow.
                let without: Vec<Ty> = if self.ck.prog.is_union(a.ty)
                    && let Some(it) = self.ck.core_type_named("Equatable")
                {
                    members
                        .iter()
                        .copied()
                        .filter(|m| !self.ck.satisfies(*m, Ty::Named(it)))
                        .collect()
                } else {
                    Vec::new()
                };
                let kept: Vec<Ty> = members
                    .iter()
                    .copied()
                    .filter(|m| !without.contains(m))
                    .collect();
                let help = match (without.as_slice(), kept.as_slice()) {
                    ([], _) | (_, []) => {
                        "compare with a value of one of the union's types, or narrow both first"
                            .to_string()
                    }
                    (w, k) => {
                        let names: Vec<String> = w.iter().map(|t| self.name(*t)).collect();
                        let keep = self.name(k[0]);
                        format!(
                            "unions compare when every member has `==`, and {} {} none; narrow both first: `a.is_a?({keep}) && b.is_a?({keep}) && a == b`",
                            names.join(" and "),
                            if names.len() == 1 { "has" } else { "have" }
                        )
                    }
                };
                self.err(
                    Diagnostic::new(&E0503, format!("can't compare {rn} with {an}"))
                        .at(span)
                        .help(help),
                );
                return Self::error(span);
            };
            let b = self.prim(Prim::Bool);
            // Test the tag, then compare the member: `x == "a"` is
            // `x.is_a?(String) && <x as String> == "a"`.
            let (setup, r1, r2) = if self.is_place(&recv) {
                (None, recv.clone(), recv)
            } else {
                let tmp = self.temp(recv.ty, recv.span);
                let (ty, rspan) = (recv.ty, recv.span);
                (
                    Some(ex(ExprKind::Assign(tmp, Box::new(recv)), ty, rspan)),
                    ex(ExprKind::Local(tmp), ty, rspan),
                    ex(ExprKind::Local(tmp), ty, rspan),
                )
            };
            let test = ex(
                ExprKind::IsMember {
                    value: Box::new(r1),
                    members: vec![i],
                },
                b,
                span,
            );
            let member = self.view(r2, a.ty);
            let eq = ast::Name {
                text: "==".into(),
                span: name.span,
            };
            let cmp = self.method_call(
                member,
                &eq,
                vec![CallArg {
                    name: None,
                    value: ArgIn::Typed(a),
                    span,
                }],
                span,
            );
            let mut result = ex(ExprKind::And(Box::new(test), Box::new(cmp)), b, span);
            if name.text == "!=" {
                result = ex(ExprKind::Not(Box::new(result)), b, span);
            }
            return match setup {
                Some(s) => ex(ExprKind::Block(vec![s, result]), b, span),
                None => result,
            };
        }
        // `clone`, `inspect` and `hash` on a union whose members all have
        // them: the method of the interface, run on the member the value
        // holds (SPEC §5, decided 2026-10-30).
        let iface = match (name.text.as_str(), args.len()) {
            ("clone", 0) => Some("Clone"),
            ("inspect", 0) => Some("Inspectable"),
            ("hash", 0 | 1) => Some("Hashable"),
            _ => None,
        };
        let mut missing = None;
        if let Some(iname) = iface
            && let Some(it) = self.ck.core_type_named(iname)
        {
            if self.ck.satisfies(recv.ty, Ty::Named(it)) {
                let cands = self
                    .ck
                    .prog
                    .ty(it)
                    .methods
                    .get(&name.text)
                    .cloned()
                    .unwrap_or_default();
                return self.resolve_call(cands, Some(recv), name, args, span, None, None);
            }
            let ms = self.ck.prog.union_members(recv.ty);
            missing = ms
                .into_iter()
                .find(|m| !self.ck.satisfies(*m, Ty::Named(it)))
                .map(|m| (self.name(m), iname));
        }
        // `x.take!` on a nilable place is `replace(mut x, nil)` (SPEC §1.10).
        if name.text == "take!"
            && args.is_empty()
            && self.ck.prog.is_nilable(recv.ty)
            && self.is_place(&recv)
            && let Some(core) = self.ck.core
            && let Some(&func) = self.ck.prog.free_funcs[core]
                .get("replace")
                .and_then(|fs| fs.first())
        {
            let ty = recv.ty;
            let nil = ex(ExprKind::Nil, self.prim(Prim::Nil), span);
            let value = ex(ExprKind::Convert(Box::new(nil)), ty, span);
            return ex(
                ExprKind::Call {
                    func,
                    recv: None,
                    args: vec![Some(recv), Some(value)],
                    targs: vec![ty],
                    block: None,
                },
                ty,
                span,
            );
        }
        if name.text == "take!" && args.is_empty() && self.ck.prog.is_nilable(recv.ty) {
            self.err(
                Diagnostic::new(
                    &E0503,
                    "`take!` needs a place to leave `nil` in: a variable, field or element",
                )
                .at(span)
                .help("store the value in a variable first, or use it directly"),
            );
            return Self::error(span);
        }
        self.check_args_only(args);
        let mut d = Diagnostic::new(
            &E0503,
            format!(
                "can't call `{}` on a value of type {rn}: narrow it to one type first",
                name.text
            ),
        )
        .at(name.span);
        d = if let Some((m, iname)) = missing {
            d.help(format!(
                "a union has `{}` only when every member is {iname}, and {m} isn't; narrow it first",
                name.text
            ))
        } else if let ExprKind::Local(id) = recv.kind
            && let Some(&at) = self.or_bound.get(&id)
            && self.ck.prog.is_nilable(recv.ty)
        {
            let n = self.locals[id.0 as usize].name.clone();
            d.secondary(at, format!("`{n}` is bound inside `||`"))
                .note(format!(
                    "either side of `||` may have made the condition true, so `{n}` may be nil here"
                ))
                .help(format!(
                    "bind it with `&&` instead, or test it again: `if {n}`"
                ))
        } else if self.ck.prog.is_nilable(recv.ty) {
            d.help("check it isn't nil first: `if x`, `return unless x`, or `case x in ...`")
        } else {
            d.help("narrow it with `case x in ...`, `if x.is_a?(T)`, or an early `return`")
        };
        self.err(d);
        Self::error(span)
    }

    /// The condition bindings of a checked condition (`a` in `(a = x) &&
    /// a.size > 0`), through `&&`, `||` and `!`.
    fn condition_bindings(&self, c: &Expr, out: &mut Vec<LocalId>) {
        match &c.kind {
            ExprKind::Assign(id, _) if self.locals[id.0 as usize].binding => out.push(*id),
            ExprKind::And(a, b) | ExprKind::Or(a, b) => {
                self.condition_bindings(a, out);
                self.condition_bindings(b, out);
            }
            ExprKind::Not(x) => self.condition_bindings(x, out),
            ExprKind::Block(v) => {
                for x in v {
                    self.condition_bindings(x, out);
                }
            }
            _ => {}
        }
    }

    fn binary(&mut self, op: ast::BinOp, lhs: &ast::Expr, rhs: &ast::Expr, span: Span) -> Expr {
        if op == ast::BinOp::And {
            let l = self.cond(lhs);
            return self.logic(op, l, lhs, rhs, span);
        }
        if op == ast::BinOp::Or {
            // As a value, `a || b` with a nilable `a` is the nil default
            // (SPEC §6, Q11); otherwise the boolean or.
            let (l, new_binding) = self.cond_operand(lhs);
            // A variable flow typing narrowed is still its declared type
            // here, as a condition may test it (SPEC §6).
            let l = if self.ck.prog.is_nilable(self.unview(l.clone()).ty) {
                self.unview(l)
            } else {
                l
            };
            if l.ty == self.prim(Prim::Nil) {
                // Known to be nil (`s ||= x` after `s : T? = nil`): `b`.
                let r = self.expr(rhs, Want::Value(None));
                let ty = r.ty;
                return ex(ExprKind::Block(vec![l, r]), ty, span);
            }
            if let Some(t) = self.nil_default_of(l.ty) {
                return self.or_default(l, t, rhs, span);
            }
            let l = self.cond_finish(l, new_binding);
            return self.logic(op, l, lhs, rhs, span);
        }
        self.binary_op(op, lhs, rhs, span)
    }

    /// What `a || b` gives when `a` isn't nil, if it's the nil default: `a`'s
    /// type without `Nil`, for a nilable type other than `Bool?`.
    fn nil_default_of(&mut self, ty: Ty) -> Option<Ty> {
        if !self.ck.prog.is_nilable(ty) {
            return None;
        }
        let b = self.prim(Prim::Bool);
        let nil = self.prim(Prim::Nil);
        let members = self.ck.prog.union_members(ty);
        if members.contains(&b) {
            return None;
        }
        let present: Vec<Ty> = members.into_iter().filter(|m| *m != nil).collect();
        Some(self.ck.prog.union_of(present))
    }

    /// `a || b` as a value with `a` nilable: `a`'s value when it isn't nil,
    /// else `b`, evaluated only then. `a` goes into a temporary as it would
    /// into a variable: a call's result or a local moves, and a getter's
    /// value or an element needs `.clone` (E0306), as `name = a` does. With
    /// `b` a `U?` the result is `(T | U)?`, else a `T`.
    fn or_default(&mut self, l: Expr, t: Ty, rhs: &ast::Expr, span: Span) -> Expr {
        let b = self.prim(Prim::Bool);
        let nil = self.prim(Prim::Nil);
        let (lty, lspan) = (l.ty, l.span);
        let tmp = self.temp(lty, lspan);
        let setup = ex(ExprKind::Assign(tmp, Box::new(l)), lty, lspan);
        let members = self.ck.prog.union_members(lty);
        let present: Vec<usize> = (0..members.len()).filter(|&i| members[i] != nil).collect();
        let test = ex(
            ExprKind::IsMember {
                value: Box::new(ex(ExprKind::Local(tmp), lty, lspan)),
                members: present,
            },
            b,
            lspan,
        );
        let r = self.expr(rhs, Want::Value(Some(t)));
        let result = if self.ck.prog.is_nilable(r.ty) {
            self.ck.prog.union_of([lty, r.ty])
        } else {
            t
        };
        let r = self.coerce(r, result, "the default after `||`");
        let value = self.view(ex(ExprKind::Local(tmp), lty, lspan), t);
        let value = self.coerce(value, result, "the value before `||`");
        let pick = ex(
            ExprKind::If {
                cond: Box::new(test),
                then: Box::new(value),
                els: Some(Box::new(r)),
            },
            result,
            span,
        );
        ex(ExprKind::Block(vec![setup, pick]), result, span)
    }

    /// `&&` and `||` as the boolean and and or, with the left operand's
    /// condition checked.
    fn logic(
        &mut self,
        op: ast::BinOp,
        l: Expr,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
        span: Span,
    ) -> Expr {
        let b = self.prim(Prim::Bool);
        {
            // `x && x.size > 0`: the right side runs only when the left is
            // true (for `||`, false), so it sees what that proves.
            let (yes, no) = self.facts(&l);
            let before = self.narrow.clone();
            self.apply(if op == ast::BinOp::And { &yes } else { &no });
            let r = self.cond(rhs);
            self.narrow = before;
            let kind = if op == ast::BinOp::And {
                ExprKind::And(Box::new(l), Box::new(r))
            } else {
                // `if (a = x) || (b = y)`: either side may have made it
                // true, so neither name is narrowed in the body.
                let mut bound = Vec::new();
                self.condition_bindings(&l, &mut bound);
                self.condition_bindings(&r, &mut bound);
                let at = Span::new(span.file, lhs.span.end as usize, rhs.span.start as usize);
                for id in bound {
                    self.or_bound.insert(id, at);
                }
                ExprKind::Or(Box::new(l), Box::new(r))
            };
            ex(kind, b, span)
        }
    }

    /// A binary operator other than `&&` and `||`.
    fn binary_op(&mut self, op: ast::BinOp, lhs: &ast::Expr, rhs: &ast::Expr, span: Span) -> Expr {
        if matches!(op, ast::BinOp::Eq | ast::BinOp::Ne)
            && (matches!(lhs.kind, AK::Nil) || matches!(rhs.kind, AK::Nil))
        {
            let other = if matches!(lhs.kind, AK::Nil) {
                rhs
            } else {
                lhs
            };
            let test = self.nil_test(other, span);
            return if op == ast::BinOp::Ne {
                let ty = test.ty;
                ex(ExprKind::Not(Box::new(test)), ty, span)
            } else {
                test
            };
        }
        // Between the operands; generated code (derives) shares one span.
        let op_span = if lhs.span.end <= rhs.span.start {
            Span::new(span.file, lhs.span.end as usize, rhs.span.start as usize)
        } else {
            span
        };
        let op_name = ast::Name {
            text: op.text().to_string(),
            span: op_span,
        };
        // A member compared with a union variable holding it, `"a" == name`
        // on a `String?`: as the union, when every member is `Equatable`
        // (SPEC §5).
        if matches!(op, ast::BinOp::Eq | ast::BinOp::Ne)
            && match &rhs.kind {
                AK::Ident(n) => self.local_quiet(n).is_some(),
                AK::Field(_) => true,
                _ => false,
            }
            && !is_numeric_literal(lhs)
        {
            let l = self.expr(lhs, Want::Value(None));
            let r = self.expr(rhs, Want::Value(None));
            let union = !self.ck.prog.is_union(l.ty)
                && self.ck.prog.is_union(r.ty)
                && self.ck.prog.enum_of(r.ty).is_none()
                && self.ck.prog.union_members(r.ty).contains(&l.ty);
            let l = if union {
                let (ty, sp) = (r.ty, l.span);
                ex(ExprKind::Convert(Box::new(l)), ty, sp)
            } else {
                l
            };
            let arg = CallArg {
                name: None,
                value: ArgIn::Typed(r),
                span: rhs.span,
            };
            let op_name = ast::Name {
                text: op.text().to_string(),
                span: op_span,
            };
            return self.method_call(l, &op_name, vec![arg], span);
        }
        // A literal on the left takes its type from the right: `1 + small`.
        let (l, r_arg) = if is_numeric_literal(lhs) && !is_numeric_literal(rhs) {
            let r = self.expr(rhs, Want::Value(None));
            let l = self.expr(lhs, Want::Value(Some(r.ty)));
            (l, ArgIn::Typed(r))
        } else {
            (self.expr(lhs, Want::Value(None)), ArgIn::Ast(rhs))
        };
        let arg = CallArg {
            name: None,
            value: r_arg,
            span: rhs.span,
        };
        self.method_call(l, &op_name, vec![arg], span)
    }

    /// L0007: `-1.5.abs` is `-(1.5.abs)` (the minus applies after the
    /// call, as in Rust), not `(-1.5).abs`. Warns when the
    /// operand of a unary minus is a method call, or a chain of them, on a
    /// number literal, unless every method in the chain gives the same
    /// value either way (clippy's `precedence` lint's odd functions, plus
    /// Rain's own: `-2.5.round`, `-5.minutes`). The fix keeps the value,
    /// as clippy's does: it puts the call in parentheses, `-(1.5.abs)`;
    /// the note offers the other reading, `(-1.5).abs`, which changes the
    /// value, so `rain fix` doesn't apply it.
    fn lint_negative_literal_call(&mut self, operand: &ast::Expr, minus: Span) {
        /// Methods `m` with `-(x.m) == (-x).m` for every number `x`.
        const ODD: &[&str] = &[
            "sin",
            "tan",
            "asin",
            "atan",
            "sinh",
            "tanh",
            "asinh",
            "atanh",
            "cbrt",
            "erf",
            "trunc",
            "round",
            "round_even",
            "round_away",
            "ldexp",
            "scalbn",
            "scalbln",
            "to_f32",
            "to_f64",
            "clone",
            "weeks",
            "days",
            "hours",
            "minutes",
            "seconds",
            "milliseconds",
            "microseconds",
            "nanoseconds",
        ];
        let mut at = operand;
        let mut all_odd = true;
        let mut calls = 0;
        // The call next to the literal, as the note writes it.
        let mut first = String::new();
        while let AK::Call {
            recv: Some(recv),
            name,
            args,
            ..
        } = &at.kind
        {
            all_odd &= ODD.contains(&name.text.as_str());
            calls += 1;
            first = format!(
                "{}{}",
                name.text,
                if args.is_empty() { "" } else { "(...)" }
            );
            at = recv;
        }
        if calls == 0 || all_odd || !matches!(at.kind, AK::Int(_) | AK::Float(_)) {
            return;
        }
        let file = minus.file;
        let lit = at.span;
        let more = if calls > 1 { "..." } else { "" };
        let (AK::Int(literal) | AK::Float(literal)) = &at.kind else {
            return;
        };
        let mut d = Diagnostic::new(
            &L0007,
            format!("the minus applies to the method call's result, not to `{literal}`"),
        )
        .at(Span::new(file, minus.start as usize, operand.span.end as usize))
        .label(format!(
            "this is `-(...)` of the call, not `(-{literal})...`"
        ))
        .note(format!(
            "if `-{literal}` was meant as the number, write `(-{literal}).{first}{more}` instead (it changes the value)"
        ));
        d.fix = Some(Fix {
            message: format!(
                "put the call in parentheses, keeping the value: `-({literal}.{first}{more})`"
            ),
            edits: vec![
                Edit {
                    span: Span::at(file, lit.start as usize),
                    replacement: "(".into(),
                },
                Edit {
                    span: Span::at(file, operand.span.end as usize),
                    replacement: ")".into(),
                },
            ],
            applicability: Applicability::Auto,
        });
        self.err(d);
    }

    /// L0009: a method written without a return type returns Nil (SPEC
    /// §3), so a value its last line computes is dropped: `def bump(x :
    /// Int64)` ending in `x + 1` returns nothing, and `puts bump(1)` prints
    /// an empty line. Only for a last line that's a value and nothing
    /// else, in a method that isn't a `!` method: an assignment, a `!` call
    /// or `<<` is there for what it does. The fix writes the value's type as
    /// the return type.
    fn dropped_value_lint(&mut self, def: &ast::Def, body: &Expr) {
        let Some(last) = def.body.last() else { return };
        // A `!` method is there to change something; what its last line
        // returns is beside the point (`File.delete?(path)`).
        if def.name.text.ends_with('!') {
            return;
        }
        let value = match &last.kind {
            AK::Int(_)
            | AK::Float(_)
            | AK::Char(_)
            | AK::Str(_)
            | AK::Heredoc { .. }
            | AK::Array { .. }
            | AK::Hash { .. }
            | AK::Tuple(_)
            | AK::Range { .. }
            | AK::Ident(_)
            | AK::Field(_)
            | AK::OtherField { .. }
            | AK::SelfValue
            | AK::Index { .. }
            | AK::Binary { .. }
            | AK::Ternary { .. }
            | AK::Paren(_) => true,
            AK::Unary { .. } => true,
            AK::Call { name, .. } => {
                !name.text.ends_with('!') && !matches!(name.text.as_str(), "<<" | "[]=")
            }
            _ => false,
        };
        let ty = match &body.kind {
            ExprKind::Block(v) => v.last().map_or(Ty::Error, |e| e.ty),
            _ => body.ty,
        };
        let nil = self.prim(Prim::Nil);
        if !value || matches!(ty, Ty::Error | Ty::Never) || ty == nil {
            return;
        }
        let tn = self.ck.prog.ty_name(ty);
        // Where the return type goes: after the parameter list's `)`, or
        // after the name when there are no parentheses.
        let file = def.name.span.file;
        let at = if !def.parens {
            def.name.span.end as usize
        } else if let Some(end) = def
            .block_param
            .as_ref()
            .map(|b| b.span.end)
            .or_else(|| def.params.last().map(|p| p.span.end))
        {
            end as usize + 1
        } else {
            def.name.span.end as usize + 2
        };
        let name = &def.name.text;
        let mut d = Diagnostic::new(
            &L0009,
            format!("`{name}` has no return type, so it returns Nil and drops this {tn}"),
        )
        .at(last.span)
        .note("a method without a return type returns Nil, whatever its last line computes")
        .help(format!(
            "to return it, write the return type: `def {name}{} : {tn}`",
            if def.params.is_empty() && def.block_param.is_none() {
                ""
            } else {
                "(...)"
            }
        ));
        d.fix = Some(Fix {
            message: format!("return the {tn}: add ` : {tn}` to the signature"),
            edits: vec![Edit {
                span: Span::at(file, at),
                replacement: format!(" : {tn}"),
            }],
            applicability: Applicability::Auto,
        });
        self.err(d);
    }

    fn unary(&mut self, op: ast::UnOp, e: &ast::Expr, span: Span, want: Want) -> Expr {
        match op {
            ast::UnOp::Not => {
                let c = self.cond(e);
                let ty = c.ty;
                ex(
                    ExprKind::Not(Box::new(c)),
                    if ty == Ty::Error {
                        Ty::Error
                    } else {
                        self.prim(Prim::Bool)
                    },
                    span,
                )
            }
            ast::UnOp::Neg => {
                match &e.kind {
                    AK::Int(text) => return self.int_lit(text, true, span, want.expected()),
                    AK::Float(text) => return self.float_lit(text, true, span, want.expected()),
                    _ => {}
                }
                self.lint_negative_literal_call(e, span);
                let v = self.expr(e, Want::Value(want.expected()));
                let n = ast::Name {
                    text: "-".into(),
                    span: Span::new(span.file, span.start as usize, span.start as usize + 1),
                };
                self.method_call(v, &n, Vec::new(), span)
            }
            ast::UnOp::Plus => {
                let v = self.expr(e, want);
                Expr { span, ..v }
            }
            ast::UnOp::BitNot | ast::UnOp::WrapNeg => {
                let v = self.expr(e, Want::Value(want.expected()));
                let n = ast::Name {
                    text: op.text().into(),
                    span: Span::new(
                        span.file,
                        span.start as usize,
                        span.start as usize + op.text().len(),
                    ),
                };
                self.method_call(v, &n, Vec::new(), span)
            }
        }
    }

    // ----- branches -----

    /// `if`-like: condition already checked. Each branch sees what the
    /// condition proves (flow typing), and afterwards locals keep only the
    /// narrowing every branch that continues agrees on.
    fn branches(
        &mut self,
        cond: Expr,
        then: &[ast::Expr],
        els: Option<&[ast::Expr]>,
        want: Want,
        span: Span,
    ) -> Expr {
        self.construct_begin();
        let e = self.branches_arms(cond, then, els, want, span);
        self.construct_end();
        e
    }

    /// An arm of an `if` or `case`: names it gives a local of an earlier
    /// arm's name end with it (SPEC §3).
    fn arm_block(&mut self, body: &[ast::Expr], want: Want, span: Span) -> Expr {
        self.arm_begin();
        let b = self.block(body, want, span);
        self.arm_end();
        b
    }

    fn branches_arms(
        &mut self,
        cond: Expr,
        then: &[ast::Expr],
        els: Option<&[ast::Expr]>,
        want: Want,
        span: Span,
    ) -> Expr {
        let nil = self.prim(Prim::Nil);
        let (yes, no) = self.facts(&cond);
        let before = self.narrow.clone();
        self.apply(&yes);
        let t = match want {
            Want::Discard => self.arm_block(then, Want::Discard, span),
            Want::Value(expected) => self.arm_block(then, Want::Value(expected), span),
        };
        let after_then = (t.ty != Ty::Never).then(|| self.narrow.clone());
        self.narrow = before;
        self.apply(&no);
        match want {
            Want::Discard => {
                let e = els.map(|b| self.arm_block(b, Want::Discard, span));
                let after_else =
                    (e.as_ref().is_none_or(|e| e.ty != Ty::Never)).then(|| self.narrow.clone());
                self.narrow = self.merge(vec![after_then, after_else]);
                ex(
                    ExprKind::If {
                        cond: Box::new(cond),
                        then: Box::new(t),
                        els: e.map(Box::new),
                    },
                    nil,
                    span,
                )
            }
            Want::Value(expected) => {
                let Some(els) = els else {
                    let after_else = Some(self.narrow.clone());
                    self.narrow = self.merge(vec![after_then, after_else]);
                    self.err(
                        Diagnostic::new(&E0419, "an `if` used as a value needs an `else`")
                            .at(span)
                            .help("add an `else` branch, for example `else nil` with a nilable result type"),
                    );
                    return ex(
                        ExprKind::If {
                            cond: Box::new(cond),
                            then: Box::new(t),
                            els: None,
                        },
                        Ty::Error,
                        span,
                    );
                };
                // A `nil` branch and a `T` one make a `T?` (SPEC §6, Q17).
                let then_nil = expected.is_none() && ends_in_nil(then);
                let else_nil = expected.is_none() && ends_in_nil(els);
                let target = if expected.is_some() {
                    expected
                } else if matches!(t.ty, Ty::Never | Ty::Error) || (then_nil && !else_nil) {
                    None
                } else if else_nil && !then_nil {
                    Some(self.ck.prog.union_of([t.ty, nil]))
                } else {
                    Some(t.ty)
                };
                let e = self.arm_block(els, Want::Value(target), span);
                let target = if then_nil
                    && !else_nil
                    && target.is_none()
                    && !matches!(e.ty, Ty::Never | Ty::Error)
                {
                    Some(self.ck.prog.union_of([e.ty, nil]))
                } else {
                    target
                };
                let after_else = (e.ty != Ty::Never).then(|| self.narrow.clone());
                self.narrow = self.merge(vec![after_then, after_else]);
                let e = match target {
                    Some(ty) => self.coerce(
                        e,
                        ty,
                        "the else branch (both branches must have the same type)",
                    ),
                    None => e,
                };
                let ty = match (t.ty, e.ty) {
                    (Ty::Never, other) => other,
                    (other, _) => target.unwrap_or(other),
                };
                let t = match target {
                    Some(ty) => self.coerce(t, ty, "the then branch"),
                    None => t,
                };
                ex(
                    ExprKind::If {
                        cond: Box::new(cond),
                        then: Box::new(t),
                        els: Some(Box::new(e)),
                    },
                    ty,
                    span,
                )
            }
        }
    }

    fn case_when(
        &mut self,
        subject: Option<&ast::Expr>,
        whens: &[ast::When],
        els: Option<&[ast::Expr]>,
        want: Want,
        span: Span,
    ) -> Expr {
        self.construct_begin();
        let e = self.case_when_arms(subject, whens, els, want, span);
        self.construct_end();
        e
    }

    fn case_when_arms(
        &mut self,
        subject: Option<&ast::Expr>,
        whens: &[ast::When],
        els: Option<&[ast::Expr]>,
        want: Want,
        span: Span,
    ) -> Expr {
        let bool_ty = self.prim(Prim::Bool);
        let (setup, subj) = match subject {
            Some(s) => {
                let v = self.expr(s, Want::Value(None));
                let ty = v.ty;
                // A place (a parameter, a field) is lent to the temporary,
                // as `case ... in` does, rather than moved out.
                let place = self.is_place(&v);
                let tmp = self.temp(ty, s.span);
                if place {
                    self.locals[tmp.0 as usize].pattern = true;
                }
                (
                    Some(ex(ExprKind::Assign(tmp, Box::new(v)), ty, s.span)),
                    Some((tmp, ty)),
                )
            }
            None => (None, None),
        };
        // Conditions for each arm.
        let mut arms: Vec<(Expr, &ast::When)> = Vec::new();
        for w in whens {
            let mut cond: Option<Expr> = None;
            for v in &w.values {
                let c = match subj {
                    Some((tmp, ty)) => {
                        let subject_val = ex(ExprKind::Local(tmp), ty, v.span);
                        match &v.kind {
                            AK::Call {
                                recv: Some(r),
                                name,
                                args,
                                ..
                            } if matches!(r.kind, AK::ImplicitObj) => {
                                let mut cargs = Vec::new();
                                for a in args {
                                    if let Some(x) = self.call_arg(a) {
                                        cargs.push(x);
                                    }
                                }
                                let c = self.method_call(subject_val, name, cargs, v.span);
                                self.coerce(c, bool_ty, "a `when .method` condition")
                            }
                            // `when 1..5`: whether the range holds it.
                            AK::Range { .. } => {
                                let includes = ast::Name {
                                    text: "includes?".into(),
                                    span: v.span,
                                };
                                let arg = CallArg {
                                    name: None,
                                    value: ArgIn::Typed(subject_val),
                                    span: v.span,
                                };
                                let c = self.method_call_ast(v, &includes, vec![arg], v.span);
                                self.coerce(c, bool_ty, "a `when` range")
                            }
                            _ => {
                                let eq = ast::Name {
                                    text: "==".into(),
                                    span: v.span,
                                };
                                let arg = CallArg {
                                    name: None,
                                    value: ArgIn::Ast(v),
                                    span: v.span,
                                };
                                self.method_call(subject_val, &eq, vec![arg], v.span)
                            }
                        }
                    }
                    None => self.cond(v),
                };
                cond = Some(match cond {
                    None => c,
                    Some(prev) => {
                        let s = prev.span;
                        ex(ExprKind::Or(Box::new(prev), Box::new(c)), bool_ty, s)
                    }
                });
            }
            arms.push((cond.unwrap_or_else(|| Self::error(w.span)), w));
        }
        // Build the if chain from the last arm backwards.
        let nil = self.prim(Prim::Nil);
        let mut expected = want.expected();
        // A `nil` branch and `T` ones make a `T?` (SPEC §6, Q17).
        let nils = arms.iter().filter(|(_, w)| ends_in_nil(&w.body)).count()
            + usize::from(els.is_some_and(ends_in_nil));
        let nil_join = matches!(want, Want::Value(None))
            && nils > 0
            && nils < arms.len() + usize::from(els.is_some());
        let mut bodies: Vec<Expr> = Vec::new();
        let before = self.narrow.clone();
        let mut states = Vec::new();
        for (_, w) in &arms {
            self.narrow = before.clone();
            let b = self.arm_block(
                &w.body,
                if let Want::Discard = want {
                    Want::Discard
                } else {
                    Want::Value(expected)
                },
                w.span,
            );
            let b = match (want, expected) {
                (Want::Value(_), Some(t)) => self.coerce(
                    b,
                    t,
                    "this `when` branch (all branches must have the same type)",
                ),
                _ => b,
            };
            let b = if expected.is_none()
                && !matches!(b.ty, Ty::Never | Ty::Error)
                && !(nil_join && ends_in_nil(&w.body))
            {
                if nil_join {
                    let t = self.ck.prog.union_of([b.ty, nil]);
                    expected = Some(t);
                    self.coerce(b, t, "this `when` branch")
                } else {
                    expected = Some(b.ty);
                    b
                }
            } else {
                b
            };
            states.push((b.ty != Ty::Never).then(|| self.narrow.clone()));
            bodies.push(b);
        }
        self.narrow = before.clone();
        let mut chain: Option<Expr> = match els {
            Some(b) => {
                let e = self.arm_block(
                    b,
                    if let Want::Discard = want {
                        Want::Discard
                    } else {
                        Want::Value(expected)
                    },
                    span,
                );
                Some(match (want, expected) {
                    (Want::Value(_), Some(t)) => self.coerce(
                        e,
                        t,
                        "the else branch (all branches must have the same type)",
                    ),
                    (Want::Value(_), None)
                        if nil_join && !matches!(e.ty, Ty::Never | Ty::Error) =>
                    {
                        let t = self.ck.prog.union_of([e.ty, nil]);
                        expected = Some(t);
                        self.coerce(e, t, "the else branch")
                    }
                    _ => e,
                })
            }
            None => {
                if let Want::Value(_) = want {
                    self.err(
                        Diagnostic::new(&E0419, "a `case` used as a value needs an `else`")
                            .at(span)
                            .help("add an `else` branch; nilable results arrive with unions in M6"),
                    );
                }
                None
            }
        };
        match &chain {
            Some(e) => states.push((e.ty != Ty::Never).then(|| self.narrow.clone())),
            None => states.push(Some(before.clone())),
        }
        self.narrow = before;
        self.narrow = self.merge(states);
        let ty = match want {
            Want::Discard => nil,
            Want::Value(_) => expected.unwrap_or(nil),
        };
        for ((cond, w), body) in arms.into_iter().zip(bodies).rev() {
            // `nil` branches checked before the `T` that made it `T?`.
            let body = match (want, expected) {
                (Want::Value(_), Some(t)) if nil_join && body.ty == nil && t != nil => {
                    self.coerce(body, t, "this `when` branch")
                }
                _ => body,
            };
            chain = Some(ex(
                ExprKind::If {
                    cond: Box::new(cond),
                    then: Box::new(body),
                    els: chain.map(Box::new),
                },
                ty,
                w.span,
            ));
        }
        let result = chain.unwrap_or_else(|| ex(ExprKind::Nil, nil, span));
        match setup {
            Some(s) => ex(ExprKind::Block(vec![s, result]), ty, span),
            None => result,
        }
    }

    /// The type a pattern names: for an enum subject, one of its members
    /// written unqualified (`in Circle`); otherwise a type (or a variant
    /// written in full, `Shape::Circle`).
    fn pattern_type(
        &mut self,
        path: &ast::Path,
        enum_subject: Option<TypeId>,
        members: &[Ty],
        span: Span,
    ) -> Option<Ty> {
        // A member of the subject's union that isn't the enum wins over a
        // variant of the same name: `in Bool` on a `Value | Bool` is the
        // `Bool`, since the enum stays whole inside the union.
        if let [one] = path.names.as_slice()
            && !path.global
            && let Some(m) = members.iter().copied().find(|m| {
                let is_enumish = matches!(m, Ty::Named(t)
                    if self.ck.prog.ty(*t).kind == TypeKind::Enum
                        || self.ck.prog.ty(*t).variant_of.is_some());
                !is_enumish && self.ck.prog.ty_name(*m) == one.text
            })
        {
            if let Ty::Named(t) = m {
                self.ck.saw(one.span, Item::Type(t), self.scope, true);
            }
            return Some(m);
        }
        if let (Some(e), [one]) = (enum_subject, path.names.as_slice())
            && let Some(v) = self.variant_named(e, &one.text)
        {
            self.ck.saw(one.span, Item::Type(v), self.scope, false);
            return Some(Ty::Named(v));
        }
        let t = ast::Type {
            kind: ast::TypeKind::Named {
                path: path.clone(),
                args: Vec::new(),
            },
            span,
        };
        let ty = self.ck.resolve_ty(&t, self.scope);
        (ty != Ty::Error).then_some(ty)
    }

    /// `in Array(String)`: the parser reads `Name(...)` as a destructure, but
    /// when `Name` is a generic type, every field is unlabelled and written as
    /// a type, and the applied type is the subject or one of its members, the
    /// pattern is that type. Otherwise (`in Box(a)`, `in Box(Circle)` on a
    /// `Box(Shape)`) it stays a destructure. Errors from trying are dropped.
    fn generic_type_pattern(
        &mut self,
        path: &ast::Path,
        fields: &[(Option<ast::Name>, ast::Pattern)],
        members: &[Ty],
        span: Span,
    ) -> Option<Ty> {
        if fields.is_empty() || fields.iter().any(|(l, _)| l.is_some()) {
            return None;
        }
        let mut item = match self.ck.lookup(self.scope, &path.names[0].text) {
            Lookup::Found(i) => i,
            _ => return None,
        };
        for seg in &path.names[1..] {
            item = self.ck.lookup_in(item, &seg.text, self.scope.drop).ok()?;
        }
        let Item::Type(id) = item else {
            return None;
        };
        let def = self.ck.prog.ty(id);
        if def.params.is_empty() || def.variant_of.is_some() {
            return None;
        }
        let args = fields
            .iter()
            .map(|(_, f)| pattern_as_type(f))
            .collect::<Option<Vec<_>>>()?;
        let written = ast::Type {
            kind: ast::TypeKind::Named {
                path: path.clone(),
                args,
            },
            span,
        };
        let (before, names) = (self.ck.diags.len(), self.ck.names_mark());
        let ty = self.ck.resolve_ty(&written, self.scope);
        if ty == Ty::Error || !members.contains(&ty) {
            self.ck.diags.truncate(before);
            self.ck.forget_names(names);
            return None;
        }
        Some(ty)
    }

    /// Whether `generic_type_pattern` reads this destructure as a type.
    fn is_generic_type_pattern(
        &mut self,
        path: &ast::Path,
        fields: &[(Option<ast::Name>, ast::Pattern)],
        members: &[Ty],
        span: Span,
    ) -> bool {
        self.generic_type_pattern(path, fields, members, span)
            .is_some()
    }

    /// The one enum a `case` subject's members belong to (the enum itself,
    /// or some of its variants), if there is exactly one.
    fn enum_among(&self, ty: Ty) -> Option<TypeId> {
        let mut found = None;
        for m in self.ck.prog.union_members(ty).into_iter().chain([ty]) {
            let e = match m {
                Ty::Named(t) if self.ck.prog.ty(t).kind == TypeKind::Enum => t,
                Ty::Named(t) => match self.ck.prog.ty(t).variant_of {
                    Some((e, _)) => e,
                    None => continue,
                },
                _ => continue,
            };
            if found.is_some_and(|f| f != e) {
                return None;
            }
            found = Some(e);
        }
        found
    }

    /// A type as a pattern writes it: a variant unqualified (`Circle`).
    fn pattern_name(&self, t: Ty) -> String {
        match t {
            Ty::Named(id) if self.ck.prog.ty(id).variant_of.is_some() => {
                let n = &self.ck.prog.ty(id).name;
                n.rsplit("::").next().unwrap_or(n).to_string()
            }
            t => self.ck.prog.ty_name(t),
        }
    }

    /// The members of the subject's current type a pattern's type covers.
    fn pattern_members(
        &mut self,
        target: Ty,
        members: &[Ty],
        current: Ty,
        span: Span,
    ) -> Vec<usize> {
        let wanted = self.ck.prog.union_members(target);
        let found: Vec<usize> = (0..members.len())
            .filter(|&i| wanted.contains(&members[i]) || members[i] == target)
            .collect();
        if found.is_empty() {
            let tn = self.name(target);
            self.useless_pattern(span, current, &tn);
        }
        found
    }

    /// The subject of a `case`, or its field `fi`, as currently narrowed.
    fn subject_part(&mut self, id: LocalId, fi: Option<usize>, span: Span) -> Expr {
        let whole = self.read_local(id, span);
        let Some(fi) = fi else { return whole };
        // An enum with one variant is that variant once narrowed, though
        // its type stays the enum's (every variant of an enum is the enum).
        let whole = match self.ck.prog.enum_of(whole.ty) {
            Some(e) if self.ck.prog.ty(e).variants.len() == 1 => {
                let v = Ty::Named(self.ck.prog.ty(e).variants[0]);
                self.view(whole, v)
            }
            _ => whole,
        };
        let Some((t, _)) = self.ck.prog.head(whole.ty) else {
            return Self::error(span);
        };
        let ty = self.field_ty(whole.ty, t, fi);
        ex(
            ExprKind::Field {
                recv: Box::new(whole),
                index: fi,
            },
            ty,
            span,
        )
    }

    fn useless_pattern(&mut self, span: Span, subject: Ty, what: &str) {
        let msg = if subject == Ty::Never {
            "this arm can't match: the arms above already handle every type".to_string()
        } else {
            let sn = self.name(subject);
            format!("this arm can't match: the value is {sn} here, never {what}")
        };
        self.err(
            Diagnostic::new(&E0502, msg)
                .at(span)
                .help("remove the arm, or fix the type (arms above may already handle it)"),
        );
    }

    fn ret(&mut self, v: Option<&ast::Expr>, span: Span) -> Expr {
        if self.in_scope_body() {
            if let Some(v) = v {
                self.expr(v, Want::Value(None));
            }
            self.err(
                Diagnostic::new(&E0704, "`return` can't leave a scope's block")
                    .at(span)
                    .help("a scope waits for its fibers before it has a value; make this the block's value instead (SPEC §9)"),
            );
            return Self::error(span);
        }
        let nil = self.prim(Prim::Nil);
        // `return nil` in a method returning Nil is a plain `return`.
        let v = v.filter(|x| !(self.ret == Some(nil) && matches!(x.kind, AK::Nil)));
        let value = match v {
            Some(v) => {
                let x = self.expr(v, Want::Value(self.ret));
                Some(match self.ret {
                    Some(t) if t == nil => {
                        self.err(
                            Diagnostic::new(
                                &E0403,
                                "this method returns Nil, so `return` can't have a value",
                            )
                            .at(x.span)
                            .help("give the method a return type, or write a plain `return` (or `return nil`)"),
                        );
                        Self::error(x.span)
                    }
                    Some(t) => self.coerce(x, t, "the method's return type"),
                    None => {
                        self.returns.push(x.ty);
                        x
                    }
                })
            }
            None => {
                match self.ret {
                    Some(t) if t != nil && t != Ty::Error => {
                        let tn = self.name(t);
                        self.err(
                            Diagnostic::new(&E0403, format!("`return` needs a {tn} value here"))
                                .at(span),
                        );
                    }
                    None => self.returns.push(nil),
                    _ => {}
                }
                None
            }
        };
        let _ = self.func;
        ex(ExprKind::Return(value.map(Box::new)), Ty::Never, span)
    }

    // ----- assignment -----

    /// `name = ->(...) { ... }`: the proc's messages name the variable,
    /// and the call it's passed to once that's known (`link_proc_vars`).
    fn proc_var_hint(&mut self, name: &str, value: &ast::Expr) {
        let mut inner = value;
        while let AK::Paren(x) = &inner.kind {
            inner = x;
        }
        if let AK::Proc { .. } = inner.kind {
            self.kept_hint = Some(KeptBy {
                call: None,
                var: Some(name.to_string()),
                block: false,
            });
        }
    }

    /// Once a body is checked: a proc put in a variable that was then
    /// passed to a call (`handler = ->(...) { ... }`, then
    /// `Http::Server.new(handler)`) is named in messages as kept by that
    /// call. The first such call wins.
    fn link_proc_vars(&mut self, body: &mut Expr) {
        let vars = std::mem::take(&mut self.proc_vars);
        if vars.is_empty() {
            return;
        }
        fn walk(e: &mut Expr, vars: &[(LocalId, String, String)]) {
            if let ExprKind::Assign(l, v) = &mut e.kind
                && let ExprKind::Proc {
                    kept_by: Some(k), ..
                } = &mut v.kind
                && k.call.is_none()
                && let Some((_, call, param)) = vars.iter().find(|(id, _, _)| id == l)
            {
                k.call = Some((call.clone(), param.clone()));
            }
            e.for_each_child_mut(&mut |c| walk(c, vars));
        }
        walk(body, &vars);
    }

    fn assign(&mut self, target: &ast::Expr, value: &ast::Expr, span: Span) -> Expr {
        // `_ = value` evaluates the value and drops it, even where a block
        // parameter is named `_`: each `_ =` may hold any type, and it's how
        // an error result is dropped on purpose (E0510).
        if let AK::Ident(name) = &target.kind
            && name == "_"
        {
            let nil = self.prim(Prim::Nil);
            let e = self.expr(value, Want::Discard);
            if matches!(e.ty, Ty::Never) {
                return e;
            }
            return ex(ExprKind::Block(vec![e]), nil, span);
        }
        match &target.kind {
            AK::Ident(name) => {
                match self.local(name) {
                    Some(id)
                        if self.captured(id)
                            && self.procs.last().is_some_and(|f| f.what == "a proc") =>
                    {
                        self.expr(value, Want::Value(None));
                        let kept = self
                            .procs
                            .last()
                            .and_then(|f| f.kept_by.clone())
                            .unwrap_or_default();
                        let tn = self.name(self.locals[id.0 as usize].ty);
                        self.err(
                            Diagnostic::new(
                                &E0307,
                                format!(
                                    "can't change `{name}`: {} can't change what it captured",
                                    kept.phrase()
                                ),
                            )
                            .at(target.span)
                            .note(kept.why_reads_only())
                            .help(shared_capture_help(name, &tn, &kept)),
                        );
                        Self::error(span)
                    }
                    Some(id) if self.captured(id) => {
                        self.expr(value, Want::Value(None));
                        let what = self.procs.last().map_or("a proc", |f| f.what);
                        let short = what.trim_start_matches("a ");
                        self.err(
                        Diagnostic::new(
                            &E0307,
                            format!("can't assign to `{name}`: {what} only reads what it captures"),
                        )
                        .at(target.span)
                        .help(format!("use a new local inside the {short}, or change it outside (SPEC §8, §9)")),
                    );
                        Self::error(span)
                    }
                    Some(id) if self.locals[id.0 as usize].pattern => {
                        self.expr(value, Want::Value(None));
                        let decl = self.locals[id.0 as usize].span;
                        self.err(
                        Diagnostic::new(&E0307, format!("can't assign to `{name}`: it names part of the matched value, lent by the pattern"))
                            .at(target.span)
                            .secondary(decl, format!("`{name}` is bound here"))
                            .help("use a new name for the new value"),
                    );
                        Self::error(span)
                    }
                    Some(id) => {
                        let ty = self.locals[id.0 as usize].ty;
                        self.proc_var_hint(name, value);
                        let v = self.expr(value, Want::Value(Some(ty)));
                        self.kept_hint = None;
                        let vt = v.ty;
                        let decl = self.locals[id.0 as usize].span;
                        let v = if v.ty != ty
                            && !matches!(v.ty, Ty::Error | Ty::Never)
                            && ty != Ty::Error
                            && !self.ck.prog.is_subtype(v.ty, ty)
                            && self.dyn_target(v.ty, ty).is_none()
                        {
                            let (got, want) = (self.name(v.ty), self.name(ty));
                            let num = |p: Option<Prim>| {
                                p.is_some_and(|p| p.int_range().is_some() || p.is_float())
                            };
                            let numeric =
                                num(self.ck.prog.prim_of(v.ty)) && num(self.ck.prog.prim_of(ty));
                            if numeric {
                                self.coerce(v, ty, &format!("`{name}`"))
                            } else if self.bound_in_earlier_arm(name) {
                                // `when 1` made `repo` a String; in `when 2`
                                // it's a new local of the new type (SPEC §3).
                                let nid = self.declare(name, vt, target.span);
                                self.arm_locals.push(nid);
                                self.untyped.push(nid);
                                self.narrow_after_assign(nid, vt);
                                return ex(ExprKind::Assign(nid, Box::new(v)), vt, span);
                            } else {
                                let d = Diagnostic::new(
                                    &E0403,
                                    format!("`{name}` is {want}, so it can't hold {got}"),
                                )
                                .at(v.span)
                                .label(format!("this is {got}"))
                                .secondary(decl, format!("`{name}` first gets its type here"));
                                // `handed = "old"` then `handed = land(x)`,
                                // where land returns `String | Answer`: the
                                // first assignment can say the wider type.
                                let widens = self.untyped.contains(&id)
                                    && !self.locals[id.0 as usize].binding
                                    && self.ck.prog.is_subtype(ty, v.ty);
                                let d = if widens {
                                    d.help(format!(
                                        "a local keeps the type of its first assignment; to hold both, declare it there as `{name} : {got} = ...`"
                                    ))
                                    .fix(
                                        format!("declare `{name} : {got}`"),
                                        Span::at(decl.file, decl.end as usize),
                                        format!(" : {got}"),
                                        Applicability::Auto,
                                    )
                                } else {
                                    d.help("a local keeps the type of its first assignment; use a new name")
                                };
                                self.err(d);
                                // The assignment's own type is unknown now:
                                // no second error where it's used (`if x = y`).
                                return Self::error(span);
                            }
                        } else {
                            self.coerce(v, ty, &format!("`{name}`"))
                        };
                        self.narrow_after_assign(id, vt);
                        ex(ExprKind::Assign(id, Box::new(v)), ty, span)
                    }
                    None => {
                        self.proc_var_hint(name, value);
                        let v = self.expr(value, Want::Value(None));
                        self.kept_hint = None;
                        let ty = match v.ty {
                            Ty::Never => Ty::Error,
                            t => t,
                        };
                        let id = self.declare(name, ty, target.span);
                        self.untyped.push(id);
                        ex(ExprKind::Assign(id, Box::new(v)), ty, span)
                    }
                }
            }
            AK::Field(name) => {
                let (recv, t) = match self.field_target(None, name, target.span) {
                    Ok(x) => x,
                    Err(e) => {
                        self.expr(value, Want::Value(None));
                        return e;
                    }
                };
                self.set_field(recv, t, name, value, target.span, span)
            }
            AK::OtherField { recv, name } => {
                let (rv, t) = match self.field_target(Some(recv), &name.text, target.span) {
                    Ok(x) => x,
                    Err(e) => {
                        self.expr(value, Want::Value(None));
                        return e;
                    }
                };
                self.set_field(rv, t, &name.text, value, target.span, span)
            }
            AK::Call {
                recv: Some(r),
                name,
                ..
            } => {
                let setter = ast::Name {
                    text: format!("{}=", name.text),
                    span: name.span,
                };
                let arg = CallArg {
                    name: None,
                    value: ArgIn::Ast(value),
                    span: value.span,
                };
                self.method_call_ast(r, &setter, vec![arg], span)
            }
            AK::Path(p) => {
                self.err(
                    Diagnostic::new(&E0417, format!("constant `{}` can't be assigned", p.text()))
                        .at(target.span)
                        .help("constants are assigned once, at the top level or in a type"),
                );
                Self::error(span)
            }
            AK::Index {
                recv,
                args,
                nilable: false,
            } => {
                let name = ast::Name {
                    text: "[]=".into(),
                    span: target.span,
                };
                let mut call_args = Vec::new();
                for a in args {
                    match self.call_arg(a) {
                        Some(x) => call_args.push(x),
                        None => return Self::error(span),
                    }
                }
                call_args.push(CallArg {
                    name: None,
                    value: ArgIn::Ast(value),
                    span: value.span,
                });
                let e = self.method_call_ast(recv, &name, call_args, span);
                self.check_static_index(e)
            }
            _ => Self::error(span),
        }
    }

    fn set_field(
        &mut self,
        recv: Expr,
        t: TypeId,
        name: &str,
        value: &ast::Expr,
        target_span: Span,
        span: Span,
    ) -> Expr {
        match self.field_index(t, name) {
            Some(i) => {
                let ty = self.field_ty(recv.ty, t, i);
                let v = self.expr(value, Want::Value(Some(ty)));
                let vt = v.ty;
                let v = self.coerce(v, ty, "this value");
                let place = ex(
                    ExprKind::Field {
                        recv: Box::new(recv.clone()),
                        index: i,
                    },
                    ty,
                    target_span,
                );
                self.narrow_after_assign_place(&place, vt);
                ex(
                    ExprKind::SetField {
                        recv: Box::new(recv),
                        index: i,
                        value: Box::new(v),
                    },
                    ty,
                    span,
                )
            }
            None => {
                self.expr(value, Want::Value(None));
                self.unknown_field(t, name, target_span)
            }
        }
    }

    fn op_assign(&mut self, target: &ast::Expr, op: &str, value: &ast::Expr, span: Span) -> Expr {
        if op == "&&" || op == "||" {
            let binop = if op == "&&" {
                ast::BinOp::And
            } else {
                ast::BinOp::Or
            };
            let combined = ast::Expr::new(
                AK::Binary {
                    op: binop,
                    lhs: Box::new(target.clone()),
                    rhs: Box::new(value.clone()),
                },
                span,
            );
            return self.assign(target, &combined, span);
        }
        let Some(binop) = ast::BinOp::from_text(op) else {
            return self.unsupported(span, &format!("`{op}=`"), "a later milestone");
        };
        match &target.kind {
            AK::Ident(_) | AK::Field(_) => {
                let combined = ast::Expr::new(
                    AK::Binary {
                        op: binop,
                        lhs: Box::new(target.clone()),
                        rhs: Box::new(value.clone()),
                    },
                    span,
                );
                self.assign(target, &combined, span)
            }
            AK::OtherField { recv, .. }
            | AK::Call {
                recv: Some(recv), ..
            } if matches!(
                &recv.kind,
                AK::Ident(_) | AK::SelfValue | AK::Field(_) | AK::Index { .. }
            ) || matches!(&recv.kind, AK::Call { name, args, .. }
                if args.is_empty() && matches!(name.text.as_str(), "borrow" | "borrow_mut" | "value")) =>
            {
                let combined = ast::Expr::new(
                    AK::Binary {
                        op: binop,
                        lhs: Box::new(target.clone()),
                        rhs: Box::new(value.clone()),
                    },
                    span,
                );
                self.assign(target, &combined, span)
            }
            AK::Index { .. } => {
                let combined = ast::Expr::new(
                    AK::Binary {
                        op: binop,
                        lhs: Box::new(target.clone()),
                        rhs: Box::new(value.clone()),
                    },
                    span,
                );
                self.assign(target, &combined, span)
            }
            _ => {
                self.err(
                    Diagnostic::new(
                        &E0417,
                        format!("`{op}=` needs a variable, field or simple receiver"),
                    )
                    .at(target.span)
                    .help("assign the receiver to a local first"),
                );
                Self::error(span)
            }
        }
    }

    fn multi_assign(&mut self, targets: &[ast::Expr], values: &[ast::Expr], span: Span) -> Expr {
        if values.len() == 1 && targets.len() > 1 {
            return self.unpack_tuple(targets, &values[0], span);
        }
        if values.len() != targets.len() {
            self.err(
                Diagnostic::new(
                    &E0403,
                    format!("{} names but {} values", targets.len(), values.len()),
                )
                .at(span),
            );
            return Self::error(span);
        }
        // Evaluate every value first, so `a, b = b, a` swaps.
        let mut out = Vec::new();
        let mut temps = Vec::new();
        for v in values {
            let x = self.expr(v, Want::Value(None));
            let ty = x.ty;
            let tmp = self.temp(ty, v.span);
            out.push(ex(ExprKind::Assign(tmp, Box::new(x)), ty, v.span));
            temps.push((tmp, ty, v.span));
        }
        for (t, (tmp, ty, vspan)) in targets.iter().zip(temps) {
            let read = TypedRead {
                local: tmp,
                ty,
                span: vspan,
            };
            out.push(self.assign_typed(t, read));
        }
        let nil = self.prim(Prim::Nil);
        out.push(ex(ExprKind::Nil, nil, span));
        ex(ExprKind::Block(out), nil, span)
    }

    /// `a, b = t`: each name gets its value of the tuple `t`, which is moved
    /// into a temporary first.
    fn unpack_tuple(&mut self, targets: &[ast::Expr], value: &ast::Expr, span: Span) -> Expr {
        let x = self.expr(value, Want::Value(None));
        let ty = x.ty;
        if ty == Ty::Error {
            // The names still exist, so their uses don't add errors.
            for t in targets {
                if let AK::Ident(name) = &t.kind
                    && self.local(name).is_none()
                {
                    self.declare(name, Ty::Error, t.span);
                }
            }
            return Self::error(span);
        }
        let n = targets.len();
        if self.ck.tuple_arity(ty) != Some(n) {
            let shown = self.name(ty);
            self.err(
                Diagnostic::new(
                    &E0403,
                    format!("can't unpack {shown} into {n} names: it isn't a tuple of {n} values"),
                )
                .at(value.span),
            );
            return Self::error(span);
        }
        let elems = self.ck.prog.head(ty).map(|h| h.1).unwrap_or_default();
        let tuple = self.temp(ty, value.span);
        let mut out = vec![ex(ExprKind::Assign(tuple, Box::new(x)), ty, value.span)];
        for (i, (t, ety)) in targets.iter().zip(elems).enumerate() {
            let tmp = self.temp(ety, t.span);
            let field = ex(
                ExprKind::Field {
                    recv: Box::new(ex(ExprKind::Local(tuple), ty, value.span)),
                    index: i,
                },
                ety,
                t.span,
            );
            out.push(ex(ExprKind::Assign(tmp, Box::new(field)), ety, t.span));
            let read = TypedRead {
                local: tmp,
                ty: ety,
                span: t.span,
            };
            out.push(self.assign_typed(t, read));
        }
        let nil = self.prim(Prim::Nil);
        out.push(ex(ExprKind::Nil, nil, span));
        ex(ExprKind::Block(out), nil, span)
    }

    /// Assigns an already-checked temporary to a target (for multiple assignment).
    fn assign_typed(&mut self, target: &ast::Expr, read: TypedRead) -> Expr {
        let value = ex(ExprKind::Local(read.local), read.ty, read.span);
        match &target.kind {
            AK::Ident(name) => match self.local(name) {
                Some(id) => {
                    let ty = self.locals[id.0 as usize].ty;
                    let v = self.coerce(value, ty, &format!("`{name}`"));
                    ex(ExprKind::Assign(id, Box::new(v)), ty, target.span)
                }
                None => {
                    let id = self.declare(name, read.ty, target.span);
                    ex(ExprKind::Assign(id, Box::new(value)), read.ty, target.span)
                }
            },
            AK::Field(name) => match self.field_target(None, name, target.span) {
                Ok((recv, t)) => match self.field_index(t, name) {
                    Some(i) => {
                        let ty = self.field_ty(recv.ty, t, i);
                        let v = self.coerce(value, ty, &format!("`@{name}`"));
                        ex(
                            ExprKind::SetField {
                                recv: Box::new(recv),
                                index: i,
                                value: Box::new(v),
                            },
                            ty,
                            target.span,
                        )
                    }
                    None => self.unknown_field(t, name, target.span),
                },
                Err(e) => e,
            },
            _ => self.unsupported(
                target.span,
                "this kind of target in a multiple assignment",
                "M6",
            ),
        }
    }
}

struct TypedRead {
    local: LocalId,
    ty: Ty,
    span: Span,
}

impl<'a> Checker<'a> {
    /// Resolves a path used as a value or receiver; like `resolve_path` but
    /// reports unknown names as E0401-style "unknown name" when the path is
    /// a single lowercase-free constant.
    pub fn resolve_path_value(&mut self, path: &ast::Path, scope: Scope) -> Option<Item> {
        self.resolve_path_as(path, scope, true)
    }
}

/// A type written where the parser saw a value: a name (`Int64`), a
/// generic (`Array(Int64)`) or a tuple of them (`{Char, Char}`).
fn expr_as_type(e: &ast::Expr) -> Option<ast::Type> {
    let kind = match &e.kind {
        AK::Path(p) => ast::TypeKind::Named {
            path: p.clone(),
            args: Vec::new(),
        },
        AK::Tuple(elems) => {
            ast::TypeKind::Tuple(elems.iter().map(expr_as_type).collect::<Option<Vec<_>>>()?)
        }
        AK::Int(text) => ast::TypeKind::Int(text.clone()),
        // `StaticArray(UInt8, 16)` as an argument, read as a call.
        AK::Call {
            recv,
            name,
            args,
            block: None,
            ..
        } if name.text.starts_with(|c: char| c.is_ascii_uppercase()) => {
            let mut path = match recv.as_deref().map(|r| &r.kind) {
                None => ast::Path {
                    global: false,
                    names: Vec::new(),
                    span: name.span,
                },
                Some(AK::Path(p)) => p.clone(),
                Some(_) => return None,
            };
            path.names.push(name.clone());
            let args = args
                .iter()
                .map(|a| match a {
                    ast::Arg::Pos(x) => expr_as_type(x),
                    ast::Arg::Type(t) => Some(t.clone()),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            ast::TypeKind::Named { path, args }
        }
        AK::Unary {
            op: ast::UnOp::Neg,
            expr,
        } if matches!(&expr.kind, AK::Int(_)) => {
            let AK::Int(text) = &expr.kind else {
                unreachable!("checked")
            };
            ast::TypeKind::Int(format!("-{text}"))
        }
        _ => return None,
    };
    Some(ast::Type { kind, span: e.span })
}

/// A pattern written as a type, as in `in Array(String)`'s arguments:
/// `String`, `Hash(String, Int64)`, `{Int32, Int32}`.
fn pattern_as_type(p: &ast::Pattern) -> Option<ast::Type> {
    let kind = match &p.kind {
        ast::PatternKind::Path(path) => ast::TypeKind::Named {
            path: path.clone(),
            args: Vec::new(),
        },
        ast::PatternKind::Destructure { path, fields } => {
            if fields.iter().any(|(l, _)| l.is_some()) {
                return None;
            }
            ast::TypeKind::Named {
                path: path.clone(),
                args: fields
                    .iter()
                    .map(|(_, f)| pattern_as_type(f))
                    .collect::<Option<Vec<_>>>()?,
            }
        }
        ast::PatternKind::Tuple(ps) => {
            ast::TypeKind::Tuple(ps.iter().map(pattern_as_type).collect::<Option<Vec<_>>>()?)
        }
        _ => return None,
    };
    Some(ast::Type { kind, span: p.span })
}

/// A name Ruby, say, gives a method that Rain spells differently, as
/// Rain spells it.
fn other_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "to_i" => "to_i64",
        "to_f" => "to_f64",
        "to_u" => "to_u64",
        "length" | "len" => "size",
        "to_str" => "to_s",
        "include?" => "includes?",
        "key?" => "has_key?",
        "start_with?" => "starts_with?",
        "end_with?" => "ends_with?",
        "to_bytes" | "to_slice" => "bytes",
        _ => return None,
    })
}

/// A type's name as words: `StaticArray` is "static array".
fn words(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push(' ');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether a branch's value is the literal `nil` (SPEC §6, Q17).
fn ends_in_nil(block: &[ast::Expr]) -> bool {
    matches!(block.last().map(|e| &e.kind), Some(AK::Nil))
}
