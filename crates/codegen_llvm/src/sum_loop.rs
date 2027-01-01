//! Summing loops: `while i < a.size` loops whose body only adds `a[i]` to
//! an `Int64` total and steps `i` by one (`a.each { |v| total += v }` and
//! `a.sum { |v| v }` inline to the same shape).
//!
//! Every `+` there is checked (SPEC §4), and a check after each element
//! keeps LLVM from vectorizing the sum. So before the loop's header, the
//! generated code tries to take 256 elements at once: when the index is
//! in range for all of them, the total is within ±2^62 and every element
//! within ±2^54, no partial sum can overflow (|total + k·x| < 2^63 for
//! k ≤ 256), so their wrapping sum, which LLVM vectorizes, is exactly what
//! the checked additions would compute, with no panic. Otherwise, or when
//! an element is too big, the next 256 elements run as written, so an
//! overflow still panics at the same element with the same message.
//!
//! The block's loop asks LLVM for two-element vectors, four at a time
//! (`!9005`): eight elements per iteration, as LLVM vectorizes an
//! unchecked sum, rather than the four it picks on its own.
//!
//! After a block of elements the next element always runs as written too:
//! it sets the body's other locals (`v`, temporaries) to what the last
//! iteration leaves in them, since the fast path doesn't write them.

use rain_mir::*;
use std::fmt::Write;

/// Elements taken at once.
pub(super) const CHUNK: u64 = 256;

/// A summing loop, found by [`find`].
pub(super) struct SumLoop {
    /// The loop's header block (`i < a.size`).
    pub header: usize,
    /// The index local.
    pub index: Local,
    /// The total.
    pub total: Local,
    /// The array (an `Array(Int64)` place).
    pub array: Place,
}

/// What a local holds during one iteration, as far as the match goes.
#[derive(Clone, Copy, PartialEq)]
enum Val {
    /// Unknown (not written yet this iteration, or anything else).
    Unknown,
    /// The index at the start of the iteration.
    Index,
    /// The index plus one.
    Next,
    /// The element at the index.
    Elem,
    /// The total plus the element.
    Sum,
}

fn is_int64(f: &Function, l: Local) -> bool {
    matches!(f.locals[l.0 as usize].ty, Ty::Prim(Prim::Int64))
}

/// A whole local (no fields).
fn whole(p: &Place) -> Option<Local> {
    p.fields.is_empty().then_some(p.local)
}

/// The summing loops of `f`, by header block.
pub(super) fn find(p: &Program, f: &Function) -> Vec<SumLoop> {
    let mut preds = vec![0u32; f.blocks.len()];
    for b in &f.blocks {
        match &b.term {
            Terminator::Goto(t) => preds[t.0 as usize] += 1,
            Terminator::If(_, a, c) => {
                preds[a.0 as usize] += 1;
                preds[c.0 as usize] += 1;
            }
            Terminator::Return(_) | Terminator::Unreachable => {}
        }
    }
    (0..f.blocks.len())
        .filter_map(|h| matches(p, f, h, &preds))
        .collect()
}

