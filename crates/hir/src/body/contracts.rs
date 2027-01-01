//! Contract clauses (SPEC §3, "Contracts"): `expects`, `ensures` and
//! `invariant`, checked in the scope of the function they guard, with what
//! each method inherits from the method it overrides or implements.
//!
//! A clause only tests: what it may change is logged as a `case` guard's
//! is (E0517), and what it narrows doesn't reach the body, since a `dev`
//! clause is left out of release builds. Capabilities are refused later,
//! once calls are lowered (E0912, the driver's capability pass).

use super::*;
use rain_diagnostics::codes::{E0517, E0518, E0519, E0520};
use rain_syntax::ast::ClauseKind;

/// While a clause is checked: what `old` and `result` may do there.
#[derive(Default)]
pub(super) struct ClauseState {
    /// The kind of clause being checked.
    pub kind: Option<ClauseKind>,
    /// The `old(...)` values made so far, in order.
    pub olds: Vec<(LocalId, Expr)>,
    /// Inside an `old(...)`'s argument.
    pub in_old: bool,
    /// The local `result` names, while `ensures` clauses are checked.
    pub result: Option<LocalId>,
}

/// Whether a method name says it may change its value and keep it (SPEC
/// §1.11): a `!` method, a setter, `<<` or `[]=` (an `into_` method uses
/// its value up).
fn changes_value(name: &str) -> bool {
    name.ends_with('!')
        || name == "<<"
        || name == "[]="
        || (name.ends_with('=') && !matches!(name, "==" | "!=" | "<=" | ">=" | "==="))
}

/// The clauses of one kind among `clauses` (`expects` also takes
/// `invariant`: a type's hidden invariant method checks them on entry).
fn of_kind(clauses: &[ast::Expr], ensures: bool) -> Vec<ast::Expr> {
    clauses
        .iter()
        .filter(|e| match &e.kind {
            AK::Contract(c) => (c.kind == ClauseKind::Ensures) == ensures,
            _ => false,
        })
        .cloned()
        .collect()
}

impl Checker<'_> {
    /// How a function is named in panic reports: `Account#withdraw!`,
    /// `Account.open`, `withdraw`.
    pub(crate) fn contract_name(&self, f: FuncId) -> String {
        let d = self.prog.func(f);
        match d.owner {
            Owner::Free => d.name.clone(),
            Owner::Instance(t) => format!("{}#{}", self.prog.ty(t).name, d.name),
            Owner::Class(t) => format!("{}.{}", self.prog.ty(t).name, d.name),
        }
    }

    fn parents_of(&self, f: FuncId) -> Vec<FuncId> {
        self.prog
            .contract_parents
            .get(&f)
            .cloned()
            .unwrap_or_default()
    }

    /// The groups of `expects` clauses a call of `f` must meet one of
    /// (see [`Contracts::expects`]), each clause with the function that
    /// declares it. `[[]]`: every call is accepted.
    fn expects_groups(&self, f: FuncId, depth: usize) -> Vec<Vec<(FuncId, ast::Expr)>> {
        let own: Vec<(FuncId, ast::Expr)> =
            of_kind(self.prog.contracts.get(&f).map_or(&[][..], |v| v), false)
                .into_iter()
                .map(|e| (f, e))
                .collect();
        let parents = self.parents_of(f);
        if parents.is_empty() || depth > 64 {
            return vec![own];
        }
        let mut groups: Vec<Vec<(FuncId, ast::Expr)>> = parents
            .iter()
            .flat_map(|p| self.expects_groups(*p, depth + 1))
            .collect();
        if groups.iter().any(Vec::is_empty) {
            return vec![Vec::new()];
        }
        if !own.is_empty() {
            groups.push(own);
        }
        groups
    }

    /// The `ensures` clauses (or, for an invariant method, the `invariant`
    /// clauses) `f` inherits, each with the function that declares it, in
    /// order, each once.
    fn inherited(&self, f: FuncId, ensures: bool) -> Vec<(FuncId, ast::Expr)> {
        let mut out = Vec::new();
        let mut seen = Vec::new();
        let mut todo = self.parents_of(f);
        while let Some(p) = todo.pop() {
            if seen.contains(&p) || seen.len() > 256 {
                continue;
            }
            seen.push(p);
            let own = of_kind(self.prog.contracts.get(&p).map_or(&[][..], |v| v), ensures);
            out.extend(own.into_iter().map(|e| (p, e)));
            todo.extend(self.parents_of(p));
        }
        out
    }
}

