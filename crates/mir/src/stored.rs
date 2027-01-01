//! A `String` its variable owns is copied where it's stored if the variable
//! is used again, and moved otherwise (SPEC §1): `deps[name] = x`
//! leaves `name` usable.
//!
//! Lowering moves every such value and notes where ([`Stored`]). Once a
//! function is lowered, [`copies`] finds which of those moves another use
//! follows on some path, by backward liveness. Only code that would be E0301
//! has one, so what compiled before compiles to the same MIR.

use std::collections::BTreeMap;

use rain_diagnostics::Span;

use crate::{
    Block, Callee, Local, LocalDecl, LocalKind, Operand, Place, Prim, Rvalue, Statement,
    Terminator, Ty,
};

/// A `String` variable's value about to be moved to a new owner.
pub(crate) struct Stored {
    /// Where lowering was: the move is in the first statement at or after
    /// this one that has it.
    pub block: usize,
    pub stmt: usize,
    /// What's moved: a local, or a narrowed union's member in one.
    pub place: Place,
    pub span: Span,
    /// The arena depth values were allocated at there.
    pub window: u32,
}

/// A set of tracked locals.
type Set = Vec<u64>;

fn add(s: &mut Set, i: usize) {
    s[i / 64] |= 1 << (i % 64);
}

fn has(s: &Set, i: usize) -> bool {
    s[i / 64] & (1 << (i % 64)) != 0
}

fn succs(t: &Terminator) -> Vec<usize> {
    match t {
        Terminator::Goto(b) => vec![b.0 as usize],
        Terminator::If(_, a, b) => vec![a.0 as usize, b.0 as usize],
        Terminator::Return(_) | Terminator::Unreachable => Vec::new(),
    }
}

/// The locals liveness follows: the variables stored, and names lent from
/// them, whose uses are uses of the variable.
struct Tracked {
    ids: BTreeMap<u32, usize>,
    /// For each, the variable it's lent from, or itself.
    root: Vec<u32>,
}

impl Tracked {
    fn used(&self, op: &Operand) -> Option<usize> {
        op.place().and_then(|p| self.ids.get(&p.local.0)).copied()
    }

    /// Steps `live` from after `s` to before it.
    fn before(&self, s: &Statement, live: &mut Set) {
        self.assigned(s, live);
        for op in s.operands() {
            if let Some(i) = self.used(op) {
                add(live, i);
            }
        }
    }

    /// Takes out what `s` assigns: its old value isn't read after `s`.
    fn assigned(&self, s: &Statement, live: &mut Set) {
        if let Statement::Assign(d, _) = s
            && d.fields.is_empty()
            && let Some(i) = self.ids.get(&d.local.0)
        {
            live[i / 64] &= !(1 << (i % 64));
        }
    }

    /// Whether variable `x`, or a name lent from it, is in `live`.
    fn live(&self, x: u32, live: &Set) -> bool {
        self.root
            .iter()
            .enumerate()
            .any(|(i, r)| *r == x && has(live, i))
    }

    fn end(&self, blocks: &[Block], ins: &[Set], b: usize) -> Set {
        let mut live = vec![0; self.root.len().div_ceil(64)];
        for s in succs(&blocks[b].term) {
            for (a, x) in live.iter_mut().zip(&ins[s]) {
                *a |= x;
            }
        }
        if let Terminator::If(c, ..) | Terminator::Return(c) = &blocks[b].term
            && let Some(i) = self.used(c)
        {
            add(&mut live, i);
        }
        live
    }
}

/// The statement that moves `s`'s value: the first one lowered after it was
/// read, on some path. `None` if none does (the code between leaves).
fn moved_at(blocks: &[Block], s: &Stored) -> Option<(usize, usize, usize)> {
    let mut seen = vec![false; blocks.len()];
    let mut work = vec![(s.block, s.stmt)];
    while let Some((b, from)) = work.pop() {
        for (i, (st, _)) in blocks[b].stmts.iter().enumerate().skip(from) {
            let op = st
                .operands()
                .iter()
                .position(|o| matches!(o, Operand::Move(p, at) if *p == s.place && *at == s.span));
            if let Some(op) = op {
                return Some((b, i, op));
            }
        }
        for n in succs(&blocks[b].term) {
            if !std::mem::replace(&mut seen[n], true) {
                work.push((n, 0));
            }
        }
    }
    None
}