fn matches(p: &Program, f: &Function, h: usize, preds: &[u32]) -> Option<SumLoop> {
    // The header: `len = a.size; c = i < len; if c then body else exit`.
    let head = &f.blocks[h];
    let [(s0, _), (s1, _)] = head.stmts.as_slice() else {
        return None;
    };
    let Statement::Assign(lp, Rvalue::Call(Callee::Array("size"), args)) = s0 else {
        return None;
    };
    let [Operand::Ref(array)] = args.as_slice() else {
        return None;
    };
    // An `Array(Int64)`, not reached through another array's element or a
    // `Shared` handle.
    if !array.indices.is_empty() || array.fields.contains(&DEREF) {
        return None;
    }
    if !matches!(p.place_ty(f, array), Ty::Array(e) if matches!(*e, Ty::Prim(Prim::Int64))) {
        return None;
    }
    let len = whole(lp)?;
    let Statement::Assign(cp, Rvalue::Call(Callee::Intrinsic(Prim::Int64, "<"), args)) = s1 else {
        return None;
    };
    let [Operand::Copy(ip), Operand::Copy(lp2)] = args.as_slice() else {
        return None;
    };
    let index = whole(ip)?;
    if whole(lp2)? != len {
        return None;
    }
    let Terminator::If(Operand::Copy(c), body, _) = &head.term else {
        return None;
    };
    if whole(c)? != whole(cp)? {
        return None;
    }
    // The body: a chain of blocks, each entered only from the one before,
    // ending in a jump back to the header.
    let mut chain = Vec::new();
    let mut b = body.0 as usize;
    loop {
        if b == h || preds[b] != 1 || chain.contains(&b) {
            return None;
        }
        chain.push(b);
        match &f.blocks[b].term {
            Terminator::Goto(t) if t.0 as usize == h => break,
            Terminator::Goto(t) => b = t.0 as usize,
            _ => return None,
        }
    }
    // Follow what each local holds through one iteration.
    let n = f.locals.len();
    let mut val = vec![Val::Unknown; n];
    val[index.0 as usize] = Val::Index;
    let mut total = None;
    let mut sums = 0;
    let read = |val: &[Val], o: &Operand| -> Val {
        match o {
            Operand::Copy(p) | Operand::Ref(p) => {
                if let Some(l) = whole(p) {
                    val[l.0 as usize]
                } else if *p == array.index(index)
                    && p.indices.len() == 1
                    && val[p.indices[0].0 as usize] == Val::Index
                {
                    Val::Elem
                } else {
                    Val::Unknown
                }
            }
            _ => Val::Unknown,
        }
    };
    for &b in &chain {
        for (s, _) in &f.blocks[b].stmts {
            match s {
                Statement::CheckIndex(Operand::Ref(a), i) if a == array => {
                    if read(&val, i) != Val::Index {
                        return None;
                    }
                }
                Statement::Assign(d, rv) => {
                    let d = whole(d)?;
                    if !is_int64(f, d) || d == array.local || d == len {
                        return None;
                    }
                    let v = match rv {
                        Rvalue::Use(o) => read(&val, o),
                        Rvalue::Index(Operand::Ref(a), i, false, None) if a == array => {
                            if read(&val, i) != Val::Index {
                                return None;
                            }
                            Val::Elem
                        }
                        Rvalue::Call(Callee::Intrinsic(Prim::Int64, "+"), args) => {
                            let [x, y] = args.as_slice() else {
                                return None;
                            };
                            match (read(&val, x), read(&val, y), y) {
                                (Val::Index, _, Operand::Const(Const::Int(1, Prim::Int64))) => {
                                    Val::Next
                                }
                                (Val::Unknown, Val::Elem, _) | (Val::Elem, Val::Unknown, _)
                                    if total.is_none() =>
                                {
                                    // The first read of the total: whatever
                                    // isn't the element.
                                    let t = if read(&val, x) == Val::Unknown { x } else { y };
                                    let t = whole(t.place()?)?;
                                    if t == index || val[t.0 as usize] != Val::Unknown {
                                        return None;
                                    }
                                    total = Some(t);
                                    sums += 1;
                                    Val::Sum
                                }
                                _ => return None,
                            }
                        }
                        _ => return None,
                    };
                    if v == Val::Unknown {
                        return None;
                    }
                    // The index is written only with the index plus one,
                    // the total only with the sum.
                    if d == index && v != Val::Next {
                        return None;
                    }
                    if Some(d) == total && v != Val::Sum {
                        return None;
                    }
                    val[d.0 as usize] = v;
                }
                _ => return None,
            }
        }
    }
    let total = total?;
    if sums != 1 || val[index.0 as usize] != Val::Next || val[total.0 as usize] != Val::Sum {
        return None;
    }
    Some(SumLoop {
        header: h,
        index,
        total,
        array: array.clone(),
    })
}

