//! Checks the MIR proves can't fire, which the backend leaves out.
//!
//!
//! Every `+`, `-` and `*` on integers is checked (SPEC §4), and so is every
//! index. Where the facts below show a check can't fail, its code is left
//! out: the result is exactly what the check would have let through, so no
//! program's output or panics change. This is not a general solver; the
//! facts are the ones loops over arrays and narrow numbers give:
//!
//! - **Bounds** of integer places: constants, the type's own range (an
//!   `UInt8` is 0 to 255), `x & 0xff`, `x % n`, `x // n`, conversions, a
//!   size (never negative), and sums, differences and products of those.
//! - **Order**: `x < y` or `x <= y` between two places of one type, from a
//!   comparison a branch took (`while i < n`) and from `x + 1`/`x - 1`.
//!   Where `x <= y`, `y - x` is at least 0, and at least 1 where `x < y`
//!   (that bounds it from below only: with `x` negative it may still
//!   overflow, so its check stays unless the bounds fit too).
//! - **Sizes**: `n` holds `a.size` of array place `a`, until something may
//!   change `a`'s size.
//!
//! A check is left out when: an index is at least 0 and below a size of
//! its own array; the bounds of an operation's result fit its type; a
//! divisor's bounds leave out 0 (and -1, or the dividend leaves out the
//! smallest value, for signed `//`); a conversion's operand fits the
//! target; a contract clause (SPEC §3, "Contracts") is one comparison of
//! whole numbers or sizes that the facts show is true.
//!
//! **Contracts.** Past an `expects`, `ensures` or `invariant` that was
//! checked, its comparison is a fact, as it is in the branch an `if` takes.
//! Only the check goes when a clause is proved: what computes its
//! condition stays, since it may call methods and panic itself. Nothing
//! here asks which build it's for, so a `dev` clause needs no rule of its
//! own: release builds jump past it, so what it shows is forgotten where
//! that jump comes back, and nothing after it can lean on it. Nor do
//! inherited `expects`: a call may come in by the parent's clauses or by
//! the override's own, and only what holds both ways is kept. A proof uses
//! the function's own body (and [`summary`]) alone, never another
//! function's contract, so `rain dev` may swap any function. What isn't
//! shown here stays checked while running.
//!
//! The analysis runs forward over the blocks, in reverse postorder; a fact
//! holds at a block's start only if it holds at the end of every block
//! that jumps there (the bounds: the smallest bounds holding both; widened
//! to the type's range at a loop's head once the loop has gone around a
//! few times). Facts no later statement can look at are dropped where a
//! block starts, and a function that would take more than [`STEP_LIMIT`]
//! steps keeps every check, so a long function costs time in its length,
//! not its length squared. Places are whole locals, or
//! fields of struct values in them: nothing reached through an array
//! element, a class object (another reference may change it) or a
//! `Shared` handle, and no local a fiber may change (`mut` into a spawn) or
//! that's lent with `mut` as an interface value.
//! Writing a place, borrowing it with `mut` or moving it forgets what was
//! known about it and about places in it.
//!
//! The backend leaves out what [`find`] proves (unless `RAIN_KEEP_CHECKS=1`
//! keeps every check, for the tests that compare both builds:
//! crates/driver/tests/native.rs), and `rain audit --panics` leaves the
//! same checks out of its list, so both always agree.

use crate::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The result of `+`, `-`, `*`, unary `-` or a conversion fits its type.
pub const FITS: u8 = 1;
/// An index (of `CheckIndex`, `Index` or `[]=`) is in range.
pub const IN_BOUNDS: u8 = 2;
/// A divisor isn't 0.
pub const NONZERO: u8 = 4;
/// A signed `//` isn't the smallest value divided by -1.
pub const NO_MIN_BY_NEG1: u8 = 8;
/// A contract clause's condition is true ([`Statement::Contract`]).
pub const HOLDS: u8 = 16;

