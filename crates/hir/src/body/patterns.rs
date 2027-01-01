//! `case ... in` (SPEC §6): patterns, nested to any depth, guards, tuple
//! patterns, and coverage. Each arm becomes a test (the subject's member,
//! then each nested part's member and values, then the guard) and the
//! names it binds; the arms make an `if` chain. Coverage is checked the
//! way Rust and OCaml check it (Maranget's usefulness algorithm): a `case`
//! without `else` must match every value, and an arm that can't match
//! anything the arms above don't is an error.

use super::*;

/// A pattern as coverage sees it, relative to the type of the value it's
/// matched against (see [`Ctors`]).
#[derive(Clone, Debug)]
enum MPat {
    /// Matches anything.
    Wild,
    /// Constructor `i` of the value's type and patterns for its parts.
    Ctor(usize, Vec<MPat>),
    /// A literal of a type with too many values to list (numbers,
    /// strings): never covers its type.
    Lit(String),
    /// Any of these: a type pattern that covers several members.
    Or(Vec<MPat>),
}

#[derive(Clone, Copy, PartialEq)]
enum CtorKind {
    /// An enum's variants; parts are the variant's fields.
    Enum,
    /// A union's members (or an abstract class's subclasses); one part,
    /// the member itself.
    Union,
    /// `true` and `false`.
    Bool,
    /// A struct or class, or `nil`: one constructor, its fields.
    Single,
    /// A tuple: one constructor, its values.
    Tuple,
}

/// The constructors of a type, for coverage. Types with too many values to
/// list (numbers, strings, and anything not destructured) have none.
struct Ctors {
    kind: CtorKind,
    /// As a pattern writes each one.
    names: Vec<String>,
    /// The types of each one's parts.
    args: Vec<Vec<Ty>>,
}

/// What a nested pattern needs: its tests in order (each part's member
/// before anything that reads inside it) and the names it binds.
#[derive(Default)]
struct Sub<'p> {
    tests: Vec<Expr>,
    binds: Vec<(&'p ast::Name, Expr)>,
    poisoned: Vec<&'p ast::Name>,
    /// An error was reported: the arm counts as covering everything, so
    /// coverage doesn't report again.
    broken: bool,
}