impl<'c, 'a> Cx<'c, 'a> {
    /// Checks the contract of function `id`, whose own clauses are `own`,
    /// once its parameters are declared and before its body. `ret` is its
    /// return type if written (for `result`).
    pub(super) fn check_contract(
        &mut self,
        id: FuncId,
        own: &[ast::Expr],
        ret: Option<Ty>,
        yields: bool,
    ) -> Option<Box<Contracts>> {
        let f = self.ck.prog.func(id).clone();
        let invariant = match f.owner {
            Owner::Instance(t) => self.ck.prog.invariants.get(&t).copied(),
            _ => None,
        };
        let is_invariant_fn = invariant == Some(id);
        // A public method that may change its value checks the type's
        // invariant when it returns (private helpers may break it while
        // they work).
        let checks_invariant = invariant.filter(|_| {
            !is_invariant_fn
                && !f.private
                && !f.private_drop
                && f.name != "finalize"
                && changes_value(&f.name)
        });
        let parents = self.ck.parents_of(id);
        let has_own = !own.is_empty();
        if !has_own && parents.is_empty() && checks_invariant.is_none() {
            return None;
        }
        if yields {
            if !has_own {
                return None;
            }
            self.err(
                Diagnostic::new(
                    &E0520,
                    "a method that takes a block can't have contract clauses yet",
                )
                .at(own[0].span)
                .help("it runs inlined at each call; check its arguments with `assert` in the body for now (SPEC §3, \"Contracts\")"),
            );
            return None;
        }
        let who = self.ck.contract_name(id);
        let dev_drop = self.ck.prog.contracts_dev_only.contains(&f.drop);
        let mut out = Contracts {
            invariant: checks_invariant,
            ..Contracts::default()
        };
        // `expects` (or a type's invariant, in its hidden method).
        if is_invariant_fn {
            let mut all = self.ck.inherited(id, false);
            all.extend(of_kind(own, false).into_iter().map(|e| (id, e)));
            let group: Vec<Clause> = all
                .iter()
                .filter_map(|(p, e)| self.clause_from(id, *p, e, &who, dev_drop))
                .collect();
            if !group.is_empty() {
                out.expects.push(group);
            }
        } else {
            let own_expects = of_kind(own, false);
            let groups: Vec<Vec<(FuncId, ast::Expr)>> = if parents.is_empty() {
                vec![own_expects.iter().map(|e| (id, e.clone())).collect()]
            } else {
                let mut gs: Vec<Vec<(FuncId, ast::Expr)>> = parents
                    .iter()
                    .flat_map(|p| self.ck.expects_groups(*p, 0))
                    .collect();
                if gs.iter().any(Vec::is_empty) {
                    if let Some(first) = own_expects.first() {
                        let pn = self.ck.contract_name(parents[0]);
                        self.err(
                            Diagnostic::new(
                                &E0519,
                                format!("`{who}` adds `expects`, but callers of `{pn}` may pass anything"),
                            )
                            .at(first.span)
                            .help(format!("an override accepts every call its parent does (SPEC §3, \"Contracts\"): put the clause on `{pn}`, or remove it")),
                        );
                    }
                    Vec::new()
                } else {
                    if !own_expects.is_empty() {
                        gs.push(own_expects.iter().map(|e| (id, e.clone())).collect());
                    }
                    gs
                }
            };
            for g in groups {
                let checked: Vec<Clause> = g
                    .iter()
                    .filter_map(|(p, e)| self.clause_from(id, *p, e, &who, dev_drop))
                    .collect();
                if !checked.is_empty() {
                    out.expects.push(checked);
                }
            }
        }
        // `ensures`, with `result` and `old(...)`.
        let mut ensures = self.ck.inherited(id, true);
        ensures.extend(of_kind(own, true).into_iter().map(|e| (id, e)));
        if !ensures.is_empty() {
            let nil = self.prim(Prim::Nil);
            let names = self.names.len();
            let result = match ret {
                Some(t) if t != nil && t != Ty::Error => Some(self.declare("result", t, f.span)),
                _ => None,
            };
            self.clause.result = result;
            for (p, e) in &ensures {
                if let Some(c) = self.clause_from(id, *p, e, &who, dev_drop) {
                    out.ensures.push(c);
                }
            }
            self.clause.result = None;
            self.names.truncate(names);
            out.result = result;
            out.olds = std::mem::take(&mut self.clause.olds);
        }
        let empty = out.expects.is_empty() && out.ensures.is_empty() && out.invariant.is_none();
        (!empty).then(|| Box::new(out))
    }

