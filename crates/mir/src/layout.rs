//! Sizes, alignments and field offsets of the values generated code
//! keeps, as LLVM lays out their types. The backend uses them (as
//! `rain_codegen_llvm::layout`), so does `rain dev --api`, which reads a
//! running dev build's memory, and lowering's check for value types over
//! 2 GiB (E0516). Sizes saturate at `u64::MAX` rather than wrap: a type
//! that big is E0516 before any code is generated.

use crate::{Prim, Program, Ty};

/// The largest a value type may be, in bytes (E0516): 2 GiB. The checker
/// refuses bigger types where they're written (`rain_hir`'s `sizes.rs`);
/// lowering refuses the ones only generic code makes ([`too_big`]).
pub const MAX_VALUE_SIZE: u64 = 1 << 31;

/// The first value type over [`MAX_VALUE_SIZE`] that `t` is or holds
/// (inline, or as the element of an `Array` or `Shared`), and its size on
/// a 64-bit target: the innermost one, so `StaticArray(Big, 2)` gives
/// `Big`. Structs already in `seen` aren't looked into again.
pub fn too_big(
    p: &Program,
    t: &Ty,
    seen: &mut std::collections::BTreeSet<u32>,
) -> Option<(Ty, u64)> {
    let inner = match t {
        Ty::StaticArray(_, None) | Ty::Param(_) => return None,
        Ty::StaticArray(e, Some(_))
        | Ty::Array(e)
        | Ty::Shared(e)
        | Ty::Weak(e)
        | Ty::Atomic(e)
        | Ty::Fiber(e)
        | Ty::Ptr(e) => too_big(p, e, seen),
        Ty::Union(ms) => ms.iter().find_map(|m| too_big(p, m, seen)),
        Ty::Struct(s) => {
            if !seen.insert(*s) {
                return None;
            }
            p.structs[*s as usize]
                .fields
                .iter()
                .find_map(|(_, f)| too_big(p, f, seen))
        }
        _ => None,
    };
    if inner.is_some() {
        return inner;
    }
    let inline = match t {
        Ty::StaticArray(..) | Ty::Union(_) => true,
        Ty::Struct(s) => !p.structs[*s as usize].heap,
        _ => false,
    };
    if !inline {
        return None;
    }
    let size = size_align(p, t, 8).0;
    (size > MAX_VALUE_SIZE).then(|| (t.clone(), size))
}

/// A size in bytes for messages: `4,294,967,296 bytes`, or "more bytes
/// than a 64-bit size can count" when it saturated.
pub fn show_bytes(n: u64) -> String {
    if n == u64::MAX {
        return "more bytes than a 64-bit size can count".to_string();
    }
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    format!("{out} bytes")
}

/// Size and alignment of a type's LLVM layout, in bytes, for pointers of
/// `ptr` bytes.
pub fn size_align(p: &Program, t: &Ty, ptr: u64) -> (u64, u64) {
    match t {
        Ty::Prim(pr) => match pr {
            Prim::Int32 | Prim::Char | Prim::UInt32 | Prim::Float32 => (4, 4),
            Prim::Int64 | Prim::Float64 | Prim::UInt64 => (8, 8),
            Prim::Int8 | Prim::UInt8 => (1, 1),
            Prim::Int16 | Prim::UInt16 => (2, 2),
            Prim::Bool => (1, 1),
            Prim::Nil => (0, 1),
            Prim::String => (24, 8),
        },
        Ty::Struct(s) if p.structs[*s as usize].heap => (ptr, ptr),
        Ty::Struct(s) => body_size_align(p, *s, ptr),
        Ty::Union(_) => (
            payload_words(p, t, ptr).saturating_mul(8).saturating_add(8),
            8,
        ),
        Ty::Array(_) => (24, 8),
        Ty::Dyn(_) => (2 * ptr, ptr),
        Ty::Shared(_) | Ty::Weak(_) | Ty::Guard | Ty::Arena => (ptr, ptr),
        Ty::Fiber(_) | Ty::Scope | Ty::Lock | Ty::Ptr(_) => (ptr, ptr),
        Ty::Atomic(t) if **t == Ty::Prim(Prim::Bool) => (1, 1),
        Ty::Atomic(t) => size_align(p, t, ptr),
        Ty::StaticArray(e, n) => {
            let (size, align) = size_align(p, e, ptr);
            (size.saturating_mul(n.expect("a known size")), align)
        }
        Ty::Param(_) => unreachable!("check-only code isn't compiled"),
    }
}

/// How many 8-byte words a union's payload needs for its largest member.
/// The tag is an `i32` at offset 0, the payload at offset 8.
pub fn payload_words(p: &Program, t: &Ty, ptr: u64) -> u64 {
    let Ty::Union(ms) = t else { return 0 };
    ms.iter()
        .map(|m| size_align(p, m, ptr).0.div_ceil(8))
        .max()
        .unwrap_or(0)
}

/// The parts of a struct's body: its fields, plus the "alive" byte of a
/// value type with `finalize`. For a class, this is its heap object.
fn body_parts(p: &Program, s: u32, ptr: u64) -> Vec<(u64, u64)> {
    let def = &p.structs[s as usize];
    let mut parts: Vec<(u64, u64)> = def
        .fields
        .iter()
        .map(|(_, t)| size_align(p, t, ptr))
        .collect();
    if def.finalize.is_some() && !def.heap {
        parts.push((1, 1));
    }
    parts
}

/// Size and alignment of a struct's body.
pub fn body_size_align(p: &Program, s: u32, ptr: u64) -> (u64, u64) {
    let (mut size, mut align) = (0u64, 1u64);
    for (sz, a) in body_parts(p, s, ptr) {
        size = round_up(size, a).saturating_add(sz);
        align = align.max(a);
    }
    (round_up(size, align), align)
}

/// The offset of each of a struct's fields in its body.
pub fn field_offsets(p: &Program, s: u32, ptr: u64) -> Vec<u64> {
    let n = p.structs[s as usize].fields.len();
    let mut out = Vec::with_capacity(n);
    let mut at = 0u64;
    for (sz, a) in body_parts(p, s, ptr).into_iter().take(n) {
        at = round_up(at, a);
        out.push(at);
        at = at.saturating_add(sz);
    }
    out
}

/// Where a `Shared(t)` value is in its control block (strong count, weak
/// count, borrow flag, then the value).
pub fn shared_value_offset(p: &Program, t: &Ty, ptr: u64) -> u64 {
    let a = size_align(p, t, ptr).1.max(8);
    round_up(24, a)
}

/// `x` rounded up to a multiple of `a`, saturating.
fn round_up(x: u64, a: u64) -> u64 {
    x.checked_next_multiple_of(a.max(1)).unwrap_or(u64::MAX)
}