impl super::FnGen<'_> {
    /// The fast path in front of a summing loop's header (see the module
    /// documentation); it falls through to `bbH.loop`, the header as
    /// written. `%sumH` counts the elements left to run as written before
    /// the next try.
    pub(super) fn sum_fast_path(&mut self, m: &super::Module, s: &SumLoop) {
        let h = s.header;
        let _ = writeln!(
            self.allocas,
            "  %sum{h} = alloca i64\n  store i64 0, ptr %sum{h}"
        );
        let scalar = format!("bb{h}.loop");
        let ia = self.addr(m, &Place::local(s.index));
        let ta = self.addr(m, &Place::local(s.total));
        let aa = self.addr(m, &s.array);
        let st = super::STR;
        let k = CHUNK;
        // Bounds for the conservative test: |total| <= 2^62, |x| <= 2^54.
        let (tb, xb) = (1u64 << 62, 1u64 << 54);
        let code = format!(
            "  %sum{h}.b = load i64, ptr %sum{h}
  %sum{h}.z = icmp eq i64 %sum{h}.b, 0
  br i1 %sum{h}.z, label %sum{h}.try, label %sum{h}.count
sum{h}.count:
  %sum{h}.b1 = sub i64 %sum{h}.b, 1
  store i64 %sum{h}.b1, ptr %sum{h}
  br label %{scalar}
sum{h}.try:
  %sum{h}.i = load i64, ptr {ia}
  %sum{h}.t = load i64, ptr {ta}
  %sum{h}.lp = getelementptr inbounds {st}, ptr {aa}, i32 0, i32 1
  %sum{h}.len = load i64, ptr %sum{h}.lp{hdr}
  %sum{h}.rem = sub i64 %sum{h}.len, %sum{h}.i
  %sum{h}.c1 = icmp sge i64 %sum{h}.i, 0
  %sum{h}.c2 = icmp sgt i64 %sum{h}.rem, {k}
  %sum{h}.tt = add i64 %sum{h}.t, {tb}
  %sum{h}.c3 = icmp ult i64 %sum{h}.tt, {t2}
  %sum{h}.c12 = and i1 %sum{h}.c1, %sum{h}.c2
  %sum{h}.ok = and i1 %sum{h}.c12, %sum{h}.c3
  br i1 %sum{h}.ok, label %sum{h}.go, label %sum{h}.slow
sum{h}.slow:
  store i64 {k}, ptr %sum{h}
  br label %{scalar}
sum{h}.go:
  %sum{h}.bp = getelementptr inbounds {st}, ptr {aa}, i32 0, i32 0
  %sum{h}.buf = load ptr, ptr %sum{h}.bp{hdr}
  %sum{h}.base = getelementptr inbounds i64, ptr %sum{h}.buf, i64 %sum{h}.i
  br label %sum{h}.body
sum{h}.body:
  %sum{h}.k = phi i64 [ 0, %sum{h}.go ], [ %sum{h}.k1, %sum{h}.body ]
  %sum{h}.s = phi i64 [ 0, %sum{h}.go ], [ %sum{h}.s1, %sum{h}.body ]
  %sum{h}.m = phi i64 [ 0, %sum{h}.go ], [ %sum{h}.m1, %sum{h}.body ]
  %sum{h}.p = getelementptr inbounds i64, ptr %sum{h}.base, i64 %sum{h}.k
  %sum{h}.x = load i64, ptr %sum{h}.p{elt}
  %sum{h}.s1 = add i64 %sum{h}.s, %sum{h}.x
  %sum{h}.xx = add i64 %sum{h}.x, {xb}
  %sum{h}.m1 = or i64 %sum{h}.m, %sum{h}.xx
  %sum{h}.k1 = add nuw nsw i64 %sum{h}.k, 1
  %sum{h}.e = icmp eq i64 %sum{h}.k1, {k}
  br i1 %sum{h}.e, label %sum{h}.end, label %sum{h}.body, !llvm.loop !9005
sum{h}.end:
  %sum{h}.big = icmp uge i64 %sum{h}.m1, {x2}
  br i1 %sum{h}.big, label %sum{h}.slow, label %sum{h}.done
sum{h}.done:
  %sum{h}.t1 = add nsw i64 %sum{h}.t, %sum{h}.s1
  store i64 %sum{h}.t1, ptr {ta}
  %sum{h}.i1 = add nuw nsw i64 %sum{h}.i, {k}
  store i64 %sum{h}.i1, ptr {ia}
  br label %{scalar}
{scalar}:
",
            t2 = i64::MIN,
            hdr = super::HEADER,
            elt = super::ELEMENT,
            x2 = 1u64 << 55,
        );
        self.out.push_str(&code);
    }
}
