//! The ownership checker (SPEC §1).
//!
//! A forward dataflow over each function's blocks tracks which places may
//! have been moved out or never assigned. On that, it checks:
//!
//! - no use of a moved (E0301) or unassigned (E0302) value; a move in one
//!   branch or one loop iteration counts afterwards;
//! - nothing moves out of a borrow (E0303), including returning (E0304) and
//!   storing (E0305) one, and nothing keeps a value a getter lent (E0306);
//! - nothing changes a read-only borrow (E0307);
//! - in one statement, a place lent for writing isn't used any other way
//!   (E0308). Copies are taken before the borrow starts (two-phase), and
//!   different fields of one value don't overlap (disjoint fields);
//! - no field moves out of a type with `finalize` (E0311).
//!
//! Each error is reported once per variable per function.

use crate::*;
use rain_diagnostics::codes::{
    E0301, E0302, E0303, E0304, E0305, E0306, E0307, E0308, E0311, E0313, E0701, E0702,
};
use rain_diagnostics::{Applicability, Diagnostic};
use std::collections::{BTreeMap, BTreeSet};

/// Checks every function for ownership errors.
pub fn check(p: &Program) -> Vec<Diagnostic> {
    check_where(p, |_| true)
}

/// Like [`check`], for only the functions `wanted` accepts.
pub fn check_where(p: &Program, wanted: impl Fn(&crate::Function) -> bool) -> Vec<Diagnostic> {
    check_each(p, |_, f| wanted(f))
        .into_iter()
        .map(|(_, d)| d)
        .collect()
}

/// Like [`check_where`], with the index of the function each diagnostic
/// came from (`rain check`'s cache keeps results per function); `wanted`
/// gets the index too.
pub fn check_each(
    p: &Program,
    wanted: impl Fn(usize, &crate::Function) -> bool,
) -> Vec<(usize, Diagnostic)> {
    let mut out = Vec::new();
    for (i, f) in p.funcs.iter().enumerate() {
        // An instance of generic code was checked as its check-only copy.
        if f.instance || f.skipped || !wanted(i, f) {
            continue;
        }
        // Temporaries whose value goes on to the return value or into a
        // field: what is assigned to them is returned or stored.
        let mut forwarded = BTreeMap::new();
        for b in &f.blocks {
            for (s, _) in &b.stmts {
                if let Statement::Assign(d, Rvalue::Use(Operand::Move(src, _) | Operand::Copy(src))) =
                    s
                    && src.fields.is_empty()
                    && f.locals[src.local.0 as usize].kind == LocalKind::Temp
                {
                    if f.locals[d.local.0 as usize].kind == LocalKind::Return {
                        forwarded.insert(src.local.0, Dest::Return);
                    } else if !d.fields.is_empty() {
                        forwarded.entry(src.local.0).or_insert(Dest::Store);
                    }
                }
            }
        }
        out.extend(
            Checker {
                p,
                f,
                reported: BTreeSet::new(),
                diags: Vec::new(),
                forwarded,
                hands: hands(f),
                copied: copied(p, f),
            }
            .run()
            .into_iter()
            .map(|d| (i, d)),
        );
    }
    out
}

/// Why a place may be empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Empty {
    /// Never assigned on some path.
    Unassigned,
    /// Moved out at this span.
    Moved(Span),
    /// Dropped where its arena block ends (this span).
    ArenaEnded(Span),
}

/// Places that may be empty: `(local, field path)` → why.
type State = BTreeMap<(u32, Vec<u32>), Empty>;

/// Where a moved value goes, for wording the error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dest {
    Return,
    Store,
    Other,
}

struct Checker<'a> {
    p: &'a Program,
    f: &'a Function,
    reported: BTreeSet<(u32, &'static str)>,
    diags: Vec<Diagnostic>,
    /// Temporaries whose value becomes the return value (an `if` used as
    /// the method's result), so moves into them read as returns.
    /// Temporaries whose value is later returned or stored (see [`check`]).
    forwarded: BTreeMap<u32, Dest>,
    /// What each [`Statement::HandOut`] hands to its block, by number.
    hands: BTreeMap<u32, HandedOut>,
    /// See [`copied`].
    copied: BTreeSet<u32>,
}

/// A [`Statement::HandOut`]'s parts.
struct HandedOut {
    method: String,
    names: Vec<String>,
    /// Where the block is.
    block: Span,
    /// What only the block's parameters may reach while it runs: what they
    /// were lent, and what the caller lent the method `mut`, each with what
    /// it was lent from in turn.
    held: Vec<Place>,
    /// The hand-outs those places were reached through: this one's block
    /// runs inside theirs.
    outer: BTreeSet<u32>,
}

fn within(at: Span, block: Span) -> bool {
    at.file == block.file && block.start <= at.start && at.end <= block.end
}

/// The places a lent local was lent from, `p` first.
fn lenders(f: &Function, p: &Place, copied: &BTreeSet<u32>) -> Vec<Place> {
    let mut out = vec![p.clone()];
    while let Some(last) = out.last()
        && !copied.contains(&last.local.0)
        && let Some(src) = &f.locals[last.local.0 as usize].source
        && out.len() < 64
    {
        out.push(src.clone());
    }
    out
}

fn hands(f: &Function) -> BTreeMap<u32, HandedOut> {
    let mut out = BTreeMap::new();
    for (s, span) in f.blocks.iter().flat_map(|b| &b.stmts) {
        let Statement::HandOut {
            id,
            method,
            names,
            ops,
            lent,
        } = s
        else {
            continue;
        };
        // Only what's lent for writing: another value the block reads may
        // be read by anyone.
        let muts = ops.iter().filter_map(|o| match o {
            Operand::RefMut(p) => Some(p),
            _ => None,
        });
        let held: Vec<Place> = muts
            .chain(lent)
            .flat_map(|p| lenders(f, p, &BTreeSet::new()))
            .collect();
        let outer = held.iter().filter_map(|p| p.hand?.out).collect();
        out.insert(
            *id,
            HandedOut {
                method: method.clone(),
                names: names.clone(),
                block: *span,
                held,
                outer,
            },
        );
    }
    out
}

/// The locals holding a copy-type element read by `[]`: copies of its
/// bytes, independent of the collection they name as their source (see
/// `lent_elements`).
fn copied(p: &Program, f: &Function) -> BTreeSet<u32> {
    f.blocks
        .iter()
        .flat_map(|b| b.stmts.iter())
        .filter_map(|(st, _)| match st {
            Statement::Assign(d, Rvalue::Index(..))
                if d.fields.is_empty() && p.is_copy(&f.locals[d.local.0 as usize].ty) =>
            {
                Some(d.local.0)
            }
            _ => None,
        })
        .collect()
}

/// The places a statement changes, moves out of or drops, with a verb for
/// messages.
fn writes(s: &Statement) -> Vec<(&Place, &'static str)> {
    let mut out = Vec::new();
    for op in s.operands() {
        match op {
            Operand::Move(p, _) => out.push((p, "move")),
            Operand::RefMut(p) => out.push((p, "change")),
            _ => {}
        }
    }
    match s {
        Statement::Assign(d, _) => out.push((d, "assign to")),
        Statement::Drop(p, _, DropReason::Overwrite) => out.push((p, "assign to")),
        Statement::Drop(p, _, _) => out.push((p, "drop")),
        Statement::ScopeLeave { status, failed, .. } => {
            out.push((status, "assign to"));
            out.extend(failed.iter().flatten().map(|p| (p, "assign to")));
        }
        Statement::ScopeEnter(p, _, _) => out.push((p, "assign to")),
        _ => {}
    }
    out
}

fn succs(t: &Terminator) -> Vec<usize> {
    match t {
        Terminator::Goto(b) => vec![b.0 as usize],
        Terminator::If(_, a, b) => vec![a.0 as usize, b.0 as usize],
        Terminator::Return(_) | Terminator::Unreachable => Vec::new(),
    }
}

/// The blocks reachable from the entry in reverse postorder: outside loops,
/// each comes after every block that leads to it, so a dataflow that takes
/// the first block waiting visits each once. An `if`'s else side comes
/// before its then side.
fn block_order(f: &Function) -> Vec<usize> {
    let mut seen = vec![false; f.blocks.len()];
    let mut out = Vec::new();
    // Each block being visited, with its successors still to visit.
    let mut stack = vec![(0, succs(&f.blocks[0].term).into_iter())];
    seen[0] = true;
    while let Some((b, next)) = stack.last_mut() {
        match next.next() {
            Some(s) if !seen[s] => {
                seen[s] = true;
                stack.push((s, succs(&f.blocks[s].term).into_iter()));
            }
            Some(_) => {}
            None => {
                out.push(*b);
                stack.pop();
            }
        }
    }
    out.reverse();
    out
}

/// The locals whose [`State`] each block, or one after it, may look at
/// before the local is assigned as a whole. What the state says of any
/// other local on entry to the block can't matter, so [`Checker::run`]
/// leaves it out: a long `case` has thousands of locals and blocks, and
/// each branch needs only a few.
struct Needed {
    /// The bit of each local some block looks at before assigning it.
    bits: BTreeMap<u32, usize>,
    /// Per block, those locals' bits.
    at: Vec<Vec<u64>>,
}