    /// Checks clause `e`, declared by function `from`, in function `id`'s
    /// scope: a parent's parameter names stand for this function's
    /// parameters in the same places.
    fn clause_from(
        &mut self,
        id: FuncId,
        from: FuncId,
        e: &ast::Expr,
        who: &str,
        dev_drop: bool,
    ) -> Option<Clause> {
        let names = self.names.len();
        if from != id {
            let mine = self.ck.prog.func(id).params.len();
            let theirs: Vec<String> = self
                .ck
                .prog
                .func(from)
                .params
                .iter()
                .map(|p| p.name.clone())
                .collect();
            for (i, n) in theirs.into_iter().enumerate().take(mine) {
                self.names.push((n, LocalId(i as u32)));
            }
            // `result` stays this function's.
            if let Some(r) = self.clause.result {
                self.names.push(("result".into(), r));
            }
        }
        let inherited = (from != id).then(|| self.ck.contract_name(from));
        let c = self.clause(e, who, inherited.as_deref(), dev_drop);
        self.names.truncate(names);
        c
    }

    /// One clause, checked: a `Bool` condition that changes nothing.
    fn clause(
        &mut self,
        e: &ast::Expr,
        who: &str,
        inherited: Option<&str>,
        dev_drop: bool,
    ) -> Option<Clause> {
        let AK::Contract(c) = &e.kind else {
            return None;
        };
        let narrow = self.narrow.clone();
        let outer = self.guard_changes.replace(Vec::new());
        let saved = self.clause.kind.replace(c.kind);
        let cond = self.cond(&c.cond);
        self.clause.kind = saved;
        let log = std::mem::replace(&mut self.guard_changes, outer).unwrap_or_default();
        // What a clause proves doesn't reach the body: release builds may
        // leave the clause out.
        self.narrow = narrow;
        if let Some((_, at)) = log.first() {
            let mut d = Diagnostic::new(
                &E0517,
                format!("this `{}` clause may change a value", c.kind.text()),
            )
            .at(c.cond.span);
            if *at != c.cond.span {
                d = d.secondary(*at, "this may change it");
            }
            self.err(d.help(
                "a contract only tests: read the values, without `!` methods, setters, `mut` arguments or assignments (SPEC §3, \"Contracts\")",
            ));
        }
        if let Some(outer) = &mut self.guard_changes {
            outer.extend(log);
        }
        let message = c.message.as_ref().and_then(|m| match &m.kind {
            AK::Str(lit) => Some(
                lit.parts
                    .iter()
                    .map(|p| match p {
                        ast::StrPart::Text(t) => t.as_str(),
                        ast::StrPart::Interp(_) => "",
                    })
                    .collect::<String>(),
            ),
            _ => None,
        });
        let text = c.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut clause = format!("`{text}`");
        if let Some(m) = &message {
            clause.push_str(&format!(" ({m})"));
        }
        if let Some(p) = inherited {
            clause.push_str(&format!(", from `{p}`"));
        }
        let report = match c.kind {
            ClauseKind::Expects => {
                format!("`{who}` expects {clause}: the call below broke it")
            }
            ClauseKind::Ensures => format!("`{who}` ensures {clause}: `{who}` broke it"),
            ClauseKind::Invariant => {
                let t = who.split('#').next().unwrap_or(who);
                format!("`{t}`'s invariant {clause} doesn't hold: the call below broke it")
            }
        };
        Some(Clause {
            kind: c.kind,
            dev: c.dev || dev_drop,
            cond,
            report,
            span: e.span,
        })
    }