/// One alternative of an arm on a single subject.
struct Alt<'p> {
    /// Members of the subject's current type it takes.
    idx: Vec<usize>,
    wildcard: bool,
    /// Field values to compare (`Circle(r: 0.0)`, or the whole subject for
    /// `in 0`).
    conds: Vec<(Option<usize>, &'p ast::Expr)>,
    /// Field patterns that test more than a value (`Draw(Circle(r), _)`).
    nested: Vec<(usize, &'p ast::Pattern)>,
    /// What coverage sees: a whole pattern, or a destructured member with
    /// its fields' patterns.
    mpat: MPat,
    destructured: Option<(Ty, Vec<MPat>)>,
}

/// A finished arm: its tag test (none when it takes everything left), the
/// statements that bind its names (lent snapshots of the subject's parts),
/// its guard (if any), its body, and its span. A guarded arm binds once:
/// the binds dominate both the guard and the body (`[binds; if guard {
/// body } else { rest }]`), so a snapshot is taken at the match and the
/// guard can't change the subject without E0313 (the body no longer
/// re-reads the subject after the guard).
type ArmOut = (Option<Expr>, Vec<Expr>, Option<Expr>, Expr, Span);

fn and(b: Ty, l: Option<Expr>, r: Expr, span: Span) -> Option<Expr> {
    Some(match l {
        Some(l) => ex(ExprKind::And(Box::new(l), Box::new(r)), b, span),
        None => r,
    })
}

/// Rows whose first pattern is an `Or` become one row per alternative.
fn expand_heads(rows: &[Vec<MPat>]) -> Vec<Vec<MPat>> {
    let mut out = Vec::new();
    for r in rows {
        match r.first() {
            Some(MPat::Or(alts)) => {
                let more: Vec<Vec<MPat>> = alts
                    .iter()
                    .map(|a| {
                        let mut row = vec![a.clone()];
                        row.extend(r[1..].iter().cloned());
                        row
                    })
                    .collect();
                out.extend(expand_heads(&more));
            }
            _ => out.push(r.clone()),
        }
    }
    out
}

/// Rows for values built with constructor `c` of `arity` parts.
fn specialize(rows: &[Vec<MPat>], c: usize, arity: usize) -> Vec<Vec<MPat>> {
    rows.iter()
        .filter_map(|r| {
            let mut out = match &r[0] {
                MPat::Ctor(k, args) if *k == c => args.clone(),
                MPat::Wild => vec![MPat::Wild; arity],
                _ => return None,
            };
            out.extend(r[1..].iter().cloned());
            Some(out)
        })
        .collect()
}

/// Rows for the literal `key`.
fn specialize_lit(rows: &[Vec<MPat>], key: &str) -> Vec<Vec<MPat>> {
    rows.iter()
        .filter(|r| matches!(&r[0], MPat::Wild) || matches!(&r[0], MPat::Lit(k) if k == key))
        .map(|r| r[1..].to_vec())
        .collect()
}

/// Rows for a value none of the first column's constructors match.
fn default_rows(rows: &[Vec<MPat>]) -> Vec<Vec<MPat>> {
    rows.iter()
        .filter(|r| matches!(&r[0], MPat::Wild))
        .map(|r| r[1..].to_vec())
        .collect()
}

/// The constructors the first column names, and whether it has literals.
fn heads(rows: &[Vec<MPat>]) -> (Vec<usize>, bool) {
    let mut cs = Vec::new();
    let mut lit = false;
    for r in rows {
        match &r[0] {
            MPat::Ctor(c, _) if !cs.contains(c) => cs.push(*c),
            MPat::Lit(_) => lit = true,
            _ => {}
        }
    }
    (cs, lit)
}

impl<'c, 'a> Cx<'c, 'a> {
    /// `case x in ... end` (SPEC §6).
    pub(super) fn case_in(
        &mut self,
        subject: &ast::Expr,
        arms: &[ast::InArm],
        els: Option<&[ast::Expr]>,
        want: Want,
        span: Span,
    ) -> Expr {
        if let AK::Tuple(elems) = &subject.kind {
            return self.case_in_values(elems, subject.span, arms, els, want, span);
        }
        let b = self.prim(Prim::Bool);
        let nil = self.prim(Prim::Nil);
        // The subject: a local is narrowed in place; anything else goes
        // into a temporary first.
        // A place subject (`case @field`) is narrowed in each arm too, as
        // `if @field.is_a?(T)` narrows it.
        let mut place_key: Option<NKey> = None;
        // What a guard must not change (E0511): the subject, and the place
        // it was read from.
        let mut guarded: Vec<NKey> = Vec::new();
        let (setup, id) = match &subject.kind {
            AK::Ident(n) if self.local(n).is_some() => (None, self.local(n).expect("local")),
            // `case r = parse(s)`: the variable it assigns is narrowed.
            AK::Assign { target, .. } if matches!(&target.kind, AK::Ident(_)) => {
                let AK::Ident(n) = &target.kind else {
                    unreachable!()
                };
                let v = self.expr(subject, Want::Discard);
                match self.local(n) {
                    Some(id) => (Some(v), id),
                    None => return Self::error(span),
                }
            }
            _ => {
                let v = self.expr(subject, Want::Value(None));
                let (ty, s) = (v.ty, v.span);
                // A place (`self`, a field) is lent to the temporary, as a
                // pattern's names are, rather than moved out.
                let place = self.is_place(&v);
                if place && let Some(k) = self.key_of(&v) {
                    guarded.push(k);
                }
                if place && self.ck.prog.is_union(ty) && self.ck.prog.enum_of(ty).is_none() {
                    place_key = self.key_of(&v);
                }
                let tmp = self.temp(ty, s);
                if place {
                    self.locals[tmp.0 as usize].pattern = true;
                }
                (Some(ex(ExprKind::Assign(tmp, Box::new(v)), ty, s)), tmp)
            }
        };
        let declared = self.locals[id.0 as usize].ty;
        if declared == Ty::Error {
            return Self::error(span);
        }
        let before = self.narrow.clone();
        // The type coverage is checked against: the subject as it is when
        // the `case` starts.
        let t0 = self
            .narrow
            .get(&NKey::local(id))
            .copied()
            .unwrap_or(declared);
        let mut rows: Vec<Vec<MPat>> = Vec::new();
        let mut any_broken = false;
        let mut tests: Vec<ArmOut> = Vec::new();
        guarded.push(NKey::local(id));
        let mut guarded_last = false;
        let mut states = Vec::new();
        let mut expected = want.expected();
        let nil_join = nil_join(want, arms, els);
        for arm in arms {
            let current = self
                .narrow
                .get(&NKey::local(id))
                .copied()
                .unwrap_or(declared);
            let members = self.ck.prog.union_members(current);
            let single = arm.patterns.len() == 1;
            let enum_subject = self
                .enum_among(current)
                .or_else(|| self.enum_among(declared));
            let mut binds: Vec<(&ast::Name, Option<usize>)> = Vec::new();
            let mut nested_binds: Vec<(&ast::Name, Expr)> = Vec::new();
            // Names a wrong pattern meant to bind: declared with no type, so
            // their uses don't report again.
            let mut poisoned: Vec<&ast::Name> = Vec::new();
            let mut broken = false;
            let mut alts: Vec<Alt> = Vec::new();
            for p in &arm.patterns {
                let mut alt = Alt {
                    idx: Vec::new(),
                    wildcard: false,
                    conds: Vec::new(),
                    nested: Vec::new(),
                    mpat: MPat::Wild,
                    destructured: None,
                };
                match &p.kind {
                    ast::PatternKind::Wildcard => alt.wildcard = true,
                    ast::PatternKind::Bind(n) => {
                        alt.wildcard = true;
                        if single {
                            binds.push((n, None));
                        } else {
                            self.alternative_binds(p.span, &mut poisoned, n);
                        }
                    }
                    ast::PatternKind::Literal(lit) if matches!(lit.kind, AK::Nil) => {
                        match members.iter().position(|m| *m == nil) {
                            Some(i) => {
                                alt.idx.push(i);
                                alt.mpat = self.pat_for(t0, nil, None);
                            }
                            None => {
                                self.useless_pattern(p.span, current, "nil");
                                broken = true;
                            }
                        }
                    }
                    ast::PatternKind::Literal(lit) => {
                        if self.ck.prog.is_union(current) {
                            self.unsupported(
                                p.span,
                                "value patterns on a union (narrow it with a type pattern first)",
                                "a later milestone",
                            );
                            broken = true;
                        } else {
                            alt.wildcard = true;
                            alt.conds.push((None, lit));
                            alt.mpat = self.lit_mpat(current, lit);
                        }
                    }
                    ast::PatternKind::Path(path) => {
                        match self.pattern_type(path, enum_subject, &members, p.span) {
                            Some(target) => {
                                let found = self.pattern_members(target, &members, current, p.span);
                                if found.is_empty() {
                                    broken = true;
                                }
                                alt.mpat = MPat::Or(
                                    found
                                        .iter()
                                        .map(|&i| self.pat_for(t0, members[i], None))
                                        .collect(),
                                );
                                alt.idx = found;
                            }
                            None => broken = true,
                        }
                    }
                    ast::PatternKind::Destructure { path, fields }
                        if self.is_generic_type_pattern(path, fields, &members, p.span) =>
                    {
                        let target = self
                            .generic_type_pattern(path, fields, &members, p.span)
                            .expect("checked by the guard");
                        let found = self.pattern_members(target, &members, current, p.span);
                        if found.is_empty() {
                            broken = true;
                        }
                        alt.mpat = MPat::Or(
                            found
                                .iter()
                                .map(|&i| self.pat_for(t0, members[i], None))
                                .collect(),
                        );
                        alt.idx = found;
                    }
                    ast::PatternKind::Destructure { path, fields } => {
                        match self.pattern_type(path, enum_subject, &members, p.span) {
                            Some(target) => {
                                let fields = fields.iter().map(|(l, f)| (l.as_ref(), f)).collect();
                                let ok = self.alt_fields(
                                    &mut alt,
                                    target,
                                    fields,
                                    &members,
                                    current,
                                    single,
                                    &mut binds,
                                    &mut poisoned,
                                    p.span,
                                );
                                broken |= !ok;
                            }
                            None => broken = true,
                        }
                    }
                    ast::PatternKind::Tuple(ps) => {
                        if self.tuple_size(current) == Some(ps.len()) {
                            let fields = ps.iter().map(|f| (None, f)).collect();
                            let ok = self.alt_fields(
                                &mut alt,
                                current,
                                fields,
                                &members,
                                current,
                                single,
                                &mut binds,
                                &mut poisoned,
                                p.span,
                            );
                            broken |= !ok;
                        } else {
                            let tn = self.name(current);
                            self.err(
                                Diagnostic::new(
                                    &E0508,
                                    format!("this is {tn}, not a tuple of {} values", ps.len()),
                                )
                                .at(p.span),
                            );
                            broken = true;
                        }
                    }
                }
                alts.push(alt);
            }
            let mut idx: Vec<usize> = alts.iter().flat_map(|a| a.idx.iter().copied()).collect();
            idx.sort_unstable();
            idx.dedup();
            if alts.iter().any(|a| a.wildcard) {
                idx = (0..members.len()).collect();
            }
            let mut test = self.tag_test(id, &idx, &members, declared, arm.span);
            let yes: Vec<Ty> = idx.iter().map(|&i| members[i]).collect();
            let yes = self.ck.prog.union_of(yes);
            // Whether the arm can fail for a value of a member it names: then
            // it doesn't narrow the subject for the arms after it.
            let mut refutable = arm.guard.is_some();
            // Each alternative's values and nested patterns, read with the
            // subject narrowed to its member (after its tag test, which `&&`
            // evaluates first).
            if alts
                .iter()
                .any(|a| !a.conds.is_empty() || !a.nested.is_empty())
            {
                let several = alts.len() > 1;
                let mut any: Option<Option<Expr>> = None;
                for alt in &mut alts {
                    let aidx: Vec<usize> = if alt.wildcard {
                        (0..members.len()).collect()
                    } else {
                        alt.idx.clone()
                    };
                    let mut t = if several {
                        self.tag_test(id, &aidx, &members, declared, arm.span)
                    } else {
                        None
                    };
                    if !alt.conds.is_empty() || !alt.nested.is_empty() {
                        refutable |= !alt.conds.is_empty();
                        let outer = self.narrow.clone();
                        let ayes: Vec<Ty> = aidx.iter().map(|&i| members[i]).collect();
                        let ayes = self.ck.prog.union_of(ayes);
                        self.apply(&vec![(NKey::local(id), ayes)]);
                        for (fi, lit) in std::mem::take(&mut alt.conds) {
                            let part = self.subject_part(id, fi, arm.span);
                            let c = self.compare_lit(part, lit);
                            t = and(b, t, c, arm.span);
                        }
                        for (fi, fp) in std::mem::take(&mut alt.nested) {
                            let part = self.subject_part(id, Some(fi), fp.span);
                            let fty = part.ty;
                            let mut sub = Sub::default();
                            let mp = self.sub_pattern(part, fp, single, &mut sub);
                            for e in sub.tests {
                                t = and(b, t, e, fp.span);
                            }
                            nested_binds.extend(sub.binds);
                            poisoned.extend(sub.poisoned);
                            broken |= sub.broken;
                            if !sub.broken && !self.irrefutable(&mp, fty) {
                                refutable = true;
                            }
                            if let Some((_, fs)) = &mut alt.destructured {
                                fs[fi] = mp;
                            }
                        }
                        self.narrow = outer;
                    }
                    // `None` inside: this alternative needs no more than the
                    // arm's tag test.
                    any = Some(match (any, t) {
                        (Some(None), _) | (_, None) => None,
                        (None, Some(t)) => Some(t),
                        (Some(Some(a)), Some(t)) => {
                            Some(ex(ExprKind::Or(Box::new(a), Box::new(t)), b, arm.span))
                        }
                    });
                }
                if let Some(Some(c)) = any {
                    test = and(b, test, c, arm.span);
                }
            }
            // Coverage: what this arm matches, against the arms above.
            if broken {
                any_broken = true;
            } else {
                let pats: Vec<MPat> = alts
                    .iter()
                    .map(|a| match &a.destructured {
                        Some((m, fs)) => self.pat_for(t0, *m, Some(fs.clone())),
                        None => a.mpat.clone(),
                    })
                    .collect();
                let useful = pats
                    .iter()
                    .any(|q| self.useful(&rows, std::slice::from_ref(q), &[t0]));
                if !useful {
                    self.unreachable_arm(arm);
                }
                if arm.guard.is_none() {
                    rows.extend(pats.into_iter().map(|q| vec![q]));
                }
            }
            if broken {
                // Don't let a wrong arm narrow the arms after it.
                refutable = true;
            }
            let no: Vec<Ty> = (0..members.len())
                .filter(|i| refutable || !idx.contains(i))
                .map(|i| members[i])
                .collect();
            let no = self.ck.prog.union_of(no);
            let outer = self.narrow.clone();
            let mut facts = vec![(NKey::local(id), yes)];
            if let Some(k) = &place_key {
                facts.push((k.clone(), yes));
            }
            self.apply(&facts);
            // Bound names are lent parts of the subject (SPEC §6).
            let saved_names = self.names.len();
            let mut prologue = Vec::new();
            for (n, fi) in binds {
                let part = self.subject_part(id, fi, n.span);
                prologue.push(self.bind_part(n, part));
            }
            for (n, part) in nested_binds {
                prologue.push(self.bind_part(n, part));
            }
            for n in poisoned {
                if !self.names[saved_names..].iter().any(|(x, _)| *x == n.text) {
                    self.declare(&n.text, Ty::Error, n.span);
                }
            }
            let (guard, lost) = self.check_guard(arm.guard.as_deref(), &guarded, subject.span);
            let body = self.arm_body(arm, Vec::new(), want, &mut expected, nil_join);
            self.names.truncate(saved_names);
            states.push((body.ty != Ty::Never).then(|| self.narrow.clone()));
            self.narrow = outer;
            // What the guard changed stays changed for the arms after it.
            self.narrow.retain(|n, _| !lost.iter().any(|k| n.within(k)));
            if no == Ty::Never {
                self.narrow.insert(NKey::local(id), Ty::Never);
            } else {
                self.apply(&vec![(NKey::local(id), no)]);
            }
            guarded_last = arm.guard.is_some();
            tests.push((test, prologue, guard, body, arm.span));
        }
        let missing = self.witness(&rows, &[t0]);
        let els_body = self.case_else(
            els,
            missing.as_deref(),
            any_broken,
            t0,
            subject.span,
            span,
            want,
            &mut expected,
            &mut states,
            nil_join,
        );
        // Every value is matched: the last arm needs no test.
        if els.is_none()
            && missing.is_none()
            && !guarded_last
            && let Some(last) = tests.last_mut()
        {
            last.0 = None;
        }
        self.narrow = before;
        self.narrow = self.merge(states);
        let ty = match want {
            Want::Discard => nil,
            Want::Value(_) => expected.unwrap_or(nil),
        };
        let tests = self.join_nil_bodies(tests, ty, nil_join, nil);
        let result = self.chain(tests, els_body, ty, span, nil);
        match setup {
            Some(s) => ex(ExprKind::Block(vec![s, result]), ty, span),
            None => result,
        }
    }

    /// `case {a, b} in {0, _} ...`: each value matched where it is, lent,
    /// without building a tuple (SPEC §6). The values aren't narrowed.
    #[allow(clippy::too_many_arguments)]
    fn case_in_values(
        &mut self,
        elems: &[ast::Expr],
        subject_span: Span,
        arms: &[ast::InArm],
        els: Option<&[ast::Expr]>,
        want: Want,
        span: Span,
    ) -> Expr {
        let b = self.prim(Prim::Bool);
        let nil = self.prim(Prim::Nil);
        let mut setup = Vec::new();
        let mut ids = Vec::new();
        // What a guard must not change (E0511): the values, and the places
        // they were read from.
        let mut guarded: Vec<NKey> = Vec::new();
        for e in elems {
            match &e.kind {
                AK::Ident(n) if self.local(n).is_some() => ids.push(self.local(n).expect("local")),
                _ => {
                    let v = self.expr(e, Want::Value(None));
                    let (ty, s) = (v.ty, v.span);
                    let place = self.is_place(&v);
                    if place && let Some(k) = self.key_of(&v) {
                        guarded.push(k);
                    }
                    let tmp = self.temp(ty, s);
                    if place {
                        self.locals[tmp.0 as usize].pattern = true;
                    }
                    setup.push(ex(ExprKind::Assign(tmp, Box::new(v)), ty, s));
                    ids.push(tmp);
                }
            }
        }
        let tys: Vec<Ty> = ids
            .iter()
            .map(|id| {
                self.narrow
                    .get(&NKey::local(*id))
                    .copied()
                    .unwrap_or(self.locals[id.0 as usize].ty)
            })
            .collect();
        if tys.contains(&Ty::Error) {
            return Self::error(span);
        }
        let n = ids.len();
        let mut rows: Vec<Vec<MPat>> = Vec::new();
        let mut any_broken = false;
        let mut tests: Vec<ArmOut> = Vec::new();
        let mut guarded_last = false;
        let mut states = Vec::new();
        let mut expected = want.expected();
        let nil_join = nil_join(want, arms, els);
        let before = self.narrow.clone();
        for arm in arms {
            let single = arm.patterns.len() == 1;
            let mut sub = Sub::default();
            let mut alt_rows: Vec<Vec<MPat>> = Vec::new();
            let mut any: Option<Option<Expr>> = None;
            for p in &arm.patterns {
                let mut s = Sub::default();
                let row = match &p.kind {
                    ast::PatternKind::Wildcard => vec![MPat::Wild; n],
                    ast::PatternKind::Tuple(ps) if ps.len() == n => {
                        let mut row = Vec::new();
                        for (i, fp) in ps.iter().enumerate() {
                            let part = self.read_local(ids[i], fp.span);
                            row.push(self.sub_pattern(part, fp, single, &mut s));
                        }
                        row
                    }
                    _ => {
                        self.err(
                            Diagnostic::new(
                                &E0508,
                                format!("this `case` matches {n} values: write `in {{{}}}`", vec!["_"; n].join(", ")),
                            )
                            .at(p.span)
                            .help("each value is matched where it is, so there's no tuple to bind as a whole"),
                        );
                        s.broken = true;
                        vec![MPat::Wild; n]
                    }
                };
                let mut t: Option<Expr> = None;
                for e in std::mem::take(&mut s.tests) {
                    t = and(b, t, e, p.span);
                }
                any = Some(match (any, t) {
                    (Some(None), _) | (_, None) => None,
                    (None, Some(t)) => Some(t),
                    (Some(Some(a)), Some(t)) => {
                        Some(ex(ExprKind::Or(Box::new(a), Box::new(t)), b, arm.span))
                    }
                });
                sub.binds.extend(s.binds);
                sub.poisoned.extend(s.poisoned);
                sub.broken |= s.broken;
                alt_rows.push(row);
            }
            let test = any.flatten();
            if sub.broken {
                any_broken = true;
            } else {
                let useful = alt_rows.iter().any(|q| self.useful(&rows, q, &tys));
                if !useful {
                    self.unreachable_arm(arm);
                }
                if arm.guard.is_none() {
                    rows.extend(alt_rows);
                }
            }
            let saved_names = self.names.len();
            let mut prologue = Vec::new();
            for (nm, part) in std::mem::take(&mut sub.binds) {
                prologue.push(self.bind_part(nm, part));
            }
            for nm in std::mem::take(&mut sub.poisoned) {
                if !self.names[saved_names..].iter().any(|(x, _)| *x == nm.text) {
                    self.declare(&nm.text, Ty::Error, nm.span);
                }
            }
            let outer = self.narrow.clone();
            let mut guarded = guarded.clone();
            guarded.extend(ids.iter().map(|i| NKey::local(*i)));
            let (guard, lost) = self.check_guard(arm.guard.as_deref(), &guarded, subject_span);
            let body = self.arm_body(arm, Vec::new(), want, &mut expected, nil_join);
            self.names.truncate(saved_names);
            states.push((body.ty != Ty::Never).then(|| self.narrow.clone()));
            self.narrow = outer;
            self.narrow.retain(|n, _| !lost.iter().any(|k| n.within(k)));
            guarded_last = arm.guard.is_some();
            tests.push((test, prologue, guard, body, arm.span));
        }
        let missing = self.witness(&rows, &tys);
        let missing = missing.map(|w| vec![format!("{{{}}}", w.join(", "))]);
        let what = format!(
            "{{{}}}",
            tys.iter()
                .map(|t| self.name(*t))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let els_body = self.case_else_named(
            els,
            missing.as_deref(),
            any_broken,
            &what,
            subject_span,
            span,
            want,
            &mut expected,
            &mut states,
            nil_join,
        );
        if els.is_none()
            && missing.is_none()
            && !guarded_last
            && let Some(last) = tests.last_mut()
        {
            last.0 = None;
        }
        self.narrow = before;
        self.narrow = self.merge(states);
        let ty = match want {
            Want::Discard => nil,
            Want::Value(_) => expected.unwrap_or(nil),
        };
        let tests = self.join_nil_bodies(tests, ty, nil_join, nil);
        let result = self.chain(tests, els_body, ty, span, nil);
        if setup.is_empty() {
            result
        } else {
            setup.push(result);
            ex(ExprKind::Block(setup), ty, span)
        }
    }

    /// The `if` chain of a `case`'s arms, from the last backwards; an arm
    /// without a tag test ends it. Each arm runs its binds (lent snapshots)
    /// once, then — if guarded — the guard, falling through to the rest of
    /// the chain when the guard is false. Because the binds come before the
    /// guard in one block, the snapshot is taken at the match and E0313
    /// catches a guard that changes the subject (no re-read after it).
    fn chain(
        &mut self,
        tests: Vec<ArmOut>,
        els: Option<Expr>,
        ty: Ty,
        span: Span,
        nil: Ty,
    ) -> Expr {
        let mut chain = els;
        for (tag, mut binds, guard, body, s) in tests.into_iter().rev() {
            // What runs once the tag matches: bind, then the guard decides
            // between the body and the rest of the chain.
            let matched = match guard {
                Some(g) => {
                    let rest = chain.clone();
                    ex(
                        ExprKind::If {
                            cond: Box::new(g),
                            then: Box::new(body),
                            els: rest.map(Box::new),
                        },
                        ty,
                        s,
                    )
                }
                None => body,
            };
            let inner = if binds.is_empty() {
                matched
            } else {
                binds.push(matched);
                ex(ExprKind::Block(binds), ty, s)
            };
            chain = Some(match tag {
                Some(t) => ex(
                    ExprKind::If {
                        cond: Box::new(t),
                        then: Box::new(inner),
                        els: chain.map(Box::new),
                    },
                    ty,
                    s,
                ),
                None => inner,
            });
        }
        chain.unwrap_or_else(|| ex(ExprKind::Nil, nil, span))
    }

    /// An arm's body after the names it binds, coerced to the `case`'s type.
    fn arm_body(
        &mut self,
        arm: &ast::InArm,
        mut prologue: Vec<Expr>,
        want: Want,
        expected: &mut Option<Ty>,
        nil_join: bool,
    ) -> Expr {
        let body = self.block(
            &arm.body,
            match want {
                Want::Discard => Want::Discard,
                Want::Value(_) => Want::Value(*expected),
            },
            arm.span,
        );
        let body = if prologue.is_empty() {
            body
        } else {
            let (ty, s) = (body.ty, body.span);
            prologue.push(body);
            ex(ExprKind::Block(prologue), ty, s)
        };
        let body = match (want, *expected) {
            (Want::Value(_), Some(t)) => self.coerce(
                body,
                t,
                "this `in` branch (all branches must have the same type)",
            ),
            _ => body,
        };
        if expected.is_none() && !matches!(body.ty, Ty::Never | Ty::Error) {
            if !nil_join {
                *expected = Some(body.ty);
            } else if !super::ends_in_nil(&arm.body) {
                // A `nil` branch and `T` ones make a `T?` (SPEC §6, Q17).
                let nil = self.prim(Prim::Nil);
                let t = self.ck.prog.union_of([body.ty, nil]);
                *expected = Some(t);
                return self.coerce(body, t, "this `in` branch");
            }
        }
        body
    }

    /// `nil` arms checked before the `T` that made the `case` a `T?`,
    /// converted to it (SPEC §6, Q17).
    fn join_nil_bodies(
        &mut self,
        tests: Vec<ArmOut>,
        ty: Ty,
        nil_join: bool,
        nil: Ty,
    ) -> Vec<ArmOut> {
        if !nil_join || ty == nil {
            return tests;
        }
        tests
            .into_iter()
            .map(|(test, prologue, guard, body, s)| {
                let body = if body.ty == nil {
                    self.coerce(body, ty, "this `in` branch")
                } else {
                    body
                };
                (test, prologue, guard, body, s)
            })
            .collect()
    }

    /// An arm's guard, checked, and the narrowings it ended (a call that may
    /// change a place, an assignment), which stay ended for later arms. A
    /// guard only tests: one that may change the subject (`subjects`: its
    /// variable and the place it was read from) is E0511 (SPEC §6). Names
    /// the arm bound are lent for reading, so changing them is E0307.
    fn check_guard(
        &mut self,
        g: Option<&ast::Expr>,
        subjects: &[NKey],
        subject_span: Span,
    ) -> (Option<Expr>, Vec<NKey>) {
        let Some(g) = g else {
            return (None, Vec::new());
        };
        let pre = self.narrow.clone();
        let outer_log = self.guard_changes.replace(Vec::new());
        let c = self.cond(g);
        let log = std::mem::replace(&mut self.guard_changes, outer_log).unwrap_or_default();
        let hit = log
            .iter()
            .find(|(k, _)| subjects.iter().any(|s| k.within(s) || s.within(k)));
        if let Some((_, at)) = hit {
            let mut d = Diagnostic::new(
                &E0511,
                "this guard may change the value the `case` is matching",
            )
            .at(g.span);
            if *at != g.span {
                d = d.secondary(*at, "this may change it");
            }
            self.err(
                d.secondary(subject_span, "the value the arms match")
                    .help("a guard only tests: change the value before the `case`, or in the arm's body (SPEC §6)"),
            );
        }
        if let Some(outer) = &mut self.guard_changes {
            outer.extend(log.iter().cloned());
        }
        let lost = pre
            .into_iter()
            .filter(|(k, t)| self.narrow.get(k) != Some(t))
            .map(|(k, _)| k)
            .collect();
        (Some(c), lost)
    }

    /// Declares `n` as a lent part of the subject and sets it.
    fn bind_part(&mut self, n: &ast::Name, part: Expr) -> Expr {
        let ty = part.ty;
        let local = self.declare(&n.text, ty, n.span);
        self.locals[local.0 as usize].pattern = true;
        ex(ExprKind::Assign(local, Box::new(part)), ty, n.span)
    }

    fn alternative_binds<'p>(
        &mut self,
        span: Span,
        poisoned: &mut Vec<&'p ast::Name>,
        n: &'p ast::Name,
    ) {
        if poisoned.is_empty() {
            self.err(
                Diagnostic::new(&E0508, "an arm with alternatives can't bind names")
                    .at(span)
                    .help("give each alternative its own arm"),
            );
        }
        poisoned.push(n);
    }

    fn unreachable_arm(&mut self, arm: &ast::InArm) {
        let first = arm.patterns[0].span;
        let last = arm.patterns[arm.patterns.len() - 1].span;
        self.err(
            Diagnostic::new(
                &E0502,
                "this arm can't match: the arms above already match everything it does",
            )
            .at(Span::new(
                first.file,
                first.start as usize,
                last.end as usize,
            ))
            .help("remove the arm, or move it above the arm that matches first"),
        );
    }

    /// The `else` of a `case` on one value, and the coverage errors.
    #[allow(clippy::too_many_arguments)]
    fn case_else(
        &mut self,
        els: Option<&[ast::Expr]>,
        missing: Option<&[String]>,
        any_broken: bool,
        t0: Ty,
        subject_span: Span,
        span: Span,
        want: Want,
        expected: &mut Option<Ty>,
        states: &mut Vec<Option<BTreeMap<NKey, Ty>>>,
        nil_join: bool,
    ) -> Option<Expr> {
        let what = self.name(t0);
        self.case_else_named(
            els,
            missing,
            any_broken,
            &what,
            subject_span,
            span,
            want,
            expected,
            states,
            nil_join,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn case_else_named(
        &mut self,
        els: Option<&[ast::Expr]>,
        missing: Option<&[String]>,
        any_broken: bool,
        what: &str,
        subject_span: Span,
        span: Span,
        want: Want,
        expected: &mut Option<Ty>,
        states: &mut Vec<Option<BTreeMap<NKey, Ty>>>,
        nil_join: bool,
    ) -> Option<Expr> {
        match els {
            Some(e) => {
                if missing.is_none() && !any_broken {
                    self.err(
                        Diagnostic::new(
                            &E0502,
                            "this `else` can't run: the arms above match every value",
                        )
                        .at(e.first().map_or(span, |x| x.span))
                        .help("remove the `else`"),
                    );
                }
                let body = self.block(
                    e,
                    match want {
                        Want::Discard => Want::Discard,
                        Want::Value(_) => Want::Value(*expected),
                    },
                    span,
                );
                let body = match (want, *expected) {
                    (Want::Value(_), Some(t)) => self.coerce(body, t, "the else branch"),
                    (Want::Value(_), None)
                        if nil_join && !matches!(body.ty, Ty::Never | Ty::Error) =>
                    {
                        let nil = self.prim(Prim::Nil);
                        let t = self.ck.prog.union_of([body.ty, nil]);
                        *expected = Some(t);
                        self.coerce(body, t, "the else branch")
                    }
                    _ => body,
                };
                states.push((body.ty != Ty::Never).then(|| self.narrow.clone()));
                Some(body)
            }
            None => {
                if let Some(w) = missing
                    && !any_broken
                {
                    let w = w.join(", ");
                    let (msg, help) = if w == "_" {
                        (
                            format!("this `case` doesn't handle every {what}"),
                            "add `in _ then ...` or an `else` for the values the arms don't match"
                                .to_string(),
                        )
                    } else {
                        (
                            format!("this `case` doesn't handle {w}"),
                            format!("add an arm for it (`in {w} then ...`), or an `else`"),
                        )
                    };
                    self.err(Diagnostic::new(&E0501, msg).at(subject_span).help(help));
                }
                None
            }
        }
    }

    /// The test that the subject holds one of `idx` (members of its current
    /// type), or none when that's every member. It reads the variable
    /// itself (no conversion, nothing moved) and checks its tag against the
    /// declared members.
    fn tag_test(
        &mut self,
        id: LocalId,
        idx: &[usize],
        members: &[Ty],
        declared: Ty,
        span: Span,
    ) -> Option<Expr> {
        if idx.len() >= members.len() {
            return None;
        }
        let b = self.prim(Prim::Bool);
        let all = self.ck.prog.union_members(declared);
        let declared_idx: Vec<usize> = idx
            .iter()
            .filter_map(|&i| all.iter().position(|m| *m == members[i]))
            .collect();
        // Members inside an enum the variable holds (`in Text` on a
        // `Message?` narrowed to `Message`): test the narrowed value, a
        // part of the variable. When the arms above narrowed it further, to
        // some of the enum's variants, the enum is still read in place: a
        // view as the smaller union would be a conversion, which moves a
        // lent binding (a false E0306).
        let (read, declared_idx) = if declared_idx.len() < idx.len() {
            let holder = all.iter().copied().find(|&h| {
                self.ck.prog.enum_of(h).is_some() && {
                    let vs = self.ck.prog.union_members(h);
                    members.iter().all(|m| vs.contains(m))
                }
            });
            let view = match holder {
                Some(h) => {
                    let whole = ex(ExprKind::Local(id), declared, span);
                    self.view(whole, h)
                }
                None => self.subject_part(id, None, span),
            };
            let vm = self.ck.prog.union_members(view.ty);
            let vi = idx
                .iter()
                .filter_map(|&i| vm.iter().position(|m| *m == members[i]))
                .collect();
            (view, vi)
        } else {
            (ex(ExprKind::Local(id), declared, span), declared_idx)
        };
        Some(ex(
            ExprKind::IsMember {
                value: Box::new(read),
                members: declared_idx,
            },
            b,
            span,
        ))
    }

    /// The fields of a destructured member (`Rect(w, 0.0)`, or a tuple's
    /// values): names to bind, values to compare and nested patterns.
    /// False after an error.
    #[allow(clippy::too_many_arguments)]
    fn alt_fields<'p>(
        &mut self,
        alt: &mut Alt<'p>,
        target: Ty,
        fields: Vec<(Option<&'p ast::Name>, &'p ast::Pattern)>,
        members: &[Ty],
        current: Ty,
        single: bool,
        binds: &mut Vec<(&'p ast::Name, Option<usize>)>,
        poisoned: &mut Vec<&'p ast::Name>,
        span: Span,
    ) -> bool {
        let found = self.pattern_members(target, members, current, span);
        let names = fields.iter().filter_map(|(_, fp)| match &fp.kind {
            ast::PatternKind::Bind(n) => Some(n),
            _ => None,
        });
        if found.len() > 1 {
            self.err(Diagnostic::new(&E0508, "destructure one type at a time").at(span));
            poisoned.extend(names);
            return false;
        }
        let Some(&i) = found.first() else {
            poisoned.extend(names);
            return false;
        };
        alt.idx.push(i);
        let member = members[i];
        let Some((t, _)) = self.ck.prog.head(target) else {
            return false;
        };
        let nfields = self.ck.prog.ty(t).fields.len();
        if fields.len() > nfields {
            poisoned.extend(names);
            let tn = self.name(target);
            self.err(
                Diagnostic::new(
                    &E0508,
                    format!(
                        "{tn} has {nfields} field{}, but the pattern has {}",
                        if nfields == 1 { "" } else { "s" },
                        fields.len()
                    ),
                )
                .at(span),
            );
            return false;
        }
        let mut pats = vec![MPat::Wild; nfields];
        let mut ok = true;
        for (k, (label, fp)) in fields.into_iter().enumerate() {
            let fi = match label {
                Some(l) => match self.field_index(t, &l.text) {
                    Some(i) => i,
                    None => {
                        self.unknown_field(t, &l.text, l.span);
                        ok = false;
                        continue;
                    }
                },
                None => k,
            };
            match &fp.kind {
                ast::PatternKind::Wildcard => {}
                ast::PatternKind::Bind(n) if single => binds.push((n, Some(fi))),
                ast::PatternKind::Bind(n) => self.alternative_binds(fp.span, poisoned, n),
                ast::PatternKind::Literal(lit) => {
                    let fty = self.field_ty(target, t, fi);
                    pats[fi] = if matches!(lit.kind, AK::Nil) {
                        let nil = self.prim(Prim::Nil);
                        self.pat_for(fty, nil, None)
                    } else {
                        self.lit_mpat(fty, lit)
                    };
                    alt.conds.push((Some(fi), lit));
                }
                _ => alt.nested.push((fi, fp)),
            }
        }
        alt.destructured = Some((member, pats));
        ok
    }

    /// `part == lit`, as a `Bool`.
    fn compare_lit(&mut self, part: Expr, lit: &ast::Expr) -> Expr {
        let b = self.prim(Prim::Bool);
        let eq = ast::Name {
            text: "==".into(),
            span: lit.span,
        };
        let c = self.method_call(
            part,
            &eq,
            vec![CallArg {
                name: None,
                value: ArgIn::Ast(lit),
                span: lit.span,
            }],
            lit.span,
        );
        self.coerce(c, b, "a pattern's value")
    }

    /// Matches pattern `p` against `part`, a lent place: pushes its tests
    /// and the names it binds, and returns what coverage sees.
    fn sub_pattern<'p>(
        &mut self,
        part: Expr,
        p: &'p ast::Pattern,
        single: bool,
        sub: &mut Sub<'p>,
    ) -> MPat {
        let b = self.prim(Prim::Bool);
        let nil = self.prim(Prim::Nil);
        let ty = part.ty;
        if ty == Ty::Error {
            sub.broken = true;
            return MPat::Wild;
        }
        let members = self.ck.prog.union_members(ty);
        let union = self.ck.prog.is_union(ty);
        match &p.kind {
            ast::PatternKind::Wildcard => MPat::Wild,
            ast::PatternKind::Bind(n) => {
                if single {
                    sub.binds.push((n, part));
                } else {
                    self.alternative_binds(p.span, &mut sub.poisoned, n);
                }
                MPat::Wild
            }
            ast::PatternKind::Literal(lit) if matches!(lit.kind, AK::Nil) => {
                if ty == nil {
                    return MPat::Wild;
                }
                match members.iter().position(|m| *m == nil) {
                    Some(i) if union => {
                        sub.tests.push(ex(
                            ExprKind::IsMember {
                                value: Box::new(part),
                                members: vec![i],
                            },
                            b,
                            p.span,
                        ));
                        self.pat_for(ty, nil, None)
                    }
                    _ => {
                        self.useless_pattern(p.span, ty, "nil");
                        sub.broken = true;
                        MPat::Wild
                    }
                }
            }
            ast::PatternKind::Literal(lit) => {
                if union {
                    self.unsupported(
                        p.span,
                        "value patterns on a union (narrow it with a type pattern first)",
                        "a later milestone",
                    );
                    sub.broken = true;
                    return MPat::Wild;
                }
                let m = self.lit_mpat(ty, lit);
                let c = self.compare_lit(part, lit);
                sub.tests.push(c);
                m
            }
            ast::PatternKind::Path(path) => {
                let enum_subject = self.enum_among(ty);
                let Some(target) = self.pattern_type(path, enum_subject, &members, p.span) else {
                    sub.broken = true;
                    return MPat::Wild;
                };
                self.sub_type_pattern(part, target, &members, sub, p.span)
            }
            ast::PatternKind::Destructure { path, fields }
                if self.is_generic_type_pattern(path, fields, &members, p.span) =>
            {
                let target = self
                    .generic_type_pattern(path, fields, &members, p.span)
                    .expect("checked by the guard");
                self.sub_type_pattern(part, target, &members, sub, p.span)
            }
            ast::PatternKind::Destructure { path, fields } => {
                let enum_subject = self.enum_among(ty);
                let Some(target) = self.pattern_type(path, enum_subject, &members, p.span) else {
                    sub.broken = true;
                    return MPat::Wild;
                };
                let fields = fields.iter().map(|(l, f)| (l.as_ref(), f)).collect();
                self.sub_destructure(part, target, fields, single, sub, p.span)
            }
            ast::PatternKind::Tuple(ps) => {
                if self.tuple_size(ty) != Some(ps.len()) {
                    let tn = self.name(ty);
                    self.err(
                        Diagnostic::new(
                            &E0508,
                            format!("this is {tn}, not a tuple of {} values", ps.len()),
                        )
                        .at(p.span),
                    );
                    sub.broken = true;
                    return MPat::Wild;
                }
                let fields = ps.iter().map(|f| (None, f)).collect();
                self.sub_destructure(part, ty, fields, single, sub, p.span)
            }
        }
    }

    /// A type pattern inside another pattern: the part is tested for the
    /// members `target` stands for when it's a union.
    fn sub_type_pattern(
        &mut self,
        part: Expr,
        target: Ty,
        members: &[Ty],
        sub: &mut Sub<'_>,
        span: Span,
    ) -> MPat {
        let b = self.prim(Prim::Bool);
        let ty = part.ty;
        let union = self.ck.prog.is_union(ty);
        let found = self.pattern_members(target, members, ty, span);
        if found.is_empty() {
            sub.broken = true;
            return MPat::Wild;
        }
        if union && found.len() < members.len() {
            sub.tests.push(ex(
                ExprKind::IsMember {
                    value: Box::new(part),
                    members: found.clone(),
                },
                b,
                span,
            ));
        }
        MPat::Or(
            found
                .iter()
                .map(|&i| self.pat_for(ty, members[i], None))
                .collect(),
        )
    }

    /// A nested destructure: the part holds `target` (tested first when
    /// it's a union), then each field is matched.
    fn sub_destructure<'p>(
        &mut self,
        part: Expr,
        target: Ty,
        fields: Vec<(Option<&'p ast::Name>, &'p ast::Pattern)>,
        single: bool,
        sub: &mut Sub<'p>,
        span: Span,
    ) -> MPat {
        let b = self.prim(Prim::Bool);
        let ty = part.ty;
        let members = self.ck.prog.union_members(ty);
        let union = self.ck.prog.is_union(ty);
        let found = self.pattern_members(target, &members, ty, span);
        if found.len() != 1 {
            if found.len() > 1 {
                self.err(Diagnostic::new(&E0508, "destructure one type at a time").at(span));
            }
            sub.broken = true;
            return MPat::Wild;
        }
        let member = members[found[0]];
        if union && members.len() > 1 {
            sub.tests.push(ex(
                ExprKind::IsMember {
                    value: Box::new(part.clone()),
                    members: found.clone(),
                },
                b,
                span,
            ));
        }
        let inner = if union { self.view(part, member) } else { part };
        let Some((t, _)) = self.ck.prog.head(member) else {
            sub.broken = true;
            return MPat::Wild;
        };
        let nfields = self.ck.prog.ty(t).fields.len();
        if fields.len() > nfields {
            let tn = self.name(member);
            self.err(
                Diagnostic::new(
                    &E0508,
                    format!(
                        "{tn} has {nfields} field{}, but the pattern has {}",
                        if nfields == 1 { "" } else { "s" },
                        fields.len()
                    ),
                )
                .at(span),
            );
            sub.broken = true;
            return MPat::Wild;
        }
        let mut pats = vec![MPat::Wild; nfields];
        for (k, (label, fp)) in fields.into_iter().enumerate() {
            let fi = match label {
                Some(l) => match self.field_index(t, &l.text) {
                    Some(i) => i,
                    None => {
                        self.unknown_field(t, &l.text, l.span);
                        sub.broken = true;
                        continue;
                    }
                },
                None => k,
            };
            let fty = self.field_ty(member, t, fi);
            let fpart = ex(
                ExprKind::Field {
                    recv: Box::new(inner.clone()),
                    index: fi,
                },
                fty,
                fp.span,
            );
            pats[fi] = self.sub_pattern(fpart, fp, single, sub);
        }
        self.pat_for(ty, member, Some(pats))
    }

    /// The number of values of a tuple type.
    fn tuple_size(&self, ty: Ty) -> Option<usize> {
        let (t, args) = self.ck.prog.head(ty)?;
        let td = self.ck.prog.ty(t);
        (Some(td.drop) == self.ck.prog.core_drop && td.name == format!("Tuple{}", args.len()))
            .then_some(args.len())
    }

    /// What coverage sees for a literal of type `ty`.
    fn lit_mpat(&self, ty: Ty, lit: &ast::Expr) -> MPat {
        match &lit.kind {
            AK::Bool(v) if ty == self.prim(Prim::Bool) => MPat::Ctor(usize::from(!*v), Vec::new()),
            _ => MPat::Lit(rain_syntax::print::expr(lit)),
        }
    }

    /// The pattern for member `m` of a value of type `col` (`fields` when
    /// it's destructured): a variant, a union member wrapping it, or a
    /// struct's or tuple's only constructor.
    fn pat_for(&mut self, col: Ty, m: Ty, fields: Option<Vec<MPat>>) -> MPat {
        let Some(cs) = self.ctors(col) else {
            return MPat::Wild;
        };
        match cs.kind {
            CtorKind::Enum => {
                let Some(i) = self.ck.prog.union_members(col).iter().position(|v| *v == m) else {
                    return MPat::Wild;
                };
                let n = cs.args[i].len();
                MPat::Ctor(i, fields.unwrap_or_else(|| vec![MPat::Wild; n]))
            }
            CtorKind::Union => {
                let Some(i) = self.ck.prog.union_members(col).iter().position(|v| *v == m) else {
                    return MPat::Wild;
                };
                let inner = self.pat_for(m, m, fields);
                MPat::Ctor(i, vec![inner])
            }
            CtorKind::Single | CtorKind::Tuple if col == m => {
                let n = cs.args[0].len();
                MPat::Ctor(0, fields.unwrap_or_else(|| vec![MPat::Wild; n]))
            }
            _ => MPat::Wild,
        }
    }

    /// The constructors of `ty`, for coverage.
    fn ctors(&mut self, ty: Ty) -> Option<Ctors> {
        let nil = self.prim(Prim::Nil);
        if let Some(e) = self.ck.prog.enum_of(ty) {
            let vs = self.ck.prog.ty(e).variants.clone();
            let mut names = Vec::new();
            let mut args = Vec::new();
            for v in vs {
                names.push(self.pattern_name(Ty::Named(v)));
                args.push(self.ck.prog.ty(v).fields.iter().map(|f| f.ty).collect());
            }
            return Some(Ctors {
                kind: CtorKind::Enum,
                names,
                args,
            });
        }
        if self.ck.prog.is_union(ty) {
            let ms = self.ck.prog.union_members(ty);
            return Some(Ctors {
                kind: CtorKind::Union,
                names: ms
                    .iter()
                    .map(|m| {
                        if *m == nil {
                            "nil".to_string()
                        } else {
                            self.pattern_name(*m)
                        }
                    })
                    .collect(),
                args: ms.iter().map(|m| vec![*m]).collect(),
            });
        }
        if ty == self.prim(Prim::Bool) {
            return Some(Ctors {
                kind: CtorKind::Bool,
                names: vec!["true".into(), "false".into()],
                args: vec![Vec::new(), Vec::new()],
            });
        }
        if ty == nil {
            return Some(Ctors {
                kind: CtorKind::Single,
                names: vec!["nil".into()],
                args: vec![Vec::new()],
            });
        }
        let (t, _) = self.ck.prog.head(ty)?;
        let n = self.ck.prog.ty(t).fields.len();
        if n == 0 {
            return None;
        }
        let args = (0..n).map(|i| self.field_ty(ty, t, i)).collect();
        let kind = if self.tuple_size(ty).is_some() {
            CtorKind::Tuple
        } else {
            CtorKind::Single
        };
        Some(Ctors {
            kind,
            names: vec![self.pattern_name(ty)],
            args: vec![args],
        })
    }

    /// Whether `p` matches every value of type `ty`.
    fn irrefutable(&mut self, p: &MPat, ty: Ty) -> bool {
        self.witness(&[vec![p.clone()]], &[ty]).is_none()
    }

    /// Whether a value matching `q` (of types `tys`) can reach past `rows`
    /// (Maranget's usefulness).
    fn useful(&mut self, rows: &[Vec<MPat>], q: &[MPat], tys: &[Ty]) -> bool {
        let Some(head) = q.first() else {
            return rows.is_empty();
        };
        let rows = expand_heads(rows);
        match head {
            MPat::Or(alts) => alts.iter().any(|a| {
                let mut q2 = vec![a.clone()];
                q2.extend(q[1..].iter().cloned());
                self.useful(&rows, &q2, tys)
            }),
            MPat::Ctor(c, args) => {
                let arg_tys = self
                    .ctors(tys[0])
                    .map(|cs| cs.args[*c].clone())
                    .unwrap_or_default();
                if arg_tys.len() != args.len() {
                    return true;
                }
                let spec = specialize(&rows, *c, args.len());
                let mut q2 = args.clone();
                q2.extend(q[1..].iter().cloned());
                let mut t2 = arg_tys;
                t2.extend(tys[1..].iter().copied());
                self.useful(&spec, &q2, &t2)
            }
            MPat::Lit(k) => self.useful(&specialize_lit(&rows, k), &q[1..], &tys[1..]),
            MPat::Wild => {
                let (hs, lit) = heads(&rows);
                match self.ctors(tys[0]) {
                    Some(cs) if !lit && !cs.names.is_empty() && hs.len() == cs.names.len() => {
                        (0..cs.names.len()).any(|c| {
                            let n = cs.args[c].len();
                            let spec = specialize(&rows, c, n);
                            let mut q2 = vec![MPat::Wild; n];
                            q2.extend(q[1..].iter().cloned());
                            let mut t2 = cs.args[c].clone();
                            t2.extend(tys[1..].iter().copied());
                            self.useful(&spec, &q2, &t2)
                        })
                    }
                    _ => self.useful(&default_rows(&rows), &q[1..], &tys[1..]),
                }
            }
        }
    }

    /// A list of values (as patterns write them) that no row matches, if
    /// there is one: what a `case` doesn't handle.
    fn witness(&mut self, rows: &[Vec<MPat>], tys: &[Ty]) -> Option<Vec<String>> {
        if tys.is_empty() {
            return rows.is_empty().then(Vec::new);
        }
        let rows = expand_heads(rows);
        let (hs, lit) = heads(&rows);
        let cs = self.ctors(tys[0]);
        if let Some(cs) = &cs
            && !lit
            && !cs.names.is_empty()
            && hs.len() == cs.names.len()
        {
            for c in 0..cs.names.len() {
                let n = cs.args[c].len();
                let spec = specialize(&rows, c, n);
                let mut t2 = cs.args[c].clone();
                t2.extend(tys[1..].iter().copied());
                if let Some(w) = self.witness(&spec, &t2) {
                    let (parts, rest) = w.split_at(n);
                    let mut out = vec![show(cs, c, parts, false)];
                    out.extend(rest.iter().cloned());
                    return Some(out);
                }
            }
            return None;
        }
        let w = self.witness(&default_rows(&rows), &tys[1..])?;
        let head = match &cs {
            Some(cs) if !hs.is_empty() && !lit => {
                let c = (0..cs.names.len()).find(|c| !hs.contains(c)).unwrap_or(0);
                let wild = vec!["_".to_string(); cs.args[c].len()];
                show(cs, c, &wild, true)
            }
            _ => "_".to_string(),
        };
        let mut out = vec![head];
        out.extend(w);
        Some(out)
    }
}

/// Constructor `c` of `cs` with its parts, as a pattern writes it. A union
/// member is shown alone when its value can be anything, and so is a
/// variant no arm names (`abbreviate`); one that some arm names partly is
/// shown with its parts (`Circle(_)`).
fn show(cs: &Ctors, c: usize, parts: &[String], abbreviate: bool) -> String {
    let all_wild = parts.iter().all(|p| p == "_");
    match cs.kind {
        CtorKind::Union => {
            if all_wild {
                cs.names[c].clone()
            } else {
                parts[0].clone()
            }
        }
        CtorKind::Bool => cs.names[c].clone(),
        CtorKind::Tuple => format!("{{{}}}", parts.join(", ")),
        CtorKind::Enum | CtorKind::Single => {
            if parts.is_empty() || (all_wild && abbreviate) {
                cs.names[c].clone()
            } else {
                format!("{}({})", cs.names[c], parts.join(", "))
            }
        }
    }
}

/// Whether some branches of a `case` used as a value with no expected type
/// are `nil` and others aren't: then they make a `T?` (SPEC §6, Q17).
fn nil_join(want: Want, arms: &[ast::InArm], els: Option<&[ast::Expr]>) -> bool {
    let nils = arms.iter().filter(|a| super::ends_in_nil(&a.body)).count()
        + usize::from(els.is_some_and(super::ends_in_nil));
    matches!(want, Want::Value(None)) && nils > 0 && nils < arms.len() + usize::from(els.is_some())
}