impl Needed {
    /// `order` is the function's [`block_order`].
    fn new(f: &Function, order: &[usize]) -> Self {
        let mut bits = BTreeMap::new();
        // Per block: the locals it looks at first, and those it assigns.
        let mut looks: Vec<Vec<usize>> = vec![Vec::new(); f.blocks.len()];
        let mut assigns: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); f.blocks.len()];
        for &b in order {
            let block = &f.blocks[b];
            let done = &mut assigns[b];
            let mut look = |l: u32, done: &BTreeSet<u32>| {
                if !done.contains(&l) {
                    let next = bits.len();
                    looks[b].push(*bits.entry(l).or_insert(next));
                }
            };
            for (s, _) in &block.stmts {
                for p in s.operands().into_iter().filter_map(Operand::place) {
                    look(p.local.0, done);
                }
                let mut assign = |p: &Place| {
                    // The rest of the value must be there already.
                    if p.fields.is_empty() {
                        done.insert(p.local.0);
                    } else {
                        look(p.local.0, done);
                    }
                };
                match s {
                    Statement::Assign(p, _) | Statement::ScopeEnter(p, _, _) => assign(p),
                    Statement::ScopeLeave { status, failed, .. } => {
                        assign(status);
                        failed.iter().flatten().for_each(assign);
                    }
                    _ => {}
                }
            }
            if let Terminator::If(op, ..) | Terminator::Return(op) = &block.term
                && let Some(p) = op.place()
            {
                look(p.local.0, done);
            }
        }
        // What the blocks after it look at, less what it assigns: a fixed
        // point, from the last block back.
        let words = bits.len().div_ceil(64);
        let mut at = vec![vec![0u64; words]; f.blocks.len()];
        let own: Vec<Vec<u64>> = looks
            .iter()
            .map(|l| {
                let mut set = vec![0u64; words];
                l.iter().for_each(|i| set[i / 64] |= 1 << (i % 64));
                set
            })
            .collect();
        let mut changed = true;
        while changed {
            changed = false;
            for &b in order.iter().rev() {
                let mut set = vec![0u64; words];
                for s in succs(&f.blocks[b].term) {
                    set.iter_mut().zip(&at[s]).for_each(|(a, x)| *a |= x);
                }
                for i in assigns[b].iter().filter_map(|l| bits.get(l)) {
                    set[i / 64] &= !(1 << (i % 64));
                }
                set.iter_mut().zip(&own[b]).for_each(|(a, x)| *a |= x);
                if set != at[b] {
                    at[b] = set;
                    changed = true;
                }
            }
        }
        Needed { bits, at }
    }

    /// Whether block `b` needs to know the state of local `l`.
    fn has(&self, b: usize, l: u32) -> bool {
        self.bits
            .get(&l)
            .is_some_and(|i| self.at[b][i / 64] & (1 << (i % 64)) != 0)
    }
}

/// The state's entries of one local.
fn of_local(st: &State, l: u32) -> impl Iterator<Item = (&(u32, Vec<u32>), &Empty)> {
    st.range((l, Vec::new())..)
        .take_while(move |((x, _), _)| *x == l)
}

/// The place has a value again: forgets it and its fields being empty.
fn filled(st: &mut State, p: &Place) {
    let gone: Vec<_> = of_local(st, p.local.0)
        .filter(|((_, path), _)| path.starts_with(&p.fields))
        .map(|(k, _)| k.clone())
        .collect();
    for k in &gone {
        st.remove(k);
    }
}