/// Copies each stored value that's used again, where it's stored; returns
/// where.
pub(crate) fn copies(
    locals: &mut Vec<LocalDecl>,
    blocks: &mut [Block],
    stored: &[Stored],
) -> Vec<Span> {
    if stored.is_empty() {
        return Vec::new();
    }
    let vars: Vec<u32> = stored.iter().map(|s| s.place.local.0).collect();
    let mut t = Tracked {
        ids: BTreeMap::new(),
        root: Vec::new(),
    };
    for i in 0..locals.len() as u32 {
        let mut root = i;
        while !vars.contains(&root)
            && let Some(from) = &locals[root as usize].source
            && from.local.0 != root
        {
            root = from.local.0;
        }
        if vars.contains(&root) {
            t.ids.insert(i, t.root.len());
            t.root.push(root);
        }
    }
    let mut ins: Vec<Set> = vec![vec![0; t.root.len().div_ceil(64)]; blocks.len()];
    loop {
        let mut changed = false;
        for b in (0..blocks.len()).rev() {
            let mut live = t.end(blocks, &ins, b);
            for (st, _) in blocks[b].stmts.iter().rev() {
                t.before(st, &mut live);
            }
            if live != ins[b] {
                ins[b] = live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    // (block, statement, operand) of each move to make a copy.
    let mut again: BTreeMap<(usize, usize, usize), &Stored> = BTreeMap::new();
    for s in stored {
        let Some((b, i, op)) = moved_at(blocks, s) else {
            continue;
        };
        let x = s.place.local.0;
        let stmts = &blocks[b].stmts;
        let mut live = t.end(blocks, &ins, b);
        for (st, _) in stmts[i + 1..].iter().rev() {
            t.before(st, &mut live);
        }
        t.assigned(&stmts[i].0, &mut live);
        // Read by the same statement too: of several moves, the last one
        // takes the value.
        let beside = stmts[i].0.operands().into_iter().enumerate().any(|(j, o)| {
            j != op
                && t.used(o).is_some_and(|k| t.root[k] == x)
                && (j > op || !matches!(o, Operand::Move(..)))
        });
        if beside || t.live(x, &live) {
            again.insert((b, i, op), s);
        }
    }
    // The clones to add, by the statement they go before.
    let mut new: BTreeMap<(usize, usize), Vec<(Statement, Span)>> = BTreeMap::new();
    for ((b, i, op), s) in &again {
        let copy = Place::local(Local(locals.len() as u32));
        locals.push(LocalDecl {
            name: None,
            span: None,
            source: None,
            binding: false,
            ty: Ty::Prim(Prim::String),
            kind: LocalKind::Temp,
        });
        let stmts = &mut blocks[*b].stmts;
        *stmts[*i].0.operands_mut()[*op] = Operand::Move(copy.clone(), s.span);
        // Allocated where the value was read, which for one kept outside an
        // arena block isn't where the statement that keeps it allocates.
        let now = stmts[..*i]
            .iter()
            .rev()
            .find_map(|(st, _)| match st {
                Statement::AllocAt(w) => Some(*w),
                Statement::ArenaEnter(_) | Statement::ArenaLeave => Some(s.window),
                _ => None,
            })
            .unwrap_or(s.window);
        let clone = Statement::Assign(
            copy,
            Rvalue::Call(
                Callee::Intrinsic(Prim::String, "clone"),
                vec![Operand::Ref(s.place.clone())],
            ),
        );
        let all = new.entry((*b, *i)).or_default();
        if now == s.window {
            all.push((clone, s.span));
        } else {
            all.push((Statement::AllocAt(s.window), s.span));
            all.push((clone, s.span));
            all.push((Statement::AllocAt(now), s.span));
        }
    }
    // From the last, so that earlier statements stay where they are.
    for ((b, i), stmts) in new.into_iter().rev() {
        blocks[b].stmts.splice(i..i, stmts);
    }
    again.values().map(|s| s.span).collect()
}