    /// `old(value)` in a clause: the value as it was on entry, kept in a
    /// local of its own (SPEC §3, "Contracts").
    pub(super) fn old_value(&mut self, args: &[ast::Arg], span: Span) -> Expr {
        let problem = if self.clause.kind != Some(ClauseKind::Ensures) {
            Some(
                "`old` reads a value as it was when the method was called, so it's only in `ensures` clauses",
            )
        } else if self.clause.in_old {
            Some("`old` can't be inside another `old`")
        } else {
            None
        };
        let value = match args {
            [ast::Arg::Pos(e)] => e,
            _ => {
                self.err(
                    Diagnostic::new(&E0518, "`old` takes one value: `old(items.size)`").at(span),
                );
                return Self::error(span);
            }
        };
        if let Some(p) = problem {
            self.err(Diagnostic::new(&E0518, p).at(span));
            return Self::error(span);
        }
        fn reads_result(e: &ast::Expr) -> bool {
            matches!(&e.kind, AK::Ident(n) if n == "result")
                || matches!(&e.kind, AK::Call { recv: None, name, args, .. } if name.text == "result" && args.is_empty())
                || e.children().into_iter().any(reads_result)
        }
        if self.clause.result.is_some() && reads_result(value) {
            self.err(
                Diagnostic::new(
                    &E0518,
                    "`old` can't read `result`: there's no result yet when the method is called",
                )
                .at(value.span),
            );
            return Self::error(span);
        }
        // `result` doesn't exist yet on entry.
        let hidden = self.clause.result.and_then(|r| {
            let i = self
                .names
                .iter()
                .rposition(|(n, id)| n == "result" && *id == r)?;
            self.names[i].0 = "%result".into();
            Some(i)
        });
        self.clause.in_old = true;
        let v = self.expr(value, Want::Value(None));
        self.clause.in_old = false;
        if let Some(i) = hidden {
            self.names[i].0 = "result".into();
        }
        let explicit_clone = matches!(&value.kind, AK::Call { recv: Some(_), name, args, .. }
            if name.text == "clone" && args.is_empty());
        let copy = |t: &Ty, prog: &Program| match t {
            Ty::Named(id) => prog.ty(*id).is_copy,
            Ty::Union(u) => prog.unions[u.0 as usize]
                .iter()
                .all(|m| matches!(m, Ty::Named(id) if prog.ty(*id).is_copy)),
            Ty::Error | Ty::Never => true,
            _ => false,
        };
        if !explicit_clone && !copy(&v.ty, &self.ck.prog) {
            let tn = self.ck.prog.ty_name(v.ty);
            self.err(
                Diagnostic::new(
                    &E0518,
                    format!("`old` keeps a copy, and {tn} isn't a copy type"),
                )
                .at(value.span)
                .help("keep only what the clause compares (`old(items.size)`), or copy it explicitly with `.clone` (SPEC §3, \"Contracts\")"),
            );
        }
        let n = self.clause.olds.len();
        let ty = v.ty;
        let local = self.declare(&format!("%old{n}"), ty, span);
        self.clause.olds.push((local, v));
        self.read_local(local, span)
    }
}

/// An `invariant` in a module, enum or interface body (E0520), or one of
/// the clauses only a method has.
pub(crate) fn misplaced_invariant(kind: &str, span: Span) -> Diagnostic {
    Diagnostic::new(
        &E0520,
        format!("an `invariant` can't go in {kind}"),
    )
    .at(span)
    .help("put it in a struct or class body: a module has no values, and an interface's values are other types', which state their own (SPEC §3, \"Contracts\")")
}
