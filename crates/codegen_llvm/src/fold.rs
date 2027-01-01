//! Constants whose value is known when compiling.
//!
//! A constant is initialized on first use (SPEC §1.9): reading one checks
//! its flag with an atomic load and may call its initializer under a lock.
//! In a loop that read is a barrier LLVM can't move or fold, so a bound
//! like `while i < N` hides the trip count and blocks unrolling, and loads
//! after it can't be hoisted. A constant whose initializer is straight-line
//! arithmetic on literals and other such constants (`N = 5`, `SOLAR_MASS =
//! 4.0 * PI * PI`) can't fail or do anything else observable, so its value
//! is computed here and its readers use it directly. Arithmetic follows
//! the generated code exactly: integers are checked (an initializer that
//! would overflow is left to panic at run time), floats are IEEE, in the
//! constant's own precision.

use rain_mir::{Callee, Const, Operand, Prim, Program, Rvalue, Statement, Terminator};
use std::collections::BTreeMap;

/// What [`value`] found for each constant asked about: `None` when its
/// value isn't known until run time.
pub(crate) type Folded = BTreeMap<u32, Option<Const>>;

/// The value of constant `g`, if it's known when compiling.
pub(crate) fn value(p: &Program, g: u32, done: &mut Folded) -> Option<Const> {
    if let Some(v) = done.get(&g) {
        return v.clone();
    }
    // A constant read while its own value is being worked out (a cycle,
    // which reports R0105 or deadlocks at run time) isn't folded.
    done.insert(g, None);
    let v = eval(p, g, done);
    done.insert(g, v.clone());
    v
}

fn eval(p: &Program, g: u32, done: &mut Folded) -> Option<Const> {
    let (_, init) = p.globals.get(g as usize)?;
    let f = p.funcs.get(init.0 as usize)?;
    if f.skipped || f.check_only || f.params != 0 || f.blocks.is_empty() {
        return None;
    }
    let mut locals: Vec<Option<Const>> = vec![None; f.locals.len()];
    let mut block = 0usize;
    // Straight-line code only: a few blocks joined by jumps.
    for _ in 0..16 {
        let b = f.blocks.get(block)?;
        for (s, _) in &b.stmts {
            let Statement::Assign(place, rv) = s else {
                return None;
            };
            if !place.fields.is_empty() {
                return None;
            }
            let v = match rv {
                Rvalue::Use(op) => operand(op, &locals)?,
                Rvalue::Global(h) => value(p, *h, done)?,
                Rvalue::Not(op) => match operand(op, &locals)? {
                    Const::Bool(b) => Const::Bool(!b),
                    _ => return None,
                },
                Rvalue::Call(Callee::Intrinsic(t, name), args) => {
                    let args = args
                        .iter()
                        .map(|a| operand(a, &locals))
                        .collect::<Option<Vec<_>>>()?;
                    intrinsic(*t, name, &args)?
                }
                _ => return None,
            };
            *locals.get_mut(place.local.0 as usize)? = Some(v);
        }
        match &b.term {
            Terminator::Goto(next) => block = next.0 as usize,
            Terminator::Return(op) => return operand(op, &locals),
            _ => return None,
        }
    }
    None
}

/// A scalar operand's value; strings and nil aren't folded.
fn operand(op: &Operand, locals: &[Option<Const>]) -> Option<Const> {
    let c = match op {
        Operand::Const(c) => c.clone(),
        Operand::Copy(p) | Operand::Move(p, _) if p.fields.is_empty() => {
            locals.get(p.local.0 as usize)?.clone()?
        }
        _ => return None,
    };
    match c {
        Const::Int(..) | Const::Float(..) | Const::Bool(_) | Const::Char(_) => Some(c),
        Const::Nil | Const::Str(_) | Const::DevBuild => None,
    }
}