/// What a standard-library function of one integer computes, when its
/// body is just that: `self` (`clone`), or `self + c` / `self - c`
/// (`succ`, `pred`), as `(type, "=" or "+" or "-", c)`. Calls to `succ`
/// and `pred` whose result fits are made in place ([`FITS`]), with the
/// call's depth check kept: `rain dev` never swaps the standard library's
/// functions, so their bodies can't change under the caller.
pub fn summary(p: &Program, id: FnId) -> Option<(Prim, &'static str, i128)> {
    let f = &p.funcs[id.0 as usize];
    if !f.symbol.starts_with("rn.core.") || f.params != 1 || f.blocks.is_empty() {
        return None;
    }
    let Ty::Prim(t) = f.locals[0].ty else {
        return None;
    };
    t.int_bits()?;
    // Follow block 0: which local holds `self`, or `self OP c`.
    let mut val: Vec<Option<(&'static str, i128)>> = vec![None; f.locals.len()];
    val[0] = Some(("=", 0));
    for (s, _) in &f.blocks[0].stmts {
        let Statement::Assign(d, rv) = s else {
            return None;
        };
        if !d.fields.is_empty() {
            return None;
        }
        let v = match rv {
            Rvalue::Use(Operand::Copy(x)) if x.fields.is_empty() => val[x.local.0 as usize],
            Rvalue::Call(Callee::Intrinsic(it, op @ ("+" | "-")), args) if *it == t => {
                match args.as_slice() {
                    [Operand::Copy(x), Operand::Const(Const::Int(c, ct))]
                        if x.fields.is_empty()
                            && *ct == t
                            && val[x.local.0 as usize] == Some(("=", 0)) =>
                    {
                        Some((if *op == "+" { "+" } else { "-" }, normalize(*c, t)?))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        val[d.local.0 as usize] = Some(v?);
    }
    match &f.blocks[0].term {
        Terminator::Return(Operand::Copy(x)) if x.fields.is_empty() => {
            val[x.local.0 as usize].map(|(op, c)| (t, op, c))
        }
        _ => None,
    }
}

/// For each block and statement, the checks left out ([`FITS`] and the
/// others), or `None` when every check stays.
pub fn find(p: &Program, f: &Function) -> Option<Vec<Vec<u8>>> {
    let started = std::time::Instant::now();
    let mut a = Analysis {
        p,
        f,
        unstable: unstable_locals(f),
    };
    let entry = a.solve();
    let add = |i: usize, n: u64| STATS[i].fetch_add(n, Relaxed);
    add(1, 1);
    let Some(entry) = entry else {
        add(2, 1);
        add(0, started.elapsed().as_nanos() as u64);
        return None;
    };
    let mut out = Vec::with_capacity(f.blocks.len());
    let mut any = false;
    for (b, block) in f.blocks.iter().enumerate() {
        let mut flags = vec![0u8; block.stmts.len()];
        if let Some(mut facts) = entry[b].clone() {
            for (i, (s, _)) in block.stmts.iter().enumerate() {
                flags[i] = a.proven(&facts, s);
                any |= flags[i] != 0;
                a.step(&mut facts, s);
            }
        }
        out.push(flags);
    }
    add(0, started.elapsed().as_nanos() as u64);
    any.then_some(out)
}

/// Since [`take_stats`] last ran: nanoseconds spent in [`find`], summed
/// over threads; functions it looked at; and those past [`STEP_LIMIT`],
/// which keep every check.
static STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// What [`find`] did since this last ran (for `RAIN_TIMINGS`): the time it
/// took, summed over threads, how many functions it looked at, and how
/// many of them kept every check because proving took too many steps.
pub fn take_stats() -> (std::time::Duration, u64, u64) {
    let [t, n, past] = STATS.each_ref().map(|a| a.swap(0, Relaxed));
    (std::time::Duration::from_nanos(t), n, past)
}

/// Locals that may change where the MIR doesn't say: given with `mut` to a
/// spawned fiber, lent to C (`pointerof(x)`, `a.to_unsafe`), which may
/// keep the pointer, or lent with `mut` as an interface value. That value
/// points at the local until a later statement's call changes it through
/// there, and the call's other arguments may read it in between:
/// `f(mut s, (s.n < size ? 1 : return 0))`.
fn unstable_locals(f: &Function) -> Vec<bool> {
    let mut out = vec![false; f.locals.len()];
    let mut mark = |ops: &[Operand], reads: bool| {
        for o in ops {
            match o {
                Operand::RefMut(pl) => out[pl.local.0 as usize] = true,
                Operand::Ref(pl) if reads => out[pl.local.0 as usize] = true,
                _ => {}
            }
        }
    };
    for b in &f.blocks {
        for (s, _) in &b.stmts {
            match s {
                Statement::Assign(_, Rvalue::Spawn(_, _, ops, _))
                | Statement::Assign(_, Rvalue::ParMap(_, ops, _))
                | Statement::Detach(_, ops) => mark(ops, false),
                Statement::Assign(_, Rvalue::Dyn(_, op)) => mark(std::slice::from_ref(op), false),
                Statement::Assign(_, Rvalue::Call(Callee::Extern(_) | Callee::Ptr(_), ops)) => {
                    mark(ops, true)
                }
                _ => {}
            }
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rel {
    Lt,
    Le,
}

/// One side of a comparison.
#[derive(Clone, PartialEq, Debug)]
enum Val {
    P(Place),
    C(i128),
}

/// What's known at a point.
#[derive(Clone, PartialEq, Default, Debug)]
struct Facts {
    /// Bounds of an integer place, within its type's range.
    bounds: Vec<(Place, i128, i128)>,
    /// `x < y` or `x <= y`.
    order: Vec<(Place, Place, Rel)>,
    /// `n` holds the size of array place `a`.
    sizes: Vec<(Place, Place)>,
    /// `Bool` place `c` holds `x OP y`.
    cmps: Vec<(Place, Val, &'static str, Val)>,
}

/// How often a block's start may change before its bounds widen to the
/// types' ranges.
const WIDEN_AFTER: u32 = 3;

impl Facts {
    /// How many facts there are.
    fn len(&self) -> usize {
        self.bounds.len() + self.order.len() + self.sizes.len() + self.cmps.len()
    }
}

/// The most work [`Analysis::solve`] may do in one function: each visit to
/// a block counts its statements and its end, times the facts known at its
/// start, plus one (each statement may look through them). Past it every
/// check of the function stays, so no function can hold up a build.
/// The biggest function in a large web app, a version-control tool and Reflect
/// takes 1,250,984 and 0.04 s; a loop of 4,000 one-line
/// `if`s 960,107 and 0.3 s. Counted in steps, not time, so whether a check
/// stays never depends on the machine.
const STEP_LIMIT: usize = 10_000_000;

/// The blocks `term` may jump to.
fn successors(term: &Terminator) -> Vec<usize> {
    match term {
        Terminator::Goto(t) => vec![t.0 as usize],
        Terminator::If(_, yes, no) => vec![yes.0 as usize, no.0 as usize],
        Terminator::Return(_) | Terminator::Unreachable => Vec::new(),
    }
}

struct Analysis<'a> {
    p: &'a Program,
    f: &'a Function,
    unstable: Vec<bool>,
}

fn overlaps(a: &Place, b: &Place) -> bool {
    a.overlaps(b)
}

impl Analysis<'_> {
    /// The integer type of a place, if it's one the facts can be about.
    fn int_place(&self, pl: &Place) -> Option<Prim> {
        if !self.stable(pl) {
            return None;
        }
        match self.p.place_ty(self.f, pl) {
            Ty::Prim(t) if t.int_bits().is_some() => Some(t),
            _ => None,
        }
    }

    /// A place the facts can be about: a local or fields of struct values
    /// in it.
    fn stable(&self, pl: &Place) -> bool {
        if self.unstable[pl.local.0 as usize] || !pl.indices.is_empty() {
            return false;
        }
        let mut ty = self.f.locals[pl.local.0 as usize].ty.clone();
        for &i in &pl.fields {
            if i == INDEX || i == DEREF {
                return false;
            }
            match &ty {
                Ty::Struct(s) if !self.p.structs[*s as usize].heap => {}
                _ => return false,
            }
            ty = self.p.field_ty(&ty, i);
        }
        true
    }

    fn array_place(&self, o: &Operand) -> Option<Place> {
        let pl = match o {
            Operand::Ref(pl) | Operand::Copy(pl) | Operand::RefMut(pl) => pl,
            _ => return None,
        };
        (self.stable(pl) && matches!(self.p.place_ty(self.f, pl), Ty::Array(_))).then(|| pl.clone())
    }

    /// The facts at each reachable block's start, or `None` when working
    /// them out would take more than [`STEP_LIMIT`] steps.
    ///
    /// Blocks are visited in reverse postorder: of the blocks waiting, the
    /// first in that order goes next, so a block is looked at only once
    /// every block jumping to it from outside a loop has been. Taking the
    /// last one queued instead went down one side of each branch to the
    /// loop's end and back before the other side, so a loop of `k`
    /// branches went around about `k` times, each time over all of them
    /// (400 branches took 17 s).
    fn solve(&mut self) -> Option<Vec<Option<Facts>>> {
        let n = self.f.blocks.len();
        let (order, rank) = self.reverse_postorder();
        let live = live_at_start(self.f, &order, &rank);
        // Loop heads: blocks a jump goes back to, from one at or after them
        // in reverse postorder. Every loop has one, so widening only there
        // still ends every loop, and the blocks inside a loop keep bounds
        // a branch gave them (widening those too lost `i + 2` in
        // `while i + 1 < n`, depending on the order blocks were visited).
        let mut head = vec![false; n];
        for &b in &order {
            for t in successors(&self.f.blocks[b].term) {
                head[t] |= rank[t] <= rank[b];
            }
        }
        let mut groups = Groups::new(self.f.locals.len());
        let mut entry: Vec<Option<Facts>> = vec![None; n];
        let mut changes = vec![0u32; n];
        entry[0] = Some(Facts::default());
        // Ranks of the blocks waiting to be visited.
        let mut work = std::collections::BTreeSet::from([0usize]);
        let mut steps = 0usize;
        while let Some(r) = work.pop_first() {
            let b = order[r];
            let mut facts = entry[b].clone().expect("a visited block");
            steps += (1 + self.f.blocks[b].stmts.len()) * (1 + facts.len());
            if steps > STEP_LIMIT {
                return None;
            }
            for (s, _) in &self.f.blocks[b].stmts {
                self.step(&mut facts, s);
            }
            for (t, mut out) in self.edges(b, facts) {
                prune(&mut out, &live[t], &mut groups);
                let new = match &entry[t] {
                    None => out,
                    Some(old) => {
                        let mut j = meet(old, &out);
                        if head[t] && changes[t] >= WIDEN_AFTER {
                            self.widen(old, &mut j);
                        }
                        j
                    }
                };
                if entry[t].as_ref() != Some(&new) {
                    changes[t] += 1;
                    entry[t] = Some(new);
                    work.insert(rank[t]);
                }
            }
        }
        Some(entry)
    }

    /// The blocks reachable from the first, in reverse postorder, and each
    /// block's place in that order (`usize::MAX` for one never reached).
    fn reverse_postorder(&self) -> (Vec<usize>, Vec<usize>) {
        let n = self.f.blocks.len();
        let mut post = Vec::with_capacity(n);
        let mut seen = vec![false; n];
        seen[0] = true;
        // Each block on the path, with how many of its successors are done.
        let mut stack = vec![(0usize, 0usize)];
        while let Some((b, i)) = stack.pop() {
            match successors(&self.f.blocks[b].term).get(i) {
                Some(&t) => {
                    stack.push((b, i + 1));
                    if !seen[t] {
                        seen[t] = true;
                        stack.push((t, 0));
                    }
                }
                None => post.push(b),
            }
        }
        post.reverse();
        let mut rank = vec![usize::MAX; n];
        for (r, &b) in post.iter().enumerate() {
            rank[b] = r;
        }
        (post, rank)
    }

    /// The facts on each edge out of block `b`, given those at its end.
    fn edges(&self, b: usize, facts: Facts) -> Vec<(usize, Facts)> {
        match &self.f.blocks[b].term {
            Terminator::Goto(t) => vec![(t.0 as usize, facts)],
            Terminator::If(c, yes, no) => {
                let (mut y, mut n) = (facts.clone(), facts);
                if let Some(pl) = c.place()
                    && let Some((_, x, op, v)) = y.cmps.iter().find(|k| k.0 == *pl).cloned()
                {
                    self.assume(&mut y, &x, op, &v);
                    self.assume(&mut n, &x, negate(op), &v);
                }
                vec![(yes.0 as usize, y), (no.0 as usize, n)]
            }
            Terminator::Return(_) | Terminator::Unreachable => Vec::new(),
        }
    }

    // ----- bounds -----

    fn type_range(&self, pl: &Place) -> Option<(i128, i128)> {
        match self.p.place_ty(self.f, pl) {
            Ty::Prim(t) => t.int_range(),
            _ => None,
        }
    }

    /// The bounds known for a place (its type's range if nothing more).
    fn place_bounds(&self, facts: &Facts, pl: &Place) -> Option<(i128, i128)> {
        let (mut lo, mut hi) = self.type_range(pl)?;
        if self.int_place(pl).is_none() {
            return Some((lo, hi));
        }
        if let Some(&(_, l, h)) = facts.bounds.iter().find(|b| b.0 == *pl) {
            lo = lo.max(l);
            hi = hi.min(h);
        }
        // One step of order: `x < y` with `y <= H` gives `x <= H - 1`.
        for (x, y, r) in &facts.order {
            let k = i128::from(*r == Rel::Lt);
            if x == pl
                && let Some(h) = self.direct_hi(facts, y)
            {
                hi = hi.min(h - k);
            }
            if y == pl
                && let Some(l) = self.direct_lo(facts, x)
            {
                lo = lo.max(l + k);
            }
        }
        Some((lo, hi))
    }

    fn direct(&self, facts: &Facts, pl: &Place) -> Option<(i128, i128)> {
        let (mut lo, mut hi) = self.type_range(pl)?;
        if let Some(&(_, l, h)) = facts.bounds.iter().find(|b| b.0 == *pl) {
            lo = lo.max(l);
            hi = hi.min(h);
        }
        Some((lo, hi))
    }

    fn direct_hi(&self, facts: &Facts, pl: &Place) -> Option<i128> {
        self.direct(facts, pl).map(|b| b.1)
    }

    fn direct_lo(&self, facts: &Facts, pl: &Place) -> Option<i128> {
        self.direct(facts, pl).map(|b| b.0)
    }

    /// The bounds of an integer operand.
    fn bounds(&self, facts: &Facts, o: &Operand) -> Option<(i128, i128)> {
        match o {
            Operand::Const(Const::Int(v, t)) => {
                let v = normalize(*v, *t)?;
                Some((v, v))
            }
            Operand::Copy(pl) | Operand::Move(pl, _) | Operand::Ref(pl) => {
                self.place_bounds(facts, pl)
            }
            _ => None,
        }
    }

    fn val(&self, o: &Operand) -> Option<Val> {
        match o {
            Operand::Const(Const::Int(v, t)) => normalize(*v, *t).map(Val::C),
            Operand::Copy(pl) | Operand::Move(pl, _) if self.int_place(pl).is_some() => {
                Some(Val::P(pl.clone()))
            }
            _ => None,
        }
    }

    fn set_bounds(&self, facts: &mut Facts, pl: &Place, lo: i128, hi: i128) {
        let Some((tlo, thi)) = self.type_range(pl) else {
            return;
        };
        let (lo, hi) = (lo.max(tlo), hi.min(thi));
        facts.bounds.retain(|b| b.0 != *pl);
        if (lo, hi) != (tlo, thi) {
            facts.bounds.push((pl.clone(), lo, hi));
        }
    }

    fn add_order(&self, facts: &mut Facts, x: &Place, y: &Place, r: Rel) {
        if x == y {
            return;
        }
        if let Some(k) = facts.order.iter_mut().find(|k| k.0 == *x && k.1 == *y) {
            if r == Rel::Lt {
                k.2 = Rel::Lt;
            }
            return;
        }
        facts.order.push((x.clone(), y.clone(), r));
    }

    /// Whether `x` and `y` hold one value: the same place, or both the size
    /// of one array.
    fn same(&self, facts: &Facts, x: &Place, y: &Place) -> bool {
        x == y
            || facts
                .sizes
                .iter()
                .any(|(n, a)| n == x && facts.sizes.iter().any(|(m, b)| m == y && a == b))
    }

    /// The order known between `x` and `y`: `x < y`, `x <= y` or neither.
    fn order(&self, facts: &Facts, x: &Place, y: &Place) -> Option<Rel> {
        let known = facts
            .order
            .iter()
            .filter(|(p, q, _)| self.same(facts, p, x) && self.same(facts, q, y));
        let mut best = self.same(facts, x, y).then_some(Rel::Le);
        for (_, _, r) in known {
            if *r == Rel::Lt {
                return Some(Rel::Lt);
            }
            best = Some(Rel::Le);
        }
        best
    }

    /// Whether the facts show that `x OP y` is true.
    fn holds(&self, facts: &Facts, x: &Val, op: &str, y: &Val) -> bool {
        let below = |x: &Val, y: &Val, strict: bool| {
            let bounds = |v: &Val| match v {
                Val::C(c) => Some((*c, *c)),
                Val::P(pl) => self.place_bounds(facts, pl),
            };
            let (Some((_, xh)), Some((yl, _))) = (bounds(x), bounds(y)) else {
                return false;
            };
            let order = match (x, y) {
                (Val::P(x), Val::P(y)) => self.order(facts, x, y),
                _ => None,
            };
            xh < yl || order == Some(Rel::Lt) || !strict && (xh == yl || order.is_some())
        };
        match op {
            "<" => below(x, y, true),
            "<=" => below(x, y, false),
            ">" => below(y, x, true),
            ">=" => below(y, x, false),
            "==" => below(x, y, false) && below(y, x, false),
            "!=" => below(x, y, true) || below(y, x, true),
            _ => false,
        }
    }

    /// Adds what a branch learns: `x OP y` is true.
    fn assume(&self, facts: &mut Facts, x: &Val, op: &str, y: &Val) {
        let (x, op, y) = match op {
            ">" => (y, "<", x),
            ">=" => (y, "<=", x),
            _ => (x, op, y),
        };
        let b = |facts: &Facts, v: &Val| match v {
            Val::C(c) => Some((*c, *c)),
            Val::P(pl) => self.place_bounds(facts, pl),
        };
        let (Some((xl, xh)), Some((yl, yh))) = (b(facts, x), b(facts, y)) else {
            return;
        };
        match op {
            "<" | "<=" => {
                let k = i128::from(op == "<");
                if let Val::P(px) = x {
                    self.set_bounds(facts, px, xl, xh.min(yh - k));
                }
                if let Val::P(py) = y {
                    self.set_bounds(facts, py, yl.max(xl + k), yh);
                }
                if let (Val::P(px), Val::P(py)) = (x, y) {
                    let r = if k == 1 { Rel::Lt } else { Rel::Le };
                    self.add_order(facts, px, py, r);
                }
            }
            "==" => {
                let (lo, hi) = (xl.max(yl), xh.min(yh));
                for v in [x, y] {
                    if let Val::P(pl) = v {
                        self.set_bounds(facts, pl, lo, hi);
                    }
                }
            }
            "!=" => {
                if let (Val::P(px), Val::P(py)) = (x, y) {
                    for k in facts.order.iter_mut() {
                        if (k.0 == *px && k.1 == *py) || (k.0 == *py && k.1 == *px) {
                            k.2 = Rel::Lt;
                        }
                    }
                }
                let (p, c) = match (x, y) {
                    (Val::P(p), Val::C(c)) | (Val::C(c), Val::P(p)) => (p, *c),
                    _ => return,
                };
                let Some((lo, hi)) = self.place_bounds(facts, p) else {
                    return;
                };
                if lo == c {
                    self.set_bounds(facts, p, lo + 1, hi);
                } else if hi == c {
                    self.set_bounds(facts, p, lo, hi - 1);
                }
            }
            _ => {}
        }
    }

    // ----- statements -----

    /// The bounds of `a OP b` (`+`, `-`, `*`) before it's checked to fit:
    /// from those of `a` and `b`, and for `-` from their order.
    fn op_bounds(&self, facts: &Facts, op: &str, a: &Operand, b: &Operand) -> Option<(i128, i128)> {
        let (mut lo, hi) = arith(op, self.bounds(facts, a)?, self.bounds(facts, b)?);
        if op == "-"
            && let (Some(Val::P(x)), Some(Val::P(y))) = (self.val(a), self.val(b))
            && let Some(r) = self.order(facts, &y, &x)
        {
            lo = lo.max(i128::from(r == Rel::Lt));
        }
        Some((lo, hi))
    }

    /// The checks of `s` that `facts` show can't fail.
    fn proven(&self, facts: &Facts, s: &Statement) -> u8 {
        match s {
            Statement::Contract(Operand::Const(Const::Bool(true)), _) => HOLDS,
            Statement::Contract(c, _) => {
                let cmp = c
                    .place()
                    .and_then(|pl| facts.cmps.iter().find(|k| k.0 == *pl));
                match cmp {
                    Some((_, x, op, y)) if self.holds(facts, x, op, y) => HOLDS,
                    _ => 0,
                }
            }
            Statement::CheckIndex(a, i) => self.in_bounds(facts, a, i),
            Statement::Assign(_, Rvalue::Index(a, i, false, _)) => self.in_bounds(facts, a, i),
            Statement::Assign(_, Rvalue::Call(Callee::Array("[]="), args)) if args.len() == 3 => {
                self.in_bounds(facts, &args[0], &args[1])
            }
            Statement::Assign(_, Rvalue::Call(Callee::Fn(id), args)) if args.len() == 1 => {
                match summary(self.p, *id) {
                    Some((t, op @ ("+" | "-"), c)) => {
                        let (tlo, thi) = t.int_range().expect("an integer type");
                        match self.bounds(facts, &args[0]).map(|x| arith(op, x, (c, c))) {
                            Some((lo, hi)) if lo >= tlo && hi <= thi => FITS,
                            _ => 0,
                        }
                    }
                    _ => 0,
                }
            }
            Statement::Assign(_, Rvalue::Call(Callee::Intrinsic(t, name), args)) => {
                let Some((tlo, thi)) = t.int_range() else {
                    return 0;
                };
                let fits = |r: Option<(i128, i128)>| match r {
                    Some((lo, hi)) if lo >= tlo && hi <= thi => FITS,
                    _ => 0,
                };
                match (*name, args.as_slice()) {
                    ("+" | "-" | "*", [a, b]) => fits(self.op_bounds(facts, name, a, b)),
                    ("-", [a]) => fits(self.bounds(facts, a).map(|(lo, hi)| (-hi, -lo))),
                    (conv, [a]) if conv.starts_with("to_") && conv != "to_s" => {
                        let Some(target) = conversion_target(conv) else {
                            return 0;
                        };
                        let (lo, hi) = target.int_range().expect("an integer type");
                        match self.bounds(facts, a) {
                            Some((l, h)) if l >= lo && h <= hi => FITS,
                            _ => 0,
                        }
                    }
                    ("//" | "%" | "/", [a, b]) => {
                        let Some((bl, bh)) = self.bounds(facts, b) else {
                            return 0;
                        };
                        let mut out = 0;
                        if bl > 0 || bh < 0 {
                            out |= NONZERO;
                        }
                        let signed = tlo < 0;
                        let min_ok = self.bounds(facts, a).is_some_and(|(al, _)| al > tlo);
                        if !signed || bl > -1 || bh < -1 || min_ok {
                            out |= NO_MIN_BY_NEG1;
                        }
                        out
                    }
                    _ => 0,
                }
            }
            _ => 0,
        }
    }

    fn in_bounds(&self, facts: &Facts, a: &Operand, i: &Operand) -> u8 {
        let Some(arr) = self.array_place(a) else {
            return 0;
        };
        let Some((lo, hi)) = self.bounds(facts, i) else {
            return 0;
        };
        if lo < 0 {
            return 0;
        }
        let ip = match i {
            Operand::Copy(pl) | Operand::Move(pl, _) => Some(pl),
            _ => None,
        };
        for (n, sized) in &facts.sizes {
            if *sized != arr {
                continue;
            }
            let below = ip.is_some_and(|ip| {
                facts
                    .order
                    .iter()
                    .any(|(x, y, r)| x == ip && y == n && *r == Rel::Lt)
            });
            let n_lo = self.direct_lo(facts, n).unwrap_or(0);
            if below || hi < n_lo {
                return IN_BOUNDS;
            }
        }
        0
    }

    /// What `s` does to the facts (when it doesn't panic).
    fn step(&self, facts: &mut Facts, s: &Statement) {
        // What it reads, before it writes.
        let derived = match s {
            Statement::Assign(d, rv) if self.stable(d) => self.derive(facts, d, rv),
            _ => None,
        };
        // Places it may write.
        let mut writes: Vec<(&Place, bool)> = Vec::new();
        let elements_only = matches!(
            s,
            Statement::Assign(_, Rvalue::Call(Callee::Array("[]=" | "swap!"), _))
        );
        match s {
            Statement::Assign(d, _) | Statement::ScopeEnter(d, _, _) => writes.push((d, false)),
            Statement::ScopeLeave { status, failed, .. } => {
                writes.push((status, false));
                writes.extend(failed.iter().flatten().map(|p| (p, false)));
            }
            Statement::Drop(d, _, _) => writes.push((d, false)),
            _ => {}
        }
        for (k, o) in s.operands().into_iter().enumerate() {
            match o {
                Operand::RefMut(pl) => writes.push((pl, elements_only && k == 0)),
                Operand::Move(pl, _) => writes.push((pl, false)),
                _ => {}
            }
        }
        for (w, elems) in writes {
            forget(facts, w, elems);
        }
        if let Some(f) = derived {
            f(facts);
        }
        // Past a clause that was checked, its condition is true.
        if let Statement::Contract(c, _) = s
            && let Some(pl) = c.place()
            && let Some((_, x, op, y)) = facts.cmps.iter().find(|k| k.0 == *pl).cloned()
        {
            self.assume(facts, &x, op, &y);
        }
    }

    /// The facts an assignment to `d` adds, worked out before it writes.
    #[allow(clippy::type_complexity)]
    fn derive(
        &self,
        facts: &Facts,
        d: &Place,
        rv: &Rvalue,
    ) -> Option<Box<dyn FnOnce(&mut Facts) + '_>> {
        let d = d.clone();
        match rv {
            Rvalue::Use(Operand::Const(Const::Int(v, t))) => {
                let v = normalize(*v, *t)?;
                Some(Box::new(move |f: &mut Facts| self.set_bounds(f, &d, v, v)))
            }
            Rvalue::Use(Operand::Copy(s) | Operand::Move(s, _)) if self.stable(s) => {
                // Everything known about `s` holds for `d` too.
                let s = s.clone();
                let bounds = self
                    .int_place(&s)
                    .and_then(|_| self.place_bounds(facts, &s));
                let order: Vec<_> = facts
                    .order
                    .iter()
                    .filter(|k| k.0 == s || k.1 == s)
                    .cloned()
                    .collect();
                let sizes: Vec<_> = facts.sizes.iter().filter(|k| k.0 == s).cloned().collect();
                let cmps: Vec<_> = facts.cmps.iter().filter(|k| k.0 == s).cloned().collect();
                Some(Box::new(move |f: &mut Facts| {
                    if let Some((lo, hi)) = bounds {
                        self.set_bounds(f, &d, lo, hi);
                    }
                    for (x, y, r) in order {
                        let x = if x == s { d.clone() } else { x };
                        let y = if y == s { d.clone() } else { y };
                        self.add_order(f, &x, &y, r);
                    }
                    for (_, a) in sizes {
                        f.sizes.push((d.clone(), a));
                    }
                    for (_, x, op, y) in cmps {
                        f.cmps.push((d.clone(), x, op, y));
                    }
                }))
            }
            Rvalue::Not(Operand::Copy(c)) => {
                let (_, x, op, y) = facts.cmps.iter().find(|k| k.0 == *c)?.clone();
                Some(Box::new(move |f: &mut Facts| {
                    f.cmps.push((d, x, negate(op), y))
                }))
            }
            // `x.clone`, `x.succ`, `x.pred` on integers: as `x`, `x + 1`, `x - 1`.
            Rvalue::Call(Callee::Fn(id), args) if args.len() == 1 => {
                let (t, op, c) = summary(self.p, *id)?;
                let rv = if op == "=" {
                    Rvalue::Use(args[0].clone())
                } else {
                    Rvalue::Call(
                        Callee::Intrinsic(t, if op == "+" { "+" } else { "-" }),
                        vec![args[0].clone(), Operand::Const(Const::Int(c, t))],
                    )
                };
                self.derive(facts, &d, &rv)
            }
            Rvalue::Call(Callee::Array("size"), args) => {
                let a = self.array_place(args.first()?)?;
                Some(Box::new(move |f: &mut Facts| {
                    self.set_bounds(f, &d, 0, i128::from(i64::MAX));
                    f.sizes.push((d, a));
                }))
            }
            Rvalue::Call(Callee::Intrinsic(t, name), args) => {
                let (tlo, thi) = t.int_range()?;
                let name = *name;
                match (name, args.as_slice()) {
                    ("<" | "<=" | ">" | ">=" | "==" | "!=", [a, b]) => {
                        let (x, y) = (self.val(a)?, self.val(b)?);
                        let op = ["<", "<=", ">", ">=", "==", "!="]
                            .into_iter()
                            .find(|o| *o == name)
                            .expect("a comparison");
                        Some(Box::new(move |f: &mut Facts| f.cmps.push((d, x, op, y))))
                    }
                    ("+" | "-" | "*", [a, b]) => {
                        let (lo, hi) = self.op_bounds(facts, name, a, b)?;
                        // Panics when it doesn't fit: past it, the result does.
                        let (lo, hi) = (lo.max(tlo), hi.min(thi));
                        // `x + c`, `x - c` (c > 0) is above or below `x`, and
                        // so on from what's known about `x`.
                        let mut order = Vec::new();
                        if let (Some(Val::P(x)), Some(Val::C(c))) = (self.val(a), self.val(b)) {
                            let up = (name == "+" && c > 0) || (name == "-" && c < 0);
                            let down = (name == "-" && c > 0) || (name == "+" && c < 0);
                            if up {
                                order.push((x.clone(), None, Rel::Lt));
                                if c.abs() == 1 {
                                    for (p, q, r) in &facts.order {
                                        if *p == x && *r == Rel::Lt {
                                            order.push((q.clone(), Some(true), Rel::Le));
                                        }
                                    }
                                }
                            }
                            if down {
                                order.push((x.clone(), Some(false), Rel::Lt));
                                for (p, q, _) in &facts.order {
                                    if *p == x {
                                        order.push((q.clone(), Some(true), Rel::Lt));
                                    }
                                }
                            }
                        }
                        Some(Box::new(move |f: &mut Facts| {
                            self.set_bounds(f, &d, lo, hi);
                            for (x, below, r) in order {
                                match below {
                                    // x < d
                                    None => self.add_order(f, &x, &d, r),
                                    // d < x (or <=)
                                    Some(_) => self.add_order(f, &d, &x, r),
                                }
                            }
                        }))
                    }
                    ("-", [a]) => {
                        let (lo, hi) = self.bounds(facts, a)?;
                        Some(Box::new(move |f: &mut Facts| {
                            self.set_bounds(f, &d, -hi, -lo)
                        }))
                    }
                    ("&", [a, b]) => {
                        let (al, ah) = self.bounds(facts, a)?;
                        let (bl, bh) = self.bounds(facts, b)?;
                        let hi = match (al >= 0, bl >= 0) {
                            (true, true) => ah.min(bh),
                            (true, false) => ah,
                            (false, true) => bh,
                            (false, false) => return None,
                        };
                        Some(Box::new(move |f: &mut Facts| self.set_bounds(f, &d, 0, hi)))
                    }
                    ("%", [_, b]) => {
                        let (bl, bh) = self.bounds(facts, b)?;
                        // Rounds down: the result has the divisor's sign.
                        let (lo, hi) = if bl > 0 {
                            (0, bh - 1)
                        } else if bh < 0 {
                            (bl + 1, 0)
                        } else {
                            return None;
                        };
                        Some(Box::new(move |f: &mut Facts| {
                            self.set_bounds(f, &d, lo, hi)
                        }))
                    }
                    ("//", [a, b]) => {
                        let (al, ah) = self.bounds(facts, a)?;
                        let (bl, bh) = self.bounds(facts, b)?;
                        if bl <= 0 || bl != bh {
                            return None;
                        }
                        let (lo, hi) = (al.div_euclid(bl), ah.div_euclid(bl));
                        Some(Box::new(move |f: &mut Facts| {
                            self.set_bounds(f, &d, lo, hi)
                        }))
                    }
                    (conv, [a]) if conv.starts_with("to_") => {
                        conversion_target(conv)?;
                        let (lo, hi) = self.bounds(facts, a)?;
                        Some(Box::new(move |f: &mut Facts| {
                            self.set_bounds(f, &d, lo, hi)
                        }))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// The bounds of `x OP y` from those of `x` and `y`. They saturate at
/// `i128`'s ends, which only widens them: `UInt64` bounds multiplied are
/// about 2**128 (a debug build panicked, a release one wrapped).
fn arith(op: &str, (al, ah): (i128, i128), (bl, bh): (i128, i128)) -> (i128, i128) {
    match op {
        "+" => (al.saturating_add(bl), ah.saturating_add(bh)),
        "-" => (al.saturating_sub(bh), ah.saturating_sub(bl)),
        _ => {
            let ps = [
                al.saturating_mul(bl),
                al.saturating_mul(bh),
                ah.saturating_mul(bl),
                ah.saturating_mul(bh),
            ];
            (
                *ps.iter().min().expect("four"),
                *ps.iter().max().expect("four"),
            )
        }
    }
}

fn negate(op: &'static str) -> &'static str {
    match op {
        "<" => ">=",
        "<=" => ">",
        ">" => "<=",
        ">=" => "<",
        "==" => "!=",
        _ => "==",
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

/// A constant's value as a number of its type (the backend writes the
/// same bits, `FnGen::const_value`).
fn normalize(v: i128, t: Prim) -> Option<i128> {
    let (bits, signed) = t.int_bits()?;
    let m = v & ((1i128 << bits) - 1);
    Some(if signed && m >= 1i128 << (bits - 1) {
        m - (1i128 << bits)
    } else {
        m
    })
}

/// Whether `w` is inside an element of array place `a`.
fn in_element(w: &Place, a: &Place) -> bool {
    let n = a.fields.len();
    w.local == a.local
        && w.fields.len() > n
        && w.fields[..n] == a.fields[..]
        && w.fields[n] == INDEX
}

/// The locals a statement reads, or writes only in part, into `out`; and
/// the local it writes whole, if any. Anything that names a local counts
/// as reading it except a whole assignment, so a local is never taken
/// for dead while something may still use it.
fn reads(s: &Statement, out: &mut Vec<u32>) -> Option<u32> {
    let place = |p: &Place, out: &mut Vec<u32>| {
        out.push(p.local.0);
        out.extend(p.indices.iter().map(|l| l.0));
    };
    for o in s.operands() {
        if let Some(p) = o.place() {
            place(p, out);
        }
    }
    match s {
        Statement::Assign(d, _) if d.fields.is_empty() => {
            out.extend(d.indices.iter().map(|l| l.0));
            return Some(d.local.0);
        }
        Statement::Assign(d, _) | Statement::ScopeEnter(d, _, _) | Statement::Drop(d, _, _) => {
            place(d, out)
        }
        Statement::ScopeLeave { status, failed, .. } => {
            place(status, out);
            for p in failed.iter().flatten() {
                place(p, out);
            }
        }
        _ => {}
    }
    None
}

/// For each block, the locals that may be read from its start before
/// they're written whole (backward liveness), sorted. `order` and `rank`
/// are [`Analysis::reverse_postorder`]'s.
fn live_at_start(f: &Function, order: &[usize], rank: &[usize]) -> Vec<Vec<u32>> {
    let n = f.blocks.len();
    let mut preds = vec![Vec::new(); n];
    for &b in order {
        for t in successors(&f.blocks[b].term) {
            preds[t].push(b);
        }
    }
    let mut live: Vec<Vec<u32>> = vec![Vec::new(); n];
    // Ranks of the blocks to work out again, the last in program order first.
    let mut work: std::collections::BTreeSet<usize> = (0..order.len()).collect();
    // The locals live at the point reached, as a list and by local.
    let mut set: Vec<u32> = Vec::new();
    let mut in_set = vec![false; f.locals.len()];
    let mut buf = Vec::new();
    while let Some(r) = work.pop_last() {
        let b = order[r];
        let block = &f.blocks[b];
        fn add(l: u32, set: &mut Vec<u32>, in_set: &mut [bool]) {
            if !std::mem::replace(&mut in_set[l as usize], true) {
                set.push(l);
            }
        }
        for t in successors(&block.term) {
            for &l in &live[t] {
                add(l, &mut set, &mut in_set);
            }
        }
        if let Terminator::If(o, _, _) | Terminator::Return(o) = &block.term
            && let Some(p) = o.place()
        {
            add(p.local.0, &mut set, &mut in_set);
            for l in &p.indices {
                add(l.0, &mut set, &mut in_set);
            }
        }
        for (s, _) in block.stmts.iter().rev() {
            buf.clear();
            if let Some(d) = reads(s, &mut buf) {
                in_set[d as usize] = false;
            }
            for &l in &buf {
                add(l, &mut set, &mut in_set);
            }
        }
        set.retain(|&l| std::mem::replace(&mut in_set[l as usize], false));
        set.sort_unstable();
        if set != live[b] {
            live[b] = std::mem::take(&mut set);
            for &q in &preds[b] {
                work.insert(rank[q]);
            }
        }
        set.clear();
    }
    live
}

/// Leaves out the facts nothing can consult any more: a fact is looked at
/// only from a place being read (a branch on `c` reads `c`'s comparison,
/// then the bounds of its sides; `x`'s bounds read those of `y` where
/// `x < y`; sizes join the places holding one array's size), so one that
/// no chain of facts ties to a local in `live` (sorted) is never looked
/// at again: its locals are written whole, which forgets it, before
/// they're read. Facts about the temporaries of a long loop body would
/// otherwise pile up, and each block would take time in their number.
///
fn prune(facts: &mut Facts, live: &[u32], groups: &mut Groups) {
    if facts.len() == 0 {
        return;
    }
    for (p, _, _) in &facts.bounds {
        groups.join(&[p]);
    }
    for (x, y, _) in &facts.order {
        groups.join(&[x, y]);
    }
    for (n, a) in &facts.sizes {
        groups.join(&[n, a]);
    }
    for (c, x, _, y) in &facts.cmps {
        fn side(v: &Val) -> Option<&Place> {
            match v {
                Val::P(p) => Some(p),
                Val::C(_) => None,
            }
        }
        match (side(x), side(y)) {
            (Some(x), Some(y)) => groups.join(&[c, x, y]),
            (Some(p), None) | (None, Some(p)) => groups.join(&[c, p]),
            (None, None) => groups.join(&[c]),
        }
    }
    for &l in live {
        groups.keep(l);
    }
    facts.bounds.retain(|k| groups.kept(&k.0));
    facts.order.retain(|k| groups.kept(&k.0));
    facts.sizes.retain(|k| groups.kept(&k.0));
    facts.cmps.retain(|k| groups.kept(&k.0));
    groups.clear();
}

/// Locals joined into groups by the facts naming them together, for
/// [`prune`] (union-find, by local; reused between blocks).
struct Groups {
    /// Each local's parent, or `NONE` when no fact names it.
    parent: Vec<u32>,
    /// Whether a group (by its root) holds a live local.
    live: Vec<bool>,
    /// The locals given a parent, to clear.
    touched: Vec<u32>,
}

const NONE: u32 = u32::MAX;

impl Groups {
    fn new(locals: usize) -> Groups {
        Groups {
            parent: vec![NONE; locals],
            live: vec![false; locals],
            touched: Vec::new(),
        }
    }

    fn root(&mut self, mut l: u32) -> u32 {
        while self.parent[l as usize] != l {
            let up = self.parent[self.parent[l as usize] as usize];
            self.parent[l as usize] = up;
            l = up;
        }
        l
    }

    /// Puts the locals of `places` in one group.
    fn join(&mut self, places: &[&Place]) {
        let mut first = None;
        for p in places {
            for l in std::iter::once(p.local.0).chain(p.indices.iter().map(|l| l.0)) {
                if self.parent[l as usize] == NONE {
                    self.parent[l as usize] = l;
                    self.touched.push(l);
                }
                let r = self.root(l);
                match first {
                    None => first = Some(r),
                    Some(f) if f != r => self.parent[r as usize] = f,
                    _ => {}
                }
            }
        }
    }

    /// Marks `l`'s group as one to keep, if a fact names it.
    fn keep(&mut self, l: u32) {
        if self.parent[l as usize] != NONE {
            let r = self.root(l);
            self.live[r as usize] = true;
        }
    }

    fn kept(&mut self, p: &Place) -> bool {
        let r = self.root(p.local.0);
        self.live[r as usize]
    }

    fn clear(&mut self) {
        for l in self.touched.drain(..) {
            self.parent[l as usize] = NONE;
            self.live[l as usize] = false;
        }
    }
}

/// Forgets what was known about `w` and the places in or around it. With
/// `elements`, only `w`'s elements change (`[]=`, `swap!`): its size stays,
/// as it does when `w` is in an element.
fn forget(facts: &mut Facts, w: &Place, elements: bool) {
    facts.bounds.retain(|b| !overlaps(&b.0, w));
    facts
        .order
        .retain(|k| !overlaps(&k.0, w) && !overlaps(&k.1, w));
    facts.sizes.retain(|k| {
        !overlaps(&k.0, w) && ((elements && k.1 == *w) || in_element(w, &k.1) || !overlaps(&k.1, w))
    });
    facts.cmps.retain(|k| {
        !overlaps(&k.0, w)
            && !matches!(&k.1, Val::P(p) if overlaps(p, w))
            && !matches!(&k.3, Val::P(p) if overlaps(p, w))
    });
}

/// What holds at the end of both of two blocks, in `a`'s order.
///
/// Where `b` has many facts, they're looked up by their first place rather
/// than searched one by one: a loop of many branches has as many facts,
/// and searching made each meet take their number squared.
fn meet(a: &Facts, b: &Facts) -> Facts {
    let mut out = Facts::default();
    let bounds = Lookup::new(&b.bounds, |k| &k.0);
    for (p, lo, hi) in &a.bounds {
        if let Some((_, l2, h2)) = bounds.first(p, |_| true) {
            out.bounds.push((p.clone(), (*lo).min(*l2), (*hi).max(*h2)));
        }
    }
    let order = Lookup::new(&b.order, |k| &k.0);
    for (x, y, r) in &a.order {
        if let Some((_, _, r2)) = order.first(x, |k| k.1 == *y) {
            let r = if *r == Rel::Lt && *r2 == Rel::Lt {
                Rel::Lt
            } else {
                Rel::Le
            };
            out.order.push((x.clone(), y.clone(), r));
        }
    }
    let sizes = Lookup::new(&b.sizes, |k| &k.0);
    out.sizes = a
        .sizes
        .iter()
        .filter(|k| sizes.first(&k.0, |m| m == *k).is_some())
        .cloned()
        .collect();
    let cmps = Lookup::new(&b.cmps, |k| &k.0);
    out.cmps = a
        .cmps
        .iter()
        .filter(|k| cmps.first(&k.0, |m| m == *k).is_some())
        .cloned()
        .collect();
    out
}

/// What [`Place`]'s `==` compares, as a key.
type PlaceKey<'a> = (Local, &'a [u32]);

/// Facts to look up by their first place: searched when there are a few,
/// through a map when there are more.
struct Lookup<'a, T> {
    facts: &'a [T],
    place: fn(&T) -> &Place,
    /// Each first place's facts, in their order.
    map: Option<HashMap<PlaceKey<'a>, Vec<&'a T>>>,
}

impl<'a, T> Lookup<'a, T> {
    fn new(facts: &'a [T], place: fn(&T) -> &Place) -> Lookup<'a, T> {
        let map = (facts.len() > 16).then(|| {
            let mut map: HashMap<PlaceKey<'a>, Vec<&'a T>> = HashMap::new();
            for k in facts {
                let p = place(k);
                map.entry((p.local, p.fields.as_slice()))
                    .or_default()
                    .push(k);
            }
            map
        });
        Lookup { facts, place, map }
    }

    /// The first of `p`'s facts that `ok` accepts.
    fn first(&self, p: &Place, ok: impl Fn(&T) -> bool) -> Option<&'a T> {
        match &self.map {
            Some(map) => map
                .get(&(p.local, p.fields.as_slice()))?
                .iter()
                .copied()
                .find(|k| ok(k)),
            None => self.facts.iter().find(|k| (self.place)(k) == p && ok(k)),
        }
    }
}

impl Analysis<'_> {
    /// Moves each bound that changed since `old` to its type's end, so
    /// loops end: `i = 0` and `i += 1` give `i >= 0`, with no upper bound.
    fn widen(&self, old: &Facts, new: &mut Facts) {
        let mut out = Vec::new();
        for (p, lo, hi) in &new.bounds {
            let Some((_, l, h)) = old.bounds.iter().find(|b| b.0 == *p) else {
                continue;
            };
            let Some((tlo, thi)) = self.type_range(p) else {
                continue;
            };
            let lo = if lo < l { tlo } else { *lo };
            let hi = if hi > h { thi } else { *hi };
            if (lo, hi) != (tlo, thi) {
                out.push((p.clone(), lo, hi));
            }
        }
        new.bounds = out;
    }
}

#[cfg(test)]
mod arith_tests {
    use super::arith;

    #[test]
    fn bounds_saturate_instead_of_overflowing() {
        let u64_max = i128::from(u64::MAX);
        let (lo, hi) = arith("*", (0, u64_max), (0, u64_max));
        assert_eq!(lo, 0);
        assert_eq!(hi, i128::MAX);
        assert_eq!(arith("+", (0, i128::MAX), (1, 1)).1, i128::MAX);
        assert_eq!(arith("-", (i128::MIN, 0), (1, 1)).0, i128::MIN);
        assert_eq!(arith("*", (-3, 2), (4, 5)), (-15, 10));
    }
}