impl Checker<'_> {
    fn run(mut self) -> Vec<Diagnostic> {
        let n = self.f.blocks.len();
        let order = block_order(self.f);
        let mut place_of = vec![0; n];
        for (i, b) in order.iter().enumerate() {
            place_of[*b] = i;
        }
        let needed = Needed::new(self.f, &order);
        let mut entry = State::new();
        for (i, l) in self.f.locals.iter().enumerate() {
            if !matches!(l.kind, LocalKind::Param(_) | LocalKind::SelfParam(_))
                && needed.has(0, i as u32)
            {
                entry.insert((i as u32, Vec::new()), Empty::Unassigned);
            }
        }
        let mut ins: Vec<Option<State>> = vec![None; n];
        ins[0] = Some(entry);
        // Fixed point, without reporting: always the first block waiting,
        // so a block where branches meet waits for all of them.
        let mut work = BTreeSet::from([0]);
        while let Some(i) = work.pop_first() {
            let b = order[i];
            let mut st = ins[b].clone().expect("reached");
            self.block(b, &mut st, false);
            for s in succs(&self.f.blocks[b].term) {
                let mut changed = ins[s].is_none();
                let to = ins[s].get_or_insert_default();
                for (k, v) in st.iter().filter(|((l, _), _)| needed.has(s, *l)) {
                    if !to.contains_key(k) {
                        to.insert(k.clone(), *v);
                        changed = true;
                    }
                }
                if changed {
                    work.insert(place_of[s]);
                }
            }
        }
        // Report, once per reachable block.
        for (b, st) in ins.iter().enumerate() {
            if let Some(st) = st {
                let mut st = st.clone();
                self.block(b, &mut st, true);
            }
        }
        self.handed_out();
        self.lent_elements();
        self.spawn_borrows();
        self.diags
    }

    /// E0308: while a block with a `mut` parameter runs, what the parameter
    /// was lent, and what the caller lent the method `mut`, are reached
    /// only through the block's parameters (SPEC §8). A forward dataflow of
    /// the hand-outs that may be running, merged by union.
    ///
    /// Reads count too: the parameter and the variable it was lent from
    /// are one place under two names, and what flow typing knows about one
    /// name isn't forgotten when the other is changed.
    fn handed_out(&mut self) {
        if self.hands.is_empty() {
            return;
        }
        type Running = BTreeSet<u32>;
        let n = self.f.blocks.len();
        let step = |running: &mut Running, s: &Statement| match s {
            Statement::HandOut { id, .. } => {
                running.insert(*id);
            }
            Statement::HandBack(id) => {
                running.remove(id);
            }
            _ => {}
        };
        let mut ins: Vec<Option<Running>> = vec![None; n];
        ins[0] = Some(Running::new());
        let mut work = vec![0];
        while let Some(b) = work.pop() {
            let mut running = ins[b].clone().expect("reached");
            for (s, _) in &self.f.blocks[b].stmts {
                step(&mut running, s);
            }
            for s in succs(&self.f.blocks[b].term) {
                match &mut ins[s] {
                    None => ins[s] = Some(running.clone()),
                    Some(old) if running.is_subset(old) => continue,
                    Some(old) => old.extend(running.iter().copied()),
                }
                work.push(s);
            }
        }
        // A method called in the block that yields too is lowered here: its
        // own uses of what it was lent are reported at the call, so only
        // when nothing was, there.
        let mut inside = Vec::new();
        for (b, running) in ins.into_iter().enumerate() {
            let Some(mut running) = running else {
                continue;
            };
            let block = &self.f.blocks[b];
            for (s, span) in &block.stmts {
                if !running.is_empty() {
                    let mut used: Vec<&Place> = s
                        .operands()
                        .into_iter()
                        .filter_map(Operand::place)
                        .collect();
                    used.extend(writes(s).into_iter().map(|(p, _)| p));
                    // A name lent from a place reads it where it's used.
                    for p in used {
                        self.check_handed(p, &running, *span, &mut inside);
                    }
                }
                step(&mut running, s);
            }
            if let Terminator::If(op, _, _) | Terminator::Return(op) = &block.term
                && let Some(p) = op.place()
            {
                self.check_handed(p, &running, block.term_span, &mut inside);
            }
        }
        for (id, d) in inside {
            let block = self.hands[&id].block;
            let said = self
                .diags
                .iter()
                .any(|d| d.code.id == E0308.id && d.span.is_some_and(|at| within(at, block)));
            if !said {
                self.diags.push(d);
            }
        }
    }

    /// Reports a use of `p` that reaches what a running block was handed,
    /// other than through that block's parameters.
    fn check_handed(
        &mut self,
        p: &Place,
        running: &BTreeSet<u32>,
        span: Span,
        inside: &mut Vec<(u32, Diagnostic)>,
    ) {
        let reached = lenders(self.f, p, &self.copied);
        for id in running {
            let h = &self.hands[id];
            let through = reached.iter().filter_map(|r| r.hand?.out).any(|out| {
                // This block's parameter, or one of a block running inside
                // it that was lent through it.
                let mut seen = BTreeSet::new();
                let mut todo = vec![out];
                while let Some(o) = todo.pop() {
                    if o == *id {
                        return true;
                    }
                    if seen.insert(o) {
                        todo.extend(self.hands[&o].outer.iter().copied());
                    }
                }
                false
            });
            if through || !h.held.iter().any(|c| reached.iter().any(|r| r.overlaps(c))) {
                continue;
            }
            let names: Vec<String> = h.names.iter().map(|n| format!("`{n}`")).collect();
            let (names, method) = (names.join(" and "), h.method.clone());
            let block = h.block;
            // An argument of a method that yields has a hidden name.
            let hidden =
                |r: &&Place| self.f.locals[r.local.0 as usize].name.as_deref() == Some("%inlined");
            let name = self.name(reached.iter().find(|r| !hidden(r)).unwrap_or(p));
            // The call itself may be refused already.
            let said = self
                .diags
                .iter()
                .any(|d| d.code.id == E0308.id && d.span == Some(span));
            let d = Diagnostic::new(
                &E0308,
                format!("can't use `{name}` in this block: it's lent `mut` to `{method}` until the call ends"),
            )
            .at(span)
            .label("used while the block may change it")
            .help(format!("use what the block is given ({names}), or use `{name}` before or after the call"));
            if !within(span, block) {
                if !inside.iter().any(|(i, _)| i == id) {
                    inside.push((*id, d));
                }
            } else if !said && self.first(p.local.0, "E0308 handed") {
                self.diags.push(d);
            }
            return;
        }
    }

    /// E0702: what a spawned fiber reads in place (a borrowed argument of
    /// [`Rvalue::Spawn`], and what that was lent from) can't be changed,
    /// moved or dropped until its scope's [`Statement::ScopeLeave`]. A
    /// forward dataflow of the places held, merged by union.
    fn spawn_borrows(&mut self) {
        if !self.f.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|(s, _)| matches!(s, Statement::Assign(_, Rvalue::Spawn(..))))
        }) {
            return;
        }
        // Held place → (the scope's local, where it was spawned).
        type Held = BTreeMap<(u32, Vec<u32>), (u32, Span)>;
        let n = self.f.blocks.len();
        let mut ins: Vec<Option<Held>> = vec![None; n];
        ins[0] = Some(Held::new());
        let mut work = vec![0];
        let step = |c: &mut Self, held: &mut Held, s: &Statement, span: Span, report: bool| {
            if report {
                for (p, verb) in writes(s) {
                    let hit = held.iter().find(|((l, path), _)| {
                        *l == p.local.0
                            && (path.starts_with(&p.fields) || p.fields.starts_with(path))
                    });
                    if let Some(((l, path), (_, at))) = hit
                        && c.first(*l, "E0702")
                    {
                        let held_place = Place {
                            local: Local(*l),
                            fields: path.clone(),
                            indices: Vec::new(),
                            lent: false,
                            writable: false,
                            pattern: false,
                            hand: None,
                        };
                        let name = c.name(&held_place);
                        c.diags.push(
                            Diagnostic::new(
                                &E0702,
                                format!("can't {verb} `{name}` while a fiber reads it"),
                            )
                            .at(span)
                            .secondary(*at, format!("this fiber reads `{name}` until the scope ends"))
                            .help(format!("change it before the spawn or after the scope, or move a copy into the fiber: `s.spawn({name}.clone) {{ |v| ... }}` (SPEC §9)")),
                        );
                    }
                }
            }
            match s {
                Statement::Assign(_, Rvalue::Spawn(scope, _, ops, _)) => {
                    let Some(sp) = scope.place() else { return };
                    for op in ops {
                        if let Operand::Ref(p) = op {
                            let mut p = Some(p.clone());
                            while let Some(q) = p {
                                held.insert((q.local.0, q.fields.clone()), (sp.local.0, span));
                                p = c.f.locals[q.local.0 as usize].source.clone();
                            }
                        }
                    }
                }
                Statement::ScopeLeave { scope, .. } => {
                    if let Some(sp) = scope.place() {
                        held.retain(|_, (s, _)| *s != sp.local.0);
                    }
                }
                _ => {}
            }
        };
        while let Some(b) = work.pop() {
            let mut held = ins[b].clone().expect("reached");
            for (s, span) in &self.f.blocks[b].stmts {
                step(self, &mut held, s, *span, false);
            }
            for s in succs(&self.f.blocks[b].term) {
                let merged = match &ins[s] {
                    None => Some(held.clone()),
                    Some(old) => {
                        let mut m = old.clone();
                        let mut changed = false;
                        for (k, v) in &held {
                            if !m.contains_key(k) {
                                m.insert(k.clone(), *v);
                                changed = true;
                            }
                        }
                        changed.then_some(m)
                    }
                };
                if let Some(m) = merged {
                    ins[s] = Some(m);
                    work.push(s);
                }
            }
        }
        for (b, held) in ins.into_iter().enumerate() {
            if let Some(mut held) = held {
                for (s, span) in &self.f.blocks[b].stmts {
                    step(self, &mut held, s, *span, true);
                }
            }
        }
    }

    /// E0313: an array can't change while an element lent from it (a `Lent`
    /// local with a source) is still used later. Backward liveness of those
    /// locals, then a check at each statement that changes a place.
    ///
    /// A copy-type element read by `[]` (a `Hash` value, a `Deque`
    /// element) is a copy of its bytes, independent of the collection, as
    /// `Array#[]`'s copy-type elements are: it's lent only so changing it
    /// is E0307, and the collection may change while it's used
    /// (`h["b"] = h["a"]`, `d.push!(d[0])`).
    fn lent_elements(&mut self) {
        let copied = &self.copied;
        let lent: Vec<(u32, Place)> = self
            .f
            .locals
            .iter()
            .enumerate()
            .filter(|(i, _)| !copied.contains(&(*i as u32)))
            .filter_map(|(i, l)| l.source.clone().map(|s| (i as u32, s)))
            .collect();
        if lent.is_empty() {
            return;
        }
        let ids: BTreeSet<u32> = lent.iter().map(|(i, _)| *i).collect();
        let n = self.f.blocks.len();
        let succs = |b: usize| -> Vec<usize> {
            match &self.f.blocks[b].term {
                Terminator::Goto(t) => vec![t.0 as usize],
                Terminator::If(_, a, c) => vec![a.0 as usize, c.0 as usize],
                _ => Vec::new(),
            }
        };
        let uses = |op: &Operand| -> Option<u32> {
            op.place().map(|p| p.local.0).filter(|l| ids.contains(l))
        };
        // Which lent locals are live entering each block.
        let mut live_in: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); n];
        loop {
            let mut changed = false;
            for b in (0..n).rev() {
                let mut live: BTreeSet<u32> = BTreeSet::new();
                for s in succs(b) {
                    live.extend(live_in[s].iter().copied());
                }
                if let Terminator::If(c, _, _) | Terminator::Return(c) = &self.f.blocks[b].term
                    && let Some(l) = uses(c)
                {
                    live.insert(l);
                }
                for (st, _) in self.f.blocks[b].stmts.iter().rev() {
                    if let Statement::Assign(d, _) = st
                        && d.fields.is_empty()
                    {
                        live.remove(&d.local.0);
                    }
                    for op in st.operands() {
                        if let Some(l) = uses(op) {
                            live.insert(l);
                        }
                    }
                }
                if live != live_in[b] {
                    live_in[b] = live;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // Which lent locals may have been assigned entering each block: one
        // that can't have been yet (a name bound later in a condition, or
        // inside `||`) holds nothing, though it's live where a later use
        // might read it unassigned (E0302 reports that).
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        for b in 0..n {
            for s in succs(b) {
                preds[s].push(b);
            }
        }
        let assigns = |b: usize| -> BTreeSet<u32> {
            self.f.blocks[b]
                .stmts
                .iter()
                .filter_map(|(st, _)| match st {
                    Statement::Assign(d, _) if ids.contains(&d.local.0) => Some(d.local.0),
                    _ => None,
                })
                .collect()
        };
        let mut assigned_in: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); n];
        loop {
            let mut changed = false;
            for (b, ps) in preds.iter().enumerate() {
                let mut a: BTreeSet<u32> = BTreeSet::new();
                for &p in ps {
                    a.extend(assigned_in[p].iter().copied());
                    a.extend(assigns(p));
                }
                if a != assigned_in[b] {
                    assigned_in[b] = a;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // Statements that change an array while an element of it is live.
        for (b, entry) in assigned_in.iter().enumerate() {
            // What may be assigned before each statement of the block.
            let mut before: Vec<BTreeSet<u32>> = Vec::new();
            let mut a = entry.clone();
            for (st, _) in &self.f.blocks[b].stmts {
                before.push(a.clone());
                if let Statement::Assign(d, _) = st
                    && ids.contains(&d.local.0)
                {
                    a.insert(d.local.0);
                }
            }
            let mut live: BTreeSet<u32> = BTreeSet::new();
            for s in succs(b) {
                live.extend(live_in[s].iter().copied());
            }
            if let Terminator::If(c, _, _) | Terminator::Return(c) = &self.f.blocks[b].term
                && let Some(l) = uses(c)
            {
                live.insert(l);
            }
            for (i, (st, span)) in self.f.blocks[b].stmts.iter().enumerate().rev() {
                let mut changes: Vec<&Place> = Vec::new();
                match st {
                    Statement::Assign(d, rv) => {
                        changes.push(d);
                        for op in rv.operands() {
                            if let Operand::RefMut(p) | Operand::Move(p, _) = op {
                                changes.push(p);
                            }
                        }
                    }
                    Statement::Drop(p, _, _) => changes.push(p),
                    // The block may change what it's lent `mut`.
                    Statement::HandOut { ops, .. } => {
                        for op in ops {
                            if let Operand::RefMut(p) = op {
                                changes.push(p);
                            }
                        }
                    }
                    _ => {}
                }
                // The statement that lends a place doesn't change it.
                let defines = match st {
                    Statement::Assign(d, _) if d.fields.is_empty() => Some(d.local.0),
                    _ => None,
                };
                // Lent locals this statement itself reads (an interface value
                // passed next to a change of what it points at).
                let here: BTreeSet<u32> = st.operands().into_iter().filter_map(uses).collect();
                for p in changes {
                    // What a block lent `mut` only reads: E0307 already.
                    if p.hand.is_some_and(|h| h.offered.is_some()) {
                        continue;
                    }
                    for (l, src) in &lent {
                        let same = here.contains(l);
                        if (live.contains(l) || same)
                            && before[i].contains(l)
                            && src.overlaps(p)
                            && p.local.0 != *l
                            && defines != Some(*l)
                        {
                            let name = self.name(src);
                            let as_dyn = matches!(self.f.locals[*l as usize].ty, Ty::Dyn(_));
                            if self.first(src.local.0, "E0313") {
                                let bound = self.f.locals[*l as usize].name.clone();
                                let temp = (p.local == src.local)
                                    .then(|| self.temp_desc(src.local.0))
                                    .flatten();
                                let d = if let Some((what, ty, text)) = temp {
                                    // What's lent from is a temporary, which
                                    // code can't name (SPEC §4, Q23a).
                                    let who = match bound.as_deref() {
                                        Some(a) if src.pattern && !a.starts_with('%') => {
                                            format!(
                                                "`{a}` is lent from it and still used afterwards"
                                            )
                                        }
                                        _ => "an element lent from it is still used afterwards"
                                            .to_string(),
                                    };
                                    let (msg, label) = if matches!(st, Statement::Drop(..)) {
                                        (
                                            format!("{what} is dropped here, but {who}"),
                                            "dropped here".to_string(),
                                        )
                                    } else {
                                        (
                                            format!("can't change {what} here: {who}"),
                                            format!("changes {what}"),
                                        )
                                    };
                                    Diagnostic::new(&E0313, msg)
                                        .at(*span)
                                        .label(label)
                                        .help(temp_help(&ty, text.as_deref()))
                                } else if bound.as_deref() == Some("%inlined") {
                                    // A read-only argument of a method that
                                    // yields, whose block runs inside it.
                                    Diagnostic::new(&E0313, format!("can't change `{name}` here: it's lent to a method that yields until that call ends"))
                                        .at(*span)
                                        .label(format!("changes `{name}`"))
                                        .help(format!("change `{name}` after the call, or pass a copy (`{name}.clone`)"))
                                } else if bound.as_deref() == Some("%chain") {
                                    // What an iterator chain borrows (SPEC §14).
                                    Diagnostic::new(&E0313, format!("can't change `{name}` here: an iterator chain borrows it until the chain is used up"))
                                        .at(*span)
                                        .label(format!("changes `{name}`"))
                                        .help(format!("change `{name}` after the statement that uses the chain up, or let the chain borrow a copy (`{name}.clone`)"))
                                } else if let Some(at) = self.f.locals[*l as usize].span {
                                    // A name given to a lent value
                                    // (`best = names[0]`, SPEC §4): where
                                    // it was given can copy instead.
                                    let decl = &self.f.locals[*l as usize];
                                    let changed = self.name(p);
                                    let who = match &decl.name {
                                        Some(a) => format!("`{a}` is"),
                                        None => "a value is".to_string(),
                                    };
                                    Diagnostic::new(&E0313, format!("can't change `{changed}` here: {who} lent from it and still used afterwards"))
                                        .at(*span)
                                        .label(format!("changes `{changed}`"))
                                        .secondary(at, "lent here")
                                        .fix(
                                            "keep a copy",
                                            Span::at(at.file, at.end as usize),
                                            ".clone",
                                            if decl.ty == Ty::Prim(Prim::String) {
                                                Applicability::Auto
                                            } else {
                                                Applicability::Suggestion
                                            },
                                        )
                                        .help(match &decl.name {
                                            Some(a) => format!("finish with `{a}` first, or give it a copy (`.clone`)"),
                                            None => "finish with it first, or keep a copy (`.clone`)".to_string(),
                                        })
                                } else if let Some(a) = bound.filter(|_| src.pattern) {
                                    // A condition binding (`if a = author`).
                                    let changed = self.name(p);
                                    let from = if changed == name {
                                        String::new()
                                    } else {
                                        format!(" (`{a}` is lent from `{name}`)")
                                    };
                                    Diagnostic::new(&E0313, format!("can't change `{changed}` here: `{a}` is lent from it and still used afterwards{from}"))
                                        .at(*span)
                                        .label(format!("changes `{changed}`"))
                                        .help(format!("finish with `{a}` first, or keep a copy (`{a}.clone`); to take the value instead, bind it with `{a} = {name}.take!`"))
                                } else if src.pattern {
                                    Diagnostic::new(&E0313, format!("can't change `{name}` here: a name bound to a part of it is still used afterwards"))
                                        .at(*span)
                                        .label(format!("changes `{name}`"))
                                        .help("finish with the bound name first, or bind a copy (`.clone`)")
                                } else if self.lent_as_union(*l, src) {
                                    // Lent for one call's arguments only.
                                    Diagnostic::new(&E0313, format!("can't change `{name}` here: it's lent to a union parameter of the same call"))
                                        .at(*span)
                                        .label(format!("changes `{name}`"))
                                        .help("pass the arguments in separate statements, or pass a copy (`.clone`)")
                                } else if as_dyn {
                                    let when = if same {
                                        "in this same call"
                                    } else {
                                        "that is still used"
                                    };
                                    Diagnostic::new(&E0313, format!("can't change `{name}` here: it's lent as an interface value {when}"))
                                        .at(*span)
                                        .label(format!("changes `{name}`"))
                                        .help("pass the arguments in separate statements, or pass a copy (`.clone`)")
                                } else {
                                    Diagnostic::new(&E0313, format!("can't change `{name}` here: an element lent from it is still used afterwards"))
                                        .at(*span)
                                        .label(format!("changes `{name}`"))
                                        .help("finish with the element first, or keep a copy of what you need (`.clone`)")
                                };
                                self.diags.push(d);
                            }
                        }
                    }
                }
                if let Statement::Assign(d, _) = st
                    && d.fields.is_empty()
                {
                    live.remove(&d.local.0);
                }
                for op in st.operands() {
                    if let Some(l) = uses(op) {
                        live.insert(l);
                    }
                }
            }
        }
    }

    fn block(&mut self, b: usize, st: &mut State, report: bool) {
        let block = &self.f.blocks[b];
        for (s, span) in &block.stmts {
            self.statement(s, *span, st, report);
        }
        match &block.term {
            Terminator::If(op, ..) => {
                self.use_operand(op, block.term_span, st, report, Dest::Other)
            }
            Terminator::Return(op) => {
                self.use_operand(op, block.term_span, st, report, Dest::Return)
            }
            _ => {}
        }
    }

    fn statement(&mut self, s: &Statement, span: Span, st: &mut State, report: bool) {
        if report && !matches!(s, Statement::HandOut { .. }) {
            self.exclusivity(s, span);
        }
        match s {
            // The `yield` is checked where the method is defined; here only
            // whether the caller may lend it for writing.
            Statement::HandOut { ops, .. } => {
                for op in ops {
                    if let Operand::RefMut(p) = op
                        && report
                    {
                        self.check_mutation(p, span, "lend {} for writing");
                    }
                }
            }
            Statement::HandBack(_) => {}
            Statement::Assign(dest, rv) => {
                let dest_kind = self.f.locals[dest.local.0 as usize].kind;
                let into = match (dest_kind, rv) {
                    (_, Rvalue::Struct(..)) => Dest::Store,
                    (LocalKind::Return, _) => Dest::Return,
                    _ if dest.fields.is_empty() && self.forwarded.contains_key(&dest.local.0) => {
                        self.forwarded[&dest.local.0]
                    }
                    _ if !dest.fields.is_empty() => Dest::Store,
                    _ => Dest::Other,
                };
                let into = if matches!(rv, Rvalue::Call(..)) {
                    Dest::Other
                } else {
                    into
                };
                for op in rv.operands() {
                    self.use_operand(op, span, st, report, into);
                }
                if report {
                    self.check_mutation(dest, span, "change {}");
                }
                // A field assignment needs the rest of the value to be there.
                if !dest.fields.is_empty() {
                    let base = Place::local(dest.local);
                    if let Some(why) = self.empty_ancestor(dest, st)
                        && report
                    {
                        self.report_empty(&base, why, span);
                    }
                }
                filled(st, dest);
            }
            Statement::Puts(op) | Statement::Assert(op) | Statement::Panic(op) => {
                self.use_operand(op, span, st, report, Dest::Other)
            }
            Statement::AssertEq {
                cond,
                actual,
                expected,
                ..
            } => {
                for op in [cond, actual, expected] {
                    self.use_operand(op, span, st, report, Dest::Other);
                }
            }
            Statement::Contract(cond, message) => {
                for op in [cond, message] {
                    self.use_operand(op, span, st, report, Dest::Other);
                }
            }
            Statement::CheckIndex(a, i) => {
                for op in [a, i] {
                    self.use_operand(op, span, st, report, Dest::Other);
                }
            }
            Statement::CheckKey(i) => self.use_operand(i, span, st, report, Dest::Other),
            // A value of an arena block is gone once the block ends.
            Statement::Drop(p, _, DropReason::Arena) => {
                st.insert((p.local.0, p.fields.clone()), Empty::ArenaEnded(span));
            }
            Statement::Drop(..) => {}
            Statement::ArenaEnter(Some(o)) => self.use_operand(o, span, st, report, Dest::Other),
            Statement::ArenaEnter(None) | Statement::ArenaLeave | Statement::AllocAt(_) => {}
            Statement::FiberFail => {}
            Statement::Detach(_, ops) => {
                for op in ops {
                    self.use_operand(op, span, st, report, Dest::Store);
                }
            }
            Statement::Hold(ops) => {
                for op in ops {
                    self.use_operand(op, span, st, report, Dest::Other);
                }
            }
            Statement::ScopeCancel(o) => self.use_operand(o, span, st, report, Dest::Other),
            Statement::ScopeEnter(p, t, _) => {
                if let Some(t) = t {
                    self.use_operand(t, span, st, report, Dest::Other);
                }
                filled(st, p);
            }
            Statement::ScopeLeave {
                scope,
                status,
                failed,
            } => {
                self.use_operand(scope, span, st, report, Dest::Other);
                for p in std::iter::once(status).chain(failed.iter().flatten()) {
                    filled(st, p);
                }
            }
        }
    }

    /// The reason the place may be empty: it, a field of it, or a value containing it.
    fn empty_overlapping(&self, place: &Place, st: &State) -> Option<Empty> {
        of_local(st, place.local.0)
            .find(|((_, path), _)| {
                let n = path.len().min(place.fields.len());
                path[..n] == place.fields[..n]
            })
            .map(|(_, w)| *w)
    }

    /// The reason a strict prefix of the place may be empty.
    fn empty_ancestor(&self, place: &Place, st: &State) -> Option<Empty> {
        (0..place.fields.len()).find_map(|k| {
            st.get(&(place.local.0, place.fields[..k].to_vec()))
                .copied()
        })
    }

    fn use_operand(&mut self, op: &Operand, span: Span, st: &mut State, report: bool, into: Dest) {
        let Some(place) = op.place() else { return };
        if let Some(why) = self.empty_overlapping(place, st) {
            if report {
                self.report_empty(place, why, op_span(op, span));
            }
            // Don't repeat the error at later uses.
            filled(st, &Place::local(place.local));
            return;
        }
        match op {
            Operand::Move(p, mspan) => {
                if self.check_move(p, *mspan, into, report) {
                    filled(st, p);
                    st.insert((p.local.0, p.fields.clone()), Empty::Moved(*mspan));
                }
            }
            Operand::RefMut(p) if report => self.check_mutation(p, span, "lend {} for writing"),
            _ => {}
        }
    }

    /// Checks a move is allowed; returns whether the place is now empty.
    fn check_move(&mut self, p: &Place, span: Span, into: Dest, report: bool) -> bool {
        let kind = self.f.locals[p.local.0 as usize].kind;
        let name = self.name(p);
        let ty = self.p.place_ty(self.f, p);
        let is_string = ty == Ty::Prim(Prim::String);
        if p.lent {
            if report && self.first(p.local.0, "E0306") {
                let decl = &self.f.locals[p.local.0 as usize];
                let mut binding = None;
                let what = if p.hand.is_some() {
                    format!("`{name}` is lent to this block, so it can't be kept")
                } else if p.pattern {
                    format!(
                        "this part of `{}` is lent by the `case` pattern, so it can't be kept",
                        self.bound_from(p)
                    )
                } else if let Some(src) = decl.source.clone().filter(|s| s.pattern) {
                    let from = self.name(&src);
                    match &decl.name {
                        Some(a) => {
                            // `if a = author`: say how to keep it.
                            let take = self.can_take(&src);
                            binding = Some(if take {
                                format!(
                                    "keep a copy (`{a}.clone`), or move the value out of `{from}` where it's bound: `{a} = {from}.take!`"
                                )
                            } else {
                                format!(
                                    "keep a copy (`{a}.clone`); `{from}` is only borrowed here, so its value can't be moved out"
                                )
                            });
                            format!("`{a}` is lent from `{from}`, so it can't be kept")
                        }
                        None => format!(
                            "`{from}` is lent where it's read, so a name bound to it can't keep it"
                        ),
                    }
                } else if let Some(src) = decl.source.clone() {
                    let (part, from) = self.lent_from(&src);
                    format!("this {part} of `{from}` is lent where it's read, so it can't be kept")
                } else if self.collection_in(p).is_some() {
                    let (part, from) = self.lent_from(p);
                    format!("this {part} of `{from}` is lent where it's read, so it can't be kept")
                } else if p.fields.contains(&DEREF) {
                    format!(
                        "the value in `{}` is lent where it's read, so it can't be kept",
                        self.local_name(p.local)
                    )
                } else if p.fields.contains(&INDEX) {
                    format!("this element of `{name}` is lent where it's read, so it can't be kept")
                } else if kind == LocalKind::Lent {
                    format!("`{name}` is a constant, lent where it's read, so it can't be kept")
                } else {
                    format!("`{name}` is lent by a getter, so it can't be kept")
                };
                let mut d = Diagnostic::new(&E0306, what)
                    .at(span)
                    .label("lent for this expression only");
                d = if let Some(help) = binding {
                    d.fix(
                        "keep a copy",
                        Span::at(span.file, span.end as usize),
                        ".clone",
                        if is_string {
                            Applicability::Auto
                        } else {
                            Applicability::Suggestion
                        },
                    )
                    .help(help)
                } else if is_string {
                    d.fix(
                        "keep a copy",
                        Span::at(span.file, span.end as usize),
                        ".clone",
                        Applicability::Auto,
                    )
                } else {
                    d.fix(
                        "keep a copy",
                        Span::at(span.file, span.end as usize),
                        ".clone",
                        Applicability::Suggestion,
                    )
                    .help("keep a copy (`.clone`; structs and classes get it from `@[Derive(Clone)]`), or read it where it's needed")
                };
                self.diags.push(d);
            }
            return false;
        }
        let borrowed = matches!(
            kind,
            LocalKind::Param(ParamKind::Read | ParamKind::Mut)
                | LocalKind::SelfParam(ParamKind::Read | ParamKind::Mut)
        );
        if borrowed && self.is_capture(p) {
            if report && self.first(p.local.0, "E0303") {
                let what = match into {
                    Dest::Return => "return",
                    Dest::Store => "store",
                    Dest::Other => "move",
                };
                let mut d = Diagnostic::new(
                    &E0303,
                    format!("can't {what} `{name}`: a proc only reads what it captures, so it can run again"),
                )
                .at(span)
                .label("captured by the proc");
                d = if is_string {
                    d.fix(
                        "use a copy",
                        Span::at(span.file, span.end as usize),
                        ".clone",
                        Applicability::Suggestion,
                    )
                    .help("copy it with `.clone` (SPEC §8)")
                } else {
                    d.help("copy it, or give the proc a value it can copy (SPEC §8)")
                };
                self.diags.push(d);
            }
            return false;
        }
        if borrowed {
            if report {
                let (code, msg, key) = match into {
                    Dest::Return => (
                        &E0304,
                        format!(
                            "can't return `{name}`: it's borrowed, and borrows end with the call"
                        ),
                        "E0304",
                    ),
                    Dest::Store => (
                        &E0305,
                        format!("can't store `{name}`: it's borrowed, and fields own their values"),
                        "E0305",
                    ),
                    Dest::Other => (
                        &E0303,
                        format!("can't move `{name}` out: it's only borrowed"),
                        "E0303",
                    ),
                };
                if let Some((kept, copy_fix)) = self
                    .proc_note(span)
                    .map(|n| (n.kept_by.clone(), n.copy_fix.clone()))
                    && self.first(p.local.0, key)
                {
                    let base = self.f.locals[p.local.0 as usize]
                        .name
                        .clone()
                        .unwrap_or_default();
                    let kept = kept.unwrap_or_default();
                    let (holder, noun, before) = (kept.phrase(), kept.noun(), kept.before());
                    let copy = format!("{base}_copy = {base}.clone");
                    let width = copy.len() + 2;
                    let mut d = Diagnostic::new(
                        code,
                        format!("can't move `{base}` into {holder}: `{base}` is borrowed, and the {noun} must own what it captures"),
                    )
                    .at(span)
                    .label(format!("`{base}` is captured here"))
                    .note(format!("a {noun} is kept to run later, after this method's borrows end, so what it captures is moved in (SPEC §8)"));
                    // A proc can't be copied: it owns its captures.
                    let is_proc =
                        matches!(&ty, Ty::Dyn(x) if self.p.dyns[*x as usize].name.contains(" -> "));
                    d = if is_proc {
                        d.help(format!(
                            "take ownership with `own {base} : ...` (a proc can't be copied)"
                        ))
                    } else {
                        d.help(format!(
                            "take ownership with `own {base} : ...`, or capture a copy: `.clone` it before the {noun}, and use the copy inside{}:\n{copy:<width$}{before}\n{:<width$}# inside the {noun}, in place of `{base}`",
                            if is_string { "" } else { " (structs and classes get `clone` from `@[Derive(Clone)]`)" },
                            format!("... {base}_copy ...")
                        ))
                    };
                    let fix = if is_proc {
                        None
                    } else {
                        copy_fix.and_then(|c| c.edits(&base))
                    };
                    self.diags.push(with_copy_fix(d, &base, fix));
                } else if self.first(p.local.0, key) {
                    let owner = if matches!(kind, LocalKind::SelfParam(_)) {
                        "or consume `self` in an `into_` method".to_string()
                    } else if self.f.name == "spawned block" {
                        // A fiber's capture: what it should own is passed in.
                        let base = self.f.locals[p.local.0 as usize]
                            .name
                            .clone()
                            .unwrap_or_default();
                        format!(
                            "or pass it to the fiber to own: `s.spawn({base}) {{ |{base}| ... }}`"
                        )
                    } else {
                        let base = self.f.locals[p.local.0 as usize]
                            .name
                            .clone()
                            .unwrap_or_default();
                        format!("or take ownership with `own {base} : ...`")
                    };
                    let mut d = Diagnostic::new(code, msg).at(span).label("borrowed here");
                    d = if is_string {
                        d.fix(
                            "use a copy",
                            Span::at(span.file, span.end as usize),
                            ".clone",
                            Applicability::Suggestion,
                        )
                        .help(format!("copy it with `.clone`, {owner}"))
                    } else {
                        d.help(format!("copy it, {owner}"))
                    };
                    self.diags.push(d);
                }
            }
            return false;
        }
        // Fields of a type with `finalize` stay put.
        for k in 0..p.fields.len() {
            let prefix = Place {
                local: p.local,
                fields: p.fields[..k].to_vec(),
                indices: Vec::new(),
                lent: false,
                writable: false,
                pattern: false,
                hand: None,
            };
            if let Ty::Struct(s) = self.p.place_ty(self.f, &prefix)
                && self.p.structs[s as usize].finalize.is_some()
            {
                if report && self.first(p.local.0, "E0311") {
                    let tn = self.p.structs[s as usize].name.clone();
                    let mut d = Diagnostic::new(&E0311, format!("can't move `{name}` out of {tn}: {tn} has `finalize`, which needs all its fields"))
                            .at(span);
                    if is_string {
                        d = d.fix(
                            "use a copy",
                            Span::at(span.file, span.end as usize),
                            ".clone",
                            Applicability::Suggestion,
                        );
                    }
                    self.diags.push(d);
                }
                return false;
            }
        }
        true
    }

    /// Changing (or lending for writing) something borrowed read-only.
    fn check_mutation(&mut self, p: &Place, span: Span, verb: &str) {
        if let Some(at) = p.hand.and_then(|h| h.offered) {
            if self.first(p.local.0, "E0307") {
                self.diags.push(
                    Diagnostic::new(
                        &E0307,
                        format!(
                            "can't {}: the block doesn't take it `mut`",
                            verb.replace("{}", "it")
                        ),
                    )
                    .at(span)
                    .secondary(at, "only read here")
                    .fix(
                        "add `mut`",
                        Span::at(at.file, at.start as usize),
                        "mut ",
                        Applicability::Auto,
                    ),
                );
            }
            return;
        }
        // Through a `Shared` handle: `borrow_mut` is checked at run time.
        if p.fields.contains(&DEREF) {
            if !p.writable && self.first(p.local.0, "E0307") {
                let name = self.local_name(p.local);
                self.diags.push(
                    Diagnostic::new(
                        &E0307,
                        format!(
                            "can't {}: `borrow` lends the value in `{name}` for reading",
                            verb.replace("{}", "it")
                        ),
                    )
                    .at(span)
                    .help("use `borrow_mut` to change it"),
                );
            }
            return;
        }
        if self.is_capture(p) && self.f.name != "spawned block" {
            if self.first(p.local.0, "E0307") {
                let name = self.name(p);
                let kept = self
                    .env_note(p.local)
                    .and_then(|n| n.kept_by.clone())
                    .unwrap_or_default();
                let first = Place {
                    local: p.local,
                    fields: p.fields[..1].to_vec(),
                    indices: Vec::new(),
                    lent: false,
                    writable: false,
                    pattern: false,
                    hand: None,
                };
                let ty = self.p.place_ty(self.f, &first);
                let tn = self.p.ty_name(&ty);
                let var = self.name(&first);
                self.diags.push(
                    Diagnostic::new(
                        &E0307,
                        format!(
                            "can't {}: {} can't change what it captured",
                            verb.replace("{}", &format!("`{name}`")),
                            kept.phrase()
                        ),
                    )
                    .at(span)
                    .note(kept.why_reads_only())
                    .help(rain_hir::shared_capture_help(&var, &tn, &kept)),
                );
            }
            return;
        }
        if self.is_capture(p) {
            if self.first(p.local.0, "E0307") {
                let name = self.name(p);
                self.diags.push(
                    Diagnostic::new(&E0307, format!("can't {}: a proc only reads what it captures", verb.replace("{}", &format!("`{name}`"))))
                        .at(span)
                        .help("change a copy inside the proc, or change it outside before making the proc (SPEC §8)"),
                );
            }
            return;
        }
        let kind = self.f.locals[p.local.0 as usize].kind;
        let name = self.name(p);
        if p.pattern {
            if self.first(p.local.0, "E0307") {
                let from = self.bound_from(p);
                self.diags.push(
                    Diagnostic::new(&E0307, format!("can't {}: a `case` pattern only lends part of `{from}` for reading", verb.replace("{}", "it")))
                        .at(span)
                        .help(format!("change `{from}` itself, or copy the part into a variable and change the copy")),
                );
            }
            return;
        }
        if p.lent
            && let Some(src) = self.f.locals[p.local.0 as usize]
                .source
                .clone()
                .filter(|s| s.pattern)
        {
            if self.first(p.local.0, "E0307") {
                let from = self.name(&src);
                self.diags.push(
                    Diagnostic::new(&E0307, format!("can't {}: a name for a lent value only reads `{from}`", verb.replace("{}", "it")))
                        .at(span)
                        .help(format!("change `{from}` itself, or copy it into a variable (`.clone`) and change the copy")),
                );
            }
            return;
        }
        if p.lent && !p.writable && kind == LocalKind::Lent {
            if self.first(p.local.0, "E0307") {
                let d = match self.f.locals[p.local.0 as usize].source.clone() {
                    Some(src) => {
                        let (part, from) = self.lent_from(&src);
                        let key = if part == "value" { "key" } else { "i" };
                        let whole = Place::local(p.local);
                        // Changing part of a copy-type value: Rain's idiom
                        // is to read it, change the copy, and write it back.
                        let help = if !p.fields.is_empty()
                            && self.p.is_copy(&self.p.place_ty(self.f, &whole))
                        {
                            format!(
                                "change a copy and write it back (`v = {from}[{key}]`, change `v`, then `{from}[{key}] = v`)"
                            )
                        } else {
                            format!("replace it instead (`{from}[{key}] = new_value`)")
                        };
                        Diagnostic::new(
                            &E0307,
                            format!("can't change a{} {part} of `{from}` through `[]`: indexing only lends it for reading", if part == "element" { "n" } else { "" }),
                        )
                        .at(span)
                        .help(help)
                    }
                    None => Diagnostic::new(
                        &E0307,
                        format!(
                            "can't {}: constants can't be changed",
                            verb.replace("{}", &format!("`{name}`"))
                        ),
                    )
                    .at(span)
                    .help("copy it into a variable with `.clone` and change the copy"),
                };
                self.diags.push(d);
            }
            return;
        }
        if p.lent && !p.writable {
            if self.first(p.local.0, "E0307") {
                self.diags.push(
                    Diagnostic::new(&E0307, format!("can't {}: a getter only lends it for reading", verb.replace("{}", &format!("`{name}`"))))
                        .at(span)
                        .help("declare the field with `property` to change it through a setter, or add a `!` method to the type"),
                );
            }
            return;
        }
        let d = match kind {
            LocalKind::Param(ParamKind::Read) => {
                let base = self.f.locals[p.local.0 as usize]
                    .name
                    .clone()
                    .unwrap_or_default();
                Diagnostic::new(&E0307, format!("can't {}: `{base}` is borrowed read-only", verb.replace("{}", &format!("`{name}`"))))
                    .at(span)
                    .help(format!("declare the parameter `mut {base} : ...` (callers then write `mut` too), or `own {base} : ...` to take ownership"))
            }
            LocalKind::SelfParam(ParamKind::Read) => {
                let method = self
                    .f
                    .name
                    .rsplit_once('#')
                    .map_or(self.f.name.as_str(), |(_, m)| m)
                    .to_string();
                Diagnostic::new(
                    &E0307,
                    format!(
                        "can't {}: `{method}` borrows `self` read-only",
                        verb.replace("{}", &format!("`{name}`"))
                    ),
                )
                .at(span)
                .help(match method.strip_suffix('?') {
                    // A question can't change what it's asked about
                    // (as decided 2026-12-13).
                    Some(stem) => format!(
                        "a `?` method only reads `self`; rename it `{stem}!` if asking may change it, or do the change first (call the `!` method before asking) or pass what it changes as a `mut` argument, so the question stays read-only"
                    ),
                    None => format!(
                        "only methods ending in `!` change `self`; rename it `{method}!`"
                    ),
                })
            }
            _ => return,
        };
        if self.first(p.local.0, "E0307") {
            self.diags.push(d);
        }
    }

    /// E0308: a place lent for writing and used another way in one statement.
    /// The place a lent local points at (following chains of lends), or the
    /// place itself. A value lent as an interface value (`dyn`) is a
    /// separate local whose source is the value, so two operands of one
    /// call can name the same value through different locals.
    fn lent_root(&self, p: &Place) -> Place {
        let mut cur = p.clone();
        for _ in 0..64 {
            let d = &self.f.locals[cur.local.0 as usize];
            match (&d.source, d.kind) {
                (Some(src), LocalKind::Lent) => cur = src.clone(),
                _ => break,
            }
        }
        cur
    }

    fn exclusivity(&mut self, s: &Statement, span: Span) {
        let ops = s.operands();
        for (i, a) in ops.iter().enumerate() {
            let Operand::RefMut(pa) = a else { continue };
            let ra = self.lent_root(pa);
            for (j, b) in ops.iter().enumerate() {
                if i == j {
                    continue;
                }
                let pb = match b {
                    Operand::Ref(p) | Operand::RefMut(p) | Operand::Move(p, _) => p,
                    _ => continue,
                };
                let rb = self.lent_root(pb);
                // A read operand that is itself lent is E0313's; here only a
                // write through a lent interface value needs its root.
                if (pa.overlaps(pb) || (ra != *pa && ra.overlaps(&rb)))
                    && (j > i || !matches!(b, Operand::RefMut(_)))
                    && self.first(pa.local.0, "E0308")
                {
                    // Name what was lent, not a hidden interface-value temporary.
                    let (na, nb) = if ra != *pa {
                        (self.name(&ra), self.name(&rb))
                    } else {
                        (self.name(pa), self.name(pb))
                    };
                    let other = if na == nb {
                        String::new()
                    } else {
                        format!(" (as `{nb}`)")
                    };
                    let msg = match b {
                        Operand::RefMut(_) => {
                            format!("`{na}` is lent for writing twice in the same call")
                        }
                        Operand::Move(..) => format!(
                            "`{na}` is lent for writing and also moved{other} in the same call"
                        ),
                        _ => format!(
                            "`{na}` is lent for writing and also read{other} in the same call"
                        ),
                    };
                    self.diags.push(
                        Diagnostic::new(&E0308, msg)
                            .at(span)
                            .help("pass different values, or copy one first; different fields of one value may be lent at once"),
                    );
                }
            }
        }
    }

    fn report_empty(&mut self, place: &Place, why: Empty, span: Span) {
        let name = self.name(place);
        let base = self.f.locals[place.local.0 as usize]
            .name
            .clone()
            .unwrap_or_else(|| name.clone());
        match why {
            Empty::Unassigned => {
                if self.first(place.local.0, "E0302") {
                    // `if (a = x) && (b = y)`: `b` is assigned only when
                    // `a` isn't nil (SPEC §4).
                    let help = if self.f.locals[place.local.0 as usize].binding {
                        format!(
                            "`{base}` is bound in a condition, so it has a value only where its part of the condition ran: use it in the branch taken when the whole `&&` is true (inside `||`, the other side may have made it true), or give it a value before the condition"
                        )
                    } else {
                        format!("give `{base}` a value on every path before this point")
                    };
                    self.diags.push(
                        Diagnostic::new(
                            &E0302,
                            format!("`{base}` may be used before it's assigned"),
                        )
                        .at(span)
                        .help(help),
                    );
                }
            }
            Empty::ArenaEnded(at) => {
                if self.first(place.local.0, "E0701") {
                    self.diags.push(
                        Diagnostic::new(&E0701, format!("`{base}` was allocated in an arena block that has ended"))
                            .at(span)
                            .label("used here")
                            .secondary(at, "the arena block ends here")
                            .help("keep a copy made inside the block (`.clone` into a variable from outside it), or use the value inside the block"),
                    );
                }
            }
            Empty::Moved(at) if self.proc_note(at).is_some() => {
                if self.first(place.local.0, "E0301") {
                    let note = self.proc_note(at).expect("checked");
                    let fix = note.copy_fix.as_ref().and_then(|c| c.edits(&base));
                    let d = moved_into_proc(&base, at, span, note.kept_by.as_ref());
                    self.diags.push(with_copy_fix(d, &base, fix));
                }
            }
            Empty::Moved(at) => {
                if self.first(place.local.0, "E0301") {
                    let later = at.start >= span.start;
                    let mut d =
                        Diagnostic::new(&E0301, format!("`{name}` is used after being moved"))
                            .at(span)
                            .label("used here")
                            .secondary(
                                at,
                                if later {
                                    "moved here, in an earlier iteration of the loop"
                                } else {
                                    "moved here"
                                },
                            );
                    let ty = self.p.place_ty(
                        self.f,
                        &Place {
                            local: place.local,
                            fields: Vec::new(),
                            indices: Vec::new(),
                            lent: false,
                            writable: false,
                            pattern: false,
                            hand: None,
                        },
                    );
                    d = if ty == Ty::Prim(Prim::String) {
                        // A copy where it first moved keeps both uses
                        // meaning what they say (`[{"a", now}, {"b", now}]`),
                        // so `rain fix` applies it; in a loop the move may
                        // be the mistake, so there it's only suggested.
                        d.fix(
                            "move a copy instead",
                            Span::at(at.file, at.end as usize),
                            ".clone",
                            if later {
                                Applicability::Suggestion
                            } else {
                                Applicability::Auto
                            },
                        )
                    } else {
                        d.help("use the new owner instead, or copy the value before moving it")
                    };
                    self.diags.push(d);
                }
            }
        }
    }

    /// Whether this (local, code) hasn't been reported yet; marks it reported.
    fn first(&mut self, local: u32, code: &'static str) -> bool {
        self.reported.insert((local, code))
    }

    /// A place as source would write it: `name`, `@field`, `p.@x`.
    /// What a lent snapshot was read from, for messages: an element of an
    /// array, or a value of a `Hash` (whose `@values` stay hidden).
    fn lent_from(&self, src: &Place) -> (&'static str, String) {
        // A value in a hash or an element of a deque lent in place
        // (`h[k] << x`, SPEC §4): named by the collection.
        if let Some((at, kind)) = self.collection_in(src) {
            let up = Place {
                local: src.local,
                fields: src.fields[..at].to_vec(),
                indices: Vec::new(),
                lent: src.lent,
                writable: false,
                pattern: false,
                hand: None,
            };
            return (
                if kind == "Hash" { "value" } else { "element" },
                self.name(&up),
            );
        }
        if let Some((_, parent)) = src.fields.split_last() {
            let up = Place {
                local: src.local,
                fields: parent.to_vec(),
                indices: Vec::new(),
                lent: src.lent,
                writable: false,
                pattern: false,
                hand: None,
            };
            if let Ty::Struct(s) = self.p.place_ty(self.f, &up)
                && self.p.structs[s as usize].name.starts_with("Hash(")
            {
                return ("value", self.name(&up));
            }
        }
        ("element", self.name(src))
    }

    /// Whether a place is a proc's capture: a field of its environment,
    /// which is the proc's `self`.
    /// The proc made at `span`, if one is: a move there is a capture.
    fn proc_note(&self, span: Span) -> Option<&ProcNote> {
        self.p.proc_notes.iter().find(|n| n.span == span)
    }

    /// The proc whose environment local `l` (a proc body's `self`) is.
    fn env_note(&self, l: Local) -> Option<&ProcNote> {
        let Ty::Struct(s) = self.f.locals[l.0 as usize].ty else {
            return None;
        };
        self.p.proc_notes.iter().find(|n| n.env_struct == s)
    }

    fn is_capture(&self, p: &Place) -> bool {
        let decl = &self.f.locals[p.local.0 as usize];
        matches!(decl.kind, LocalKind::SelfParam(_))
            && !p.fields.is_empty()
            && matches!(decl.ty, Ty::Struct(s) if self.p.structs[s as usize].name.ends_with(" env"))
    }

    /// Whether lent local `l` is a union made for a borrowing parameter
    /// from `src` (lower.rs `lend_convert`): `src` holds one of its members,
    /// or a union of some of them.
    fn lent_as_union(&self, l: u32, src: &Place) -> bool {
        let Ty::Union(ms) = &self.f.locals[l as usize].ty else {
            return false;
        };
        match self.p.place_ty(self.f, src) {
            Ty::Union(inner) => inner != *ms && inner.iter().all(|m| ms.contains(m)),
            t => ms.contains(&t),
        }
    }

    /// Whether this function may move a value out of `src` with `.take!`:
    /// it owns the place (a variable, or an owned parameter or `self`) and
    /// the place is nilable.
    fn can_take(&self, src: &Place) -> bool {
        let owned = matches!(
            self.f.locals[src.local.0 as usize].kind,
            LocalKind::Var
                | LocalKind::Param(ParamKind::Own)
                | LocalKind::SelfParam(ParamKind::Own)
        );
        let nilable = matches!(self.p.place_ty(self.f, src), Ty::Union(ms) if ms.contains(&Ty::Prim(Prim::Nil)));
        owned && nilable && !src.fields.contains(&INDEX) && !src.fields.contains(&DEREF)
    }

    /// A local's name, or "the matched value" for a hidden one.
    /// The value a `case` pattern's name was bound from: its snapshot's
    /// source (see `lend_binding` in lower.rs), else the place's own local.
    fn bound_from(&self, p: &Place) -> String {
        match &self.f.locals[p.local.0 as usize].source {
            Some(src) => self.local_name(src.local),
            None => self.local_name(p.local),
        }
    }

    fn local_name(&self, l: Local) -> String {
        self.f.locals[l.0 as usize]
            .name
            .clone()
            .unwrap_or_else(|| "the matched value".to_string())
    }

    /// Where a place goes inside a core `Hash` or `Deque` (`h[k]` and
    /// `d[i]` lent in place): how many of its fields lead to the collection,
    /// and which it is. Not for `self`'s own fields (inside std/alloc).
    fn collection_in(&self, p: &Place) -> Option<(usize, &'static str)> {
        let decl = &self.f.locals[p.local.0 as usize];
        if decl.name.as_deref() == Some("self") {
            return None;
        }
        let mut ty = decl.ty.clone();
        let mut found = None;
        for (at, &i) in p.fields.iter().enumerate() {
            let Ty::Struct(s) = ty else { break };
            let sname = &self.p.structs[s as usize].name;
            if at + 1 < p.fields.len() && sname.starts_with("Hash(") {
                found = Some((at, "Hash"));
            } else if at + 1 < p.fields.len() && sname.starts_with("Deque(") {
                found = Some((at, "Deque"));
            }
            ty = self.p.structs[s as usize].fields[i as usize].1.clone();
        }
        found
    }

    /// A temporary for messages: the value a call returned, as "the Hash
    /// `r.query` returned", with the call's text when it can be written
    /// (`r.query`); else "a temporary Hash". `None` for anything else.
    fn temp_desc(&self, l: u32) -> Option<(String, String, Option<String>)> {
        let decl = &self.f.locals[l as usize];
        if decl.name.is_some() || decl.kind != LocalKind::Temp {
            return None;
        }
        let full = self.p.ty_name(&decl.ty);
        let ty = full.split('(').next().unwrap_or(&full).to_string();
        Some(match self.call_text(l, 0) {
            Some(text) => (format!("the {ty} `{text}` returned"), ty, Some(text)),
            None => (format!("a temporary {ty}"), ty, None),
        })
    }

    /// The call that made temporary `l`, as source would write it:
    /// `r.query`, `make().items`, `Point.origin`, `greet(...)`.
    fn call_text(&self, l: u32, depth: u32) -> Option<String> {
        if depth > 8 {
            return None;
        }
        let (fid, ops) =
            self.f
                .blocks
                .iter()
                .flat_map(|b| &b.stmts)
                .find_map(|(st, _)| match st {
                    Statement::Assign(d, Rvalue::Call(Callee::Fn(fid), ops))
                        if d.local.0 == l && d.fields.is_empty() =>
                    {
                        Some((*fid, ops))
                    }
                    _ => None,
                })?;
        let fname = &self.p.funcs[fid.0 as usize].name;
        let (head, rest) = match fname.split_once('#') {
            Some((_, method)) => {
                let recv = ops.first()?.place()?;
                let rd = &self.f.locals[recv.local.0 as usize];
                let r = if rd.name.is_none() && rd.kind == LocalKind::Temp {
                    if !recv.fields.is_empty() {
                        return None;
                    }
                    self.call_text(recv.local.0, depth + 1)?
                } else {
                    self.name(recv)
                };
                (format!("{r}.{method}"), &ops[1..])
            }
            None => (fname.clone(), &ops[..]),
        };
        Some(if rest.is_empty() {
            head
        } else {
            format!("{head}(...)")
        })
    }

    fn name(&self, p: &Place) -> String {
        // A block's `mut` parameter: by its own name.
        if let Some(h) = p.hand
            && let Some(o) = h.out
            && let Some(name) = self.hands[&o].names.get(h.param as usize)
            && p.fields.len() >= h.depth as usize
        {
            let mut name = name.clone();
            let mut at = Place::local(p.local);
            for (k, &i) in p.fields.iter().enumerate() {
                if k >= h.depth as usize {
                    let Ty::Struct(s) = self.p.place_ty(self.f, &at) else {
                        break;
                    };
                    let Some((field, _)) = self.p.structs[s as usize].fields.get(i as usize) else {
                        break;
                    };
                    name = format!("{name}.{field}");
                }
                at.fields.push(i);
            }
            return name;
        }
        let decl = &self.f.locals[p.local.0 as usize];
        let mut name = decl
            .name
            .clone()
            .unwrap_or_else(|| "this value".to_string());
        let mut ty = decl.ty.clone();
        // A hash's or deque's insides are named by the collection.
        let stop = self.collection_in(p).map(|(at, _)| at);
        for (at, &i) in p.fields.iter().enumerate() {
            if Some(at) == stop {
                break;
            }
            let Ty::Struct(s) = ty else { break };
            let (fname, fty) = &self.p.structs[s as usize].fields[i as usize];
            name = if name == "self" && self.is_capture(p) {
                fname.clone()
            } else if name == "self" {
                format!("@{fname}")
            } else if p.lent {
                format!("{name}.{fname}")
            } else {
                format!("{name}.@{fname}")
            };
            ty = fty.clone();
        }
        name
    }
}

/// E0313's help for a temporary of type `ty`: keep it in a local first,
/// named after the method (`query = r.query`) or else the type (`w_value =
/// w`), so it lives as long as the local. Help text, not a fix: moving the
/// call out of its statement needs a name that's free and the statement's
/// start, which the checker doesn't know.
fn temp_help(ty: &str, text: Option<&str>) -> String {
    let Some(text) = text else {
        return "keep it in a local first, so it lives as long as the local, or keep a copy of what you need (`.clone`)".into();
    };
    let call = text.split('(').next().unwrap_or(text);
    let snake = |w: &str| -> String {
        let mut out = String::new();
        for (i, c) in w.trim_end_matches(['!', '?']).chars().enumerate() {
            if c.is_ascii_uppercase() && i > 0 {
                out.push('_');
            }
            out.push(if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            });
        }
        out
    };
    let mut local = match call.rsplit_once('.') {
        Some((_, method)) => snake(method),
        None => snake(ty),
    };
    if local.is_empty() || local.starts_with(|c: char| c.is_ascii_digit()) {
        local = "value".into();
    }
    if local == call {
        local.push_str("_value");
    }
    format!(
        "keep it in a local first (`{local} = {text}`), so it lives as long as the local, or keep a copy of what you need (`.clone`)"
    )
}

fn op_span(op: &Operand, stmt: Span) -> Span {
    match op {
        Operand::Move(_, s) => *s,
        _ => stmt,
    }
}

/// E0301 for a variable used after it moved into a proc: names what keeps
/// the proc, if that's known, and how to keep using the variable.
fn moved_into_proc(
    name: &str,
    at: Span,
    used: Span,
    kept: Option<&rain_hir::KeptBy>,
) -> Diagnostic {
    let kept = kept.cloned().unwrap_or_default();
    let noun = kept.noun();
    let before = kept.before();
    let copy = format!("{name}_copy = {name}.clone");
    let width = copy.len() + 2;
    let later = at.start >= used.start;
    Diagnostic::new(
        &E0301,
        format!("`{name}` is used after it moved into {}", kept.phrase()),
    )
    .at(used)
    .label("used here")
    .secondary(
        at,
        if later {
            format!("`{name}` moved into the {noun} here, in an earlier iteration of the loop")
        } else {
            format!("`{name}` moved into the {noun} here")
        },
    )
    .note(kept.why_owns())
    .help(format!(
        "`.clone` it before the {noun} and use the copy inside it, so `{name}` stays yours (using `{name}.clone` inside still captures `{name}`):\n{copy:<width$}{before}\n{:<width$}# inside the {noun}, in place of `{name}`",
        format!("... {name}_copy ...")
    ))
}

/// `rain fix`'s edits for a variable a proc captured (E0301, E0305): copy
/// it before the statement that makes the proc and use the copy inside.
fn with_copy_fix(d: Diagnostic, name: &str, edits: Option<Vec<(Span, String)>>) -> Diagnostic {
    let Some(edits) = edits else {
        return d;
    };
    let mut d = d;
    d.fix = Some(rain_diagnostics::Fix {
        message: format!("copy `{name}` before the statement and use `{name}_copy` inside"),
        edits: edits
            .into_iter()
            .map(|(span, replacement)| rain_diagnostics::Edit { span, replacement })
            .collect(),
        applicability: Applicability::Auto,
    });
    d
}