/// `t#name(args)` as the generated code computes it, where that can't
/// fail; `None` for anything else.
fn intrinsic(t: Prim, name: &str, args: &[Const]) -> Option<Const> {
    match (t, args) {
        (Prim::Float64 | Prim::Float32, [Const::Float(a, _), Const::Float(b, _)]) => {
            let r = if t == Prim::Float32 {
                let (a, b) = (*a as f32, *b as f32);
                f64::from(match name {
                    "+" => a + b,
                    "-" => a - b,
                    "*" => a * b,
                    "/" => a / b,
                    _ => return None,
                })
            } else {
                match name {
                    "+" => a + b,
                    "-" => a - b,
                    "*" => a * b,
                    "/" => a / b,
                    _ => return None,
                }
            };
            Some(Const::Float(r, t))
        }
        (Prim::Float64 | Prim::Float32, [Const::Float(a, _)]) if name == "-" => {
            Some(Const::Float(-a, t))
        }
        (_, [Const::Int(a, _), Const::Int(b, _)]) => {
            let (lo, hi) = t.int_range()?;
            let r = match name {
                "+" => a.checked_add(*b)?,
                "-" => a.checked_sub(*b)?,
                "*" => a.checked_mul(*b)?,
                _ => return None,
            };
            (lo..=hi).contains(&r).then_some(Const::Int(r, t))
        }
        // A float from its bits (`Float64::NAN`), so a constant's NaN has
        // the same sign and payload on every machine: `0.0 / 0.0` is a
        // negative NaN on x86 and a positive one on arm64.
        (Prim::Float64, [Const::Int(a, _)]) if name == "from_bits" => Some(Const::Float(
            f64::from_bits(u64::try_from(*a).ok()?),
            Prim::Float64,
        )),
        (Prim::Float32, [Const::Int(a, _)]) if name == "from_bits" => Some(Const::Float(
            f64::from(f32::from_bits(u32::try_from(*a).ok()?)),
            Prim::Float32,
        )),
        (_, [Const::Int(a, _)]) => {
            let (lo, hi) = t.int_range()?;
            match name {
                "-" => {
                    let r = -a;
                    (lo..=hi).contains(&r).then_some(Const::Int(r, t))
                }
                // Integers this wide convert exactly as `sitofp`/`uitofp`
                // do: to the nearest double, ties to even.
                "to_f64" => Some(Const::Float(*a as f64, Prim::Float64)),
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic_matches_the_generated_code() {
        let i = |v| Const::Int(v, Prim::Int64);
        let f = |v| Const::Float(v, Prim::Float64);
        assert_eq!(intrinsic(Prim::Int64, "+", &[i(2), i(3)]), Some(i(5)));
        assert_eq!(
            intrinsic(Prim::Int64, "*", &[i(i64::MAX as i128), i(2)]),
            None
        );
        assert_eq!(
            intrinsic(
                Prim::Int8,
                "+",
                &[Const::Int(100, Prim::Int8), Const::Int(28, Prim::Int8)]
            ),
            None
        );
        assert_eq!(intrinsic(Prim::Int64, "-", &[i(i64::MIN as i128)]), None);
        assert_eq!(
            intrinsic(Prim::UInt8, "-", &[Const::Int(1, Prim::UInt8)]),
            None
        );
        assert_eq!(intrinsic(Prim::Int64, "//", &[i(7), i(2)]), None);
        assert_eq!(
            intrinsic(Prim::Float64, "*", &[f(0.1), f(3.0)]),
            Some(f(0.1 * 3.0))
        );
        assert_eq!(
            intrinsic(Prim::Float64, "/", &[f(1.0), f(0.0)]),
            Some(f(f64::INFINITY))
        );
        let third = intrinsic(
            Prim::Float32,
            "/",
            &[
                Const::Float(1.0, Prim::Float32),
                Const::Float(3.0, Prim::Float32),
            ],
        );
        assert_eq!(
            third,
            Some(Const::Float(f64::from(1.0f32 / 3.0), Prim::Float32))
        );
        assert_eq!(intrinsic(Prim::Float64, "**", &[f(2.0), f(3.0)]), None);
        let nan = intrinsic(
            Prim::Float64,
            "from_bits",
            &[Const::Int(0x7ff8_0000_0000_0000, Prim::UInt64)],
        );
        assert!(
            matches!(nan, Some(Const::Float(v, Prim::Float64)) if v.to_bits() == 0x7ff8_0000_0000_0000)
        );
        let nan32 = intrinsic(
            Prim::Float32,
            "from_bits",
            &[Const::Int(0x7fc0_0000, Prim::UInt32)],
        );
        assert!(
            matches!(nan32, Some(Const::Float(v, Prim::Float32)) if (v as f32).to_bits() == 0x7fc0_0000)
        );
    }
}
