//! MIR to LLVM IR text, one module per codegen unit.
//!
//! The IR was written to mirror the MIR interpreter step for step (dev
//! mode until 2026-11-01, tag `interpreter-final`), so dev and release
//! builds print the same output and the same panic reports:
//!
//! - Every local is an `alloca`; LLVM's `mem2reg` turns them into registers.
//!   Parameters borrowed by pointer (`mut`, and read-only parameters of
//!   types that aren't copied) are used through that pointer.
//! - Moving a value that needs dropping zeroes its old place, and every
//!   such local starts zeroed, so a zeroed place is "moved out or never
//!   assigned" and dropping it does nothing (the interpreter's drop flag).
//!   Structs with `finalize` carry a hidden "alive" byte for this.
//! - Each function pushes a frame on the running fiber's call stack
//!   (`rain_stack_base`), and each statement that can call or panic records
//!   its site there first, which is what panic reports print.
//! - Fibers (SPEC §9) are the runtime's: a spawn passes a thunk that reads
//!   the fiber's arguments and calls its function, and blocking calls
//!   switch stacks inside the runtime.
//! - Checked integer arithmetic panics through `rain_fail_*` in the
//!   runtime (runtime/rain_rt.c), with the same messages as the interpreter.

use crate::Unit;
use rain_diagnostics::{Diagnostic, SourceMap, Span, codes::R0101, render};
use rain_mir::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use rain_mir::proven;
#[path = "sum_loop.rs"]
mod sum_loop;

/// Functions with at most this many statements from other drops (the
/// standard library above all), and generic instances, are copied into the
/// units that call them as `available_externally` definitions, so LLVM can
/// inline them; the linker still uses the one real definition. Functions
/// from other files of the same drop aren't, so editing one file still
/// rebuilds only its unit.
const INLINE_STATEMENTS: usize = 40;

/// Calls nested deeper than this panic (the interpreter's limit).
const MAX_DEPTH: u32 = 10_000;
/// How many calls a `finalize` that starts near that limit may still nest:
/// the runtime's `RAIN_CLEANUP_FRAMES`, the room its call stacks have past
/// it.
const CLEANUP_FRAMES: u32 = 256;

/// The LLVM type of a `String`, matching `RainStr` in the runtime.
const STR: &str = "{ ptr, i64, i64 }";

/// Type-based alias tags, defined at the end of every unit ([`METADATA`]):
/// loads and stores of a string's or array's buffer pointer, length or
/// capacity carry `HEADER`, those of an array element that is a number,
/// `Bool` or `Char` carry `ELEMENT`. Such an element is never part of a
/// header, so writing one can't change an array's buffer or length, and
/// LLVM keeps those in registers across a loop that writes elements
/// (where the header escaped to the runtime, as every pushed-to array's
/// does). Accesses without a tag may alias anything.
const HEADER: &str = ", !tbaa !9003";
const ELEMENT: &str = ", !tbaa !9004";
/// Metadata every unit ends with: the alias tags, and `!9005`, the
/// vectorizer's hints for a summing loop's block of elements
/// ([`sum_loop`]).
const METADATA: &str = "!9000 = !{!\"rain\"}
!9001 = !{!\"rain header\", !9000, i64 0}
!9002 = !{!\"rain element\", !9000, i64 0}
!9003 = !{!9001, !9001, i64 0}
!9004 = !{!9002, !9002, i64 0}
!9005 = distinct !{!9005, !9006, !9007}
!9006 = !{!\"llvm.loop.vectorize.width\", i32 2}
!9007 = !{!\"llvm.loop.interleave.count\", i32 4}
";

/// Calls the `finalize` named `symbol` on `%p`, from a drop helper. A panic
/// in it is reported at the statement that dropped the value (the barrier).
/// The outermost one that starts within [`CLEANUP_FRAMES`] of the depth
/// limit counts from that many calls less, on a call stack that begins as
/// many entries later: the entry it writes is the one it would have
/// written, and it may still nest calls into the room past the limit. So a
/// value can be finalized while the limit's own panic unwinds.
fn finalize_call(symbol: &str) -> String {
    let near = MAX_DEPTH - CLEANUP_FRAMES;
    format!(
        "  %depth = load i64, ptr @rain_depth
  %stack = load ptr, ptr @rain_stack_base
  %old = load i64, ptr @rain_barrier
  %none = icmp slt i64 %old, 0
  %nb = select i1 %none, i64 %depth, i64 %old
  store i64 %nb, ptr @rain_barrier
  %near = icmp sge i64 %depth, {near}
  br i1 %near, label %deep, label %plain
plain:
  call {{}} @\"{symbol}\"(i64 %depth, ptr %stack, ptr %p)
  br label %finalized
deep:
  %by = select i1 %none, i64 {CLEANUP_FRAMES}, i64 0
  %fdepth = sub i64 %depth, %by
  %over = icmp sge i64 %fdepth, {MAX_DEPTH}
  br i1 %over, label %fail, label %room
fail:
  %dm = sub i64 %depth, 1
  call void @rain_fail_depth(i64 %dm, i32 1)
  unreachable
room:
  %fstack = getelementptr inbounds ptr, ptr %stack, i64 %by
  store ptr %fstack, ptr @rain_stack_base
  call {{}} @\"{symbol}\"(i64 %fdepth, ptr %fstack, ptr %p)
  store ptr %stack, ptr @rain_stack_base
  store i64 %depth, ptr @rain_depth
  br label %finalized
finalized:
  store i64 %old, ptr @rain_barrier"
    )
}

/// The tag for a load or store of a place of type `t`: [`ELEMENT`] for an
/// array element itself (the place's last step), if `t` gets one.
fn place_tag(p: &Place, t: &Ty) -> &'static str {
    if p.fields.last() == Some(&INDEX) {
        element_tag(t)
    } else {
        ""
    }
}

/// The tag for loads and stores of an array element of this type.
fn element_tag(t: &Ty) -> &'static str {
    match t {
        Ty::Prim(p) if p.int_bits().is_some() => ELEMENT,
        Ty::Prim(Prim::Float32 | Prim::Float64 | Prim::Bool | Prim::Char) => ELEMENT,
        _ => "",
    }
}

/// Runtime functions and LLVM intrinsics every module may use.
/// Declarations of the runtime's `Os` operations (`rain_mir::OS_OPS`):
/// a `String` or array result is written through a first pointer, `Bool`s
/// pass as `i32`, and `String` and array arguments by pointer.
fn os_decls() -> String {
    let mut out = String::new();
    for o in rain_mir::OS_OPS {
        let mut params: Vec<&str> = Vec::new();
        let ret = match o.ret {
            'I' => "i64",
            'B' | 'i' | 'C' => "i32",
            'F' => "double",
            'N' => "void",
            _ => {
                params.push("ptr");
                "void"
            }
        };
        for k in o.params.chars() {
            params.push(match k {
                'I' => "i64",
                'B' | 'i' | 'C' => "i32",
                'F' => "double",
                _ => "ptr",
            });
        }
        let _ = writeln!(
            out,
            "declare {ret} @rain_os_{}({})",
            o.name,
            params.join(", ")
        );
    }
    out
}

const DECLS: &str = r#"
@rain_stack_base = external thread_local global ptr
@rain_depth = external thread_local global i64
@rain_barrier = external thread_local global i64
declare void @rain_str_drop(ptr)
declare void @rain_str_clone(ptr, ptr)
declare void @rain_str_concat(ptr, ptr, i64)
declare void @rain_str_add(ptr, ptr, ptr)
declare i64 @rain_str_size(ptr)
declare i32 @rain_str_eq(ptr, ptr)
declare i32 @rain_str_cmp(ptr, ptr)
declare void @rain_str_repeat(ptr, ptr, i64)
declare void @rain_char_to_s(ptr, i32)
declare void @rain_int_to_s(ptr, i64, i32)
declare void @rain_float32_to_s(ptr, float)
declare ptr @rain_str_cstr(ptr)
declare void @rain_cstr_free(ptr)
declare void @rain_str_from_c(ptr, ptr)
declare void @rain_fail_convert(i64, i64, i32, ptr, ptr) cold noreturn
declare void @rain_fail_float32_cmp(i64, float, float) cold noreturn
declare void @rain_float_to_s(ptr, double)
declare i64 @rain_float_to_i64(double, ptr)
declare i32 @rain_float_to_i32(double, ptr)
declare i64 @rain_int_pow(i64, i64, i32, ptr)
declare i64 @rain_int_shift(i64, i64, i32, i32)
declare void @rain_puts(ptr)
declare void @rain_at_exit(ptr)
declare void @rain_fail_int(i64, i32, i32, ptr, i64, i64, ptr, ptr) cold noreturn
declare void @rain_fail_neg(i64, i32, i64, ptr) cold noreturn
declare void @rain_fail_float_to_int(i64, double, i32, ptr) cold noreturn
declare void @rain_fail_float_cmp(i64, double, double) cold noreturn
declare void @rain_fail_str_repeat(i64, ptr, i64, ptr, ptr) cold noreturn
declare void @rain_fail_assert(i64) cold noreturn
declare void @rain_doc_expect_text(ptr, ptr)
declare void @rain_export_enter()
declare void @rain_doc_expect_value(ptr)
declare void @rain_fail_assert_eq(i64, ptr, ptr, i32) cold noreturn
declare void @rain_fail_depth(i64, i32) cold noreturn
declare void @rain_fail_index(i64, i64, i64) cold noreturn
declare void @rain_fail_key(i64) cold noreturn
declare void @rain_fail_borrow(i32) cold noreturn
declare ptr @rain_borrow(ptr, i32, i64)
declare void @rain_unborrow(ptr)
declare ptr @rain_arena_new()
declare void @rain_arena_free(ptr)
declare void @rain_arena_enter(ptr)
declare void @rain_arena_leave()
declare void @rain_alloc_at(i64, i64, i64)
declare i64 @rain_arena_top()
declare i64 @rain_alloc_level()
declare void @rain_array_reserve(ptr, i64, i64)
declare i1 @llvm.expect.i1(i1, i1)
declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)
declare void @llvm.memset.p0.i64(ptr, i8, i64, i1)
declare void @rain_array_resize(ptr, i64, i64, ptr)
declare void @rain_str_bytes(ptr, ptr)
declare void @rain_str_from_bytes(ptr, ptr)
declare void @rain_array_open_gap(ptr, i64, i64)
declare void @rain_array_close_gap(ptr, i64, i64)
declare void @rain_array_append(ptr, i64, ptr, i64)
declare void @rain_array_concat(ptr, i64, ptr)
declare void @rain_array_free(ptr, i64)
declare void @rain_array_drop_strs(ptr)
declare void @rain_str_slice(ptr, ptr, i64, i64, ptr, ptr, ptr)
declare void @rain_str_split_ws(ptr, ptr)
declare void @rain_str_split(ptr, ptr, ptr)
declare void @rain_str_lines(ptr, ptr)
declare void @rain_str_chars(ptr, ptr)
declare i32 @rain_str_includes(ptr, ptr)
declare i64 @rain_str_index(ptr, ptr)
declare i32 @rain_str_starts_with(ptr, ptr)
declare i32 @rain_str_ends_with(ptr, ptr)
declare void @rain_str_strip(ptr, ptr)
declare void @rain_str_case(ptr, ptr, i32)
declare i32 @rain_char_case(i32, i32)
declare i32 @rain_char_prop(i32, i32)
declare i64 @rain_str_hash(ptr)
declare i64 @rain_str_hash_seeded(ptr, i64)
@rain_hash_key = external global i64
declare void @rain_str_append(ptr, ptr)
declare void @rain_str_clear(ptr)
declare noalias ptr @rain_box_alloc(i64) allocsize(0)
declare void @rain_box_free(ptr, i64)
declare ptr @rain_spawn_args(i64)
declare void @rain_spawn_args_free(ptr, i64)
declare ptr @rain_spawn(ptr, ptr, ptr, i64, ptr, i64)
declare void @rain_detach(ptr, ptr, i64, ptr)
declare void @rain_par_map(i64, ptr, ptr, ptr, i64, ptr)
declare void @rain_const_lock()
declare ptr @rain_lock_new()
declare void @rain_lock_acquire(ptr)
declare void @rain_lock_release(ptr)
declare void @rain_lock_free(ptr)
declare void @rain_const_unlock()
declare ptr @rain_scope_enter(i64, i64, i64)
declare void @rain_scope_cancel(ptr)
declare i64 @rain_scope_leave(ptr, ptr, ptr)
declare void @rain_fiber_fail()
declare void @rain_fiber_wait(ptr, ptr)
declare i32 @rain_fiber_join(ptr)
declare void @rain_fiber_release(ptr)
declare i32 @rain_sched_sleep(i64)
declare i32 @rain_sched_park()
declare void @rain_sched_unpark(i64)
declare i64 @rain_sched_current()
declare i32 @rain_sched_cancelled()
declare i64 @rain_net_listen(ptr, i64)
declare i64 @rain_net_local_port(i64)
declare i64 @rain_net_accept(i64)
declare i64 @rain_net_connect(ptr, i64)
declare i64 @rain_net_connect_ip(ptr, i64)
declare void @rain_net_resolve(ptr, ptr)
declare i64 @rain_net_connect_result(i64)
declare void @rain_net_read(ptr, i64, i64)
declare void @rain_net_read_bytes(ptr, i64, i64)
declare i64 @rain_net_status()
declare i64 @rain_net_write(i64, ptr, i64)
declare i64 @rain_net_write_bytes(i64, ptr, i64)
declare void @rain_net_close(i64)
declare void @rain_net_error_message(ptr, i64)
declare i32 @rain_net_wait(i64, i32)
declare i32 @rain_net_wait_until(i64, i32, i64)
declare i64 @rain_net_listen_unix(ptr, i64)
declare i64 @rain_net_connect_unix(ptr)
declare i64 @rain_net_unix_pair()
declare i64 @rain_net_socket_file_id(ptr)
declare i64 @rain_net_remove_socket_file(ptr, i64)
declare i64 @rain_net_listen_reuse_port(ptr, i64)
declare void @rain_net_peer_address(ptr, i64)
declare i64 @rain_net_peek_state(i64)
declare i64 @rain_net_bind_udp(ptr, i64)
declare i64 @rain_net_bind_udp_reuse_port(ptr, i64)
declare i64 @rain_net_receive_from(i64, ptr, ptr)
declare i64 @rain_net_send_to(i64, ptr, i64, ptr)
declare i64 @rain_net_duplicate(i64)
declare void @rain_fail_panic(i64, ptr)
declare void @rain_fail_contract(i64, ptr)
declare i32 @rain_personality(...)
declare ptr @rain_scope_mark()
declare void @rain_scope_unwind(ptr)
declare void @rain_arena_unwind(i64, i64)
declare void @rain_unborrow_unwind(ptr)
declare void @rain_fiber_caught(ptr)
declare void @rain_catch_enter(ptr)
declare void @rain_catch_leave(ptr)
declare void @rain_catch_panic(ptr, ptr, ptr)
declare i32 @rain_shared_poisoned(ptr)
declare void @rain_shared_clear_poison(ptr)
declare i32 @rain_lock_poisoned(ptr)
declare void @rain_lock_clear_poison(ptr)
declare { i8, i1 } @llvm.sadd.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.sadd.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.sadd.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.sadd.with.overflow.i64(i64, i64)
declare { i8, i1 } @llvm.ssub.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.ssub.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.ssub.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.ssub.with.overflow.i64(i64, i64)
declare { i8, i1 } @llvm.smul.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.smul.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.smul.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.smul.with.overflow.i64(i64, i64)
declare { i8, i1 } @llvm.uadd.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.uadd.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.uadd.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.uadd.with.overflow.i64(i64, i64)
declare { i8, i1 } @llvm.usub.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.usub.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.usub.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.usub.with.overflow.i64(i64, i64)
declare { i8, i1 } @llvm.umul.with.overflow.i8(i8, i8)
declare { i16, i1 } @llvm.umul.with.overflow.i16(i16, i16)
declare { i32, i1 } @llvm.umul.with.overflow.i32(i32, i32)
declare { i64, i1 } @llvm.umul.with.overflow.i64(i64, i64)
declare double @llvm.pow.f64(double, double)
declare double @llvm.floor.f64(double)
declare double @llvm.ceil.f64(double)
declare double @llvm.round.f64(double)
declare double @llvm.roundeven.f64(double)
declare double @llvm.sqrt.f64(double)
declare float @llvm.pow.f32(float, float)
declare float @llvm.floor.f32(float)
declare float @llvm.ceil.f32(float)
declare float @llvm.round.f32(float)
declare float @llvm.roundeven.f32(float)
declare float @llvm.sqrt.f32(float)
declare double @llvm.sin.f64(double)
declare double @llvm.cos.f64(double)
declare double @llvm.tan.f64(double)
declare double @llvm.asin.f64(double)
declare double @llvm.acos.f64(double)
declare double @llvm.atan.f64(double)
declare double @llvm.sinh.f64(double)
declare double @llvm.cosh.f64(double)
declare double @llvm.tanh.f64(double)
declare double @llvm.exp.f64(double)
declare double @llvm.exp2.f64(double)
declare double @llvm.log.f64(double)
declare double @llvm.log2.f64(double)
declare double @llvm.log10.f64(double)
declare double @llvm.trunc.f64(double)
declare double @llvm.fabs.f64(double)
declare double @llvm.atan2.f64(double, double)
declare double @llvm.copysign.f64(double, double)
declare double @llvm.fma.f64(double, double, double)
declare double @llvm.ldexp.f64.i32(double, i32)
declare float @llvm.sin.f32(float)
declare float @llvm.cos.f32(float)
declare float @llvm.tan.f32(float)
declare float @llvm.asin.f32(float)
declare float @llvm.acos.f32(float)
declare float @llvm.atan.f32(float)
declare float @llvm.sinh.f32(float)
declare float @llvm.cosh.f32(float)
declare float @llvm.tanh.f32(float)
declare float @llvm.exp.f32(float)
declare float @llvm.exp2.f32(float)
declare float @llvm.log.f32(float)
declare float @llvm.log2.f32(float)
declare float @llvm.log10.f32(float)
declare float @llvm.trunc.f32(float)
declare float @llvm.fabs.f32(float)
declare float @llvm.atan2.f32(float, float)
declare float @llvm.copysign.f32(float, float)
declare float @llvm.fma.f32(float, float, float)
declare float @llvm.ldexp.f32.i32(float, i32)
"#;

/// Runtime functions that never panic and never call Rain code, so a call
/// to one can't unwind: it stays a `call` in a function with a landing
/// pad, and its declaration is `nounwind`. Every other runtime function,
/// and every Rain function, may unwind (SPEC §7). Helpers that drop values
/// (`drop.T`, `free.T`) don't either: a panic inside `finalize` ends the
/// program (`panic_unwinds` in the runtime).
const NOUNWIND: &[&str] = &[
    "rain_str_drop",
    "rain_str_clone",
    "rain_str_concat",
    "rain_str_add",
    "rain_str_size",
    "rain_str_eq",
    "rain_str_cmp",
    "rain_str_repeat",
    "rain_char_to_s",
    "rain_int_to_s",
    "rain_float32_to_s",
    "rain_str_cstr",
    "rain_cstr_free",
    "rain_str_from_c",
    "rain_float_to_s",
    "rain_float_to_i64",
    "rain_float_to_i32",
    "rain_int_pow",
    "rain_int_shift",
    "rain_puts",
    "rain_at_exit",
    "rain_arena_new",
    "rain_arena_free",
    "rain_arena_enter",
    "rain_arena_leave",
    "rain_alloc_at",
    "rain_arena_top",
    "rain_alloc_level",
    "rain_array_reserve",
    "rain_str_bytes",
    "rain_str_from_bytes",
    "rain_array_open_gap",
    "rain_array_close_gap",
    "rain_array_free",
    "rain_array_drop_strs",
    "rain_str_split_ws",
    "rain_str_split",
    "rain_str_lines",
    "rain_str_chars",
    "rain_str_includes",
    "rain_str_index",
    "rain_str_starts_with",
    "rain_str_ends_with",
    "rain_str_strip",
    "rain_str_case",
    "rain_char_case",
    "rain_char_prop",
    "rain_str_hash",
    "rain_str_hash_seeded",
    "rain_str_append",
    "rain_str_clear",
    "rain_box_alloc",
    "rain_box_free",
    "rain_spawn_args",
    "rain_spawn_args_free",
    "rain_const_lock",
    "rain_const_unlock",
    "rain_lock_new",
    "rain_lock_release",
    "rain_scope_enter",
    "rain_scope_cancel",
    "rain_unborrow",
    "rain_sched_current",
    "rain_sched_cancelled",
    "rain_sched_unpark",
    "rain_net_listen",
    "rain_net_local_port",
    "rain_net_accept",
    "rain_net_connect",
    "rain_net_connect_ip",
    "rain_net_connect_result",
    "rain_net_status",
    "rain_net_close",
    "rain_net_error_message",
    "rain_net_listen_unix",
    "rain_net_connect_unix",
    "rain_net_unix_pair",
    "rain_net_socket_file_id",
    "rain_net_remove_socket_file",
    "rain_net_listen_reuse_port",
    "rain_net_peek_state",
    "rain_net_bind_udp",
    "rain_net_bind_udp_reuse_port",
    "rain_net_receive_from",
    "rain_net_send_to",
    "rain_net_duplicate",
    "rain_scope_mark",
    "rain_arena_unwind",
    "rain_unborrow_unwind",
    "rain_fiber_caught",
    "rain_catch_enter",
    "rain_catch_leave",
    "rain_catch_panic",
    "rain_shared_poisoned",
    "rain_shared_clear_poison",
    "rain_lock_poisoned",
    "rain_lock_clear_poison",
];

/// The C math library's functions `Float64` and `Float32` intrinsics call
/// where LLVM has no intrinsic (std/core/float.rn, `Math`). They never
/// unwind, and they aren't C imports: no `lib` block, no capability.
const LIBM: &[&str] = &[
    "asinh",
    "asinhf",
    "acosh",
    "acoshf",
    "atanh",
    "atanhf",
    "expm1",
    "expm1f",
    "log1p",
    "log1pf",
    "cbrt",
    "cbrtf",
    "erf",
    "erff",
    "erfc",
    "erfcf",
    "tgamma",
    "tgammaf",
    "hypot",
    "hypotf",
    "lgamma_r",
    "lgammaf_r",
    "j0",
    "j1",
    "jn",
    "y0",
    "y1",
    "yn",
];

/// Whether a call to `callee` (a symbol as the IR names it, quotes
/// removed) can't unwind, so it needn't be an `invoke`.
fn call_nounwind(m: &Module, callee: &str) -> bool {
    callee.starts_with("llvm.")
        || LIBM.contains(&callee)
        || callee.starts_with("drop.")
        || callee.starts_with("free.")
        || NOUNWIND.contains(&callee)
        || m.c_functions.contains(callee)
}

/// The C math library's name for intrinsic `name` of float type `t`
/// (C's `float` versions end in `f`).
fn libm_name(name: &str, t: Prim) -> String {
    let base = match name {
        "gamma" => "tgamma",
        "lgamma" => "lgamma_r",
        "bessel_j0" => "j0",
        "bessel_j1" => "j1",
        "bessel_jn" => "jn",
        "bessel_y0" => "y0",
        "bessel_y1" => "y1",
        "bessel_yn" => "yn",
        other => other,
    };
    match (t, base) {
        (Prim::Float32, "lgamma_r") => "lgammaf_r".into(),
        (Prim::Float32, _) => format!("{base}f"),
        _ => base.into(),
    }
}

/// The callee of an IR `call` instruction's text after `call `: a global's
/// name without `@` and quotes, or `None` for a call through a pointer.
fn callee_of(rest: &str) -> Option<&str> {
    let at = rest.find(['@', '%'])?;
    let r = &rest[at..];
    if !r.starts_with('@') {
        return None;
    }
    if let Some(q) = r.strip_prefix("@\"") {
        q.find('"').map(|e| &q[..e])
    } else {
        r[1..].find('(').map(|e| &r[1..1 + e])
    }
}

/// How a parameter is passed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Abi {
    /// The value itself.
    Value,
    /// A pointer to the caller's place (a borrow).
    Pointer,
    /// A pointer to a copy the caller made for the call, which the callee
    /// owns: a big inline array passed by value (see `Module::big`), which
    /// LLVM would otherwise pass element by element.
    Owned,
}

/// Generates the IR of one unit.
/// How a patch registers `@rain_dev_patch` to run when it's loaded. Patches
/// are only built for the machine `rain dev` runs on, so the host decides.
/// On ELF, LLVM (as inkwell sets it up, without `UseInitArray`) puts
/// `llvm.global_ctors` in `.ctors`, which glibc's loader on aarch64 never
/// runs: the patch loaded, but no slot moved to its code. So there the
/// pointer goes straight into `.init_array`, kept by `llvm.used`.
fn patch_constructor() -> &'static str {
    if cfg!(target_os = "macos") {
        "@llvm.global_ctors = appending global [1 x { i32, ptr, ptr }] [{ i32, ptr, ptr } { i32 65535, ptr @rain_dev_patch, ptr null }]"
    } else {
        "@rain_dev_patch.init = internal constant ptr @rain_dev_patch, section \".init_array\", align 8\n@llvm.used = appending global [1 x ptr] [ptr @rain_dev_patch.init], section \"llvm.metadata\""
    }
}

pub fn unit_ir(p: &Program, map: &SourceMap, unit: &Unit, all: &[Unit]) -> String {
    let _ = all;
    let here: BTreeSet<u32> = unit.funcs.iter().map(|f| f.0).collect();
    let mut m = Module {
        p,
        map,
        here,
        cstrs: BTreeMap::new(),
        consts: String::new(),
        lits: BTreeMap::new(),
        sites: 0,
        exit_tables: 0,
        decls: BTreeMap::new(),
        helpers: BTreeMap::new(),
        body: String::new(),
        copies: BTreeSet::new(),
        symbols: unit
            .funcs
            .iter()
            .map(|f| p.funcs[f.0 as usize].symbol.clone())
            .collect(),
        pending: Vec::new(),
        linkage: "",
        drop: unit.drop,
        ptr: unit.ptr_size,
        dev: unit.dev,
        relative: unit.relative_sites,
        inspect: unit.inspect,
        patch: unit.patch.as_ref(),
        patch_inits: Vec::new(),
        folded: crate::fold::Folded::new(),
        unwind: !unit.panic_abort,
        c_functions: p.externs.iter().map(|e| e.c_name.clone()).collect(),
    };
    // A patch's replacements aren't the program's definitions of their
    // symbols: calls to them (recursion too) go to the trampolines.
    if let Some(patch) = &unit.patch {
        for (id, sym) in &patch.replaces {
            m.here.remove(id);
            m.symbols.remove(sym);
        }
    }
    let mut ids = unit.funcs.clone();
    ids.sort_by_key(|f| f.0);
    for id in ids {
        m.function(id);
    }
    if !unit.tests.is_empty() {
        // `rain_run_test(i)` runs test i on this thread's call stack, as
        // `rain_main` runs main.
        let mut cases = String::new();
        let mut arms = String::new();
        for (i, t) in unit.tests.iter().enumerate() {
            let Some(id) = t else { continue };
            m.use_fn(*id);
            let f = &p.funcs[id.0 as usize];
            let _ = write!(cases, " i64 {i}, label %t{i}");
            let _ = write!(
                arms,
                "t{i}:\n  call {} @\"{}\"(i64 0, ptr %stack)\n  ret void\n",
                m.ty(&f.ret),
                f.symbol
            );
        }
        let _ = writeln!(
            m.body,
            "define void @rain_run_test(i64 %i) {{\n  %stack = load ptr, ptr @rain_stack_base\n  switch i64 %i, label %none [{cases} ]\n{arms}none:\n  ret void\n}}\n"
        );
    }
    // `@[Export]`: a C-ABI function for each exported function here, and
    // the library's `NAME_free_string` with the first one (SPEC §12).
    for (k, (id, cname)) in p.exports.iter().enumerate() {
        if !m.here.contains(&id.0) || m.patch.is_some() {
            continue;
        }
        m.export_wrapper(*id, cname);
        if k == 0 {
            let lib = &p.drops[0].name;
            let _ = writeln!(
                m.body,
                "define void @\"{lib}_free_string\"(ptr %p) {{\n  call void @rain_cstr_free(ptr %p)\n  ret void\n}}\n"
            );
        }
    }
    // Small functions from other units this one calls, for inlining.
    while let Some(id) = m.pending.pop() {
        m.linkage = "available_externally ";
        m.function(id);
        m.linkage = "";
    }
    // Constants whose initializer is in this unit own their storage.
    for (g, (_, init)) in p.globals.iter().enumerate() {
        let ty = m.ty(&p.funcs[init.0 as usize].ret);
        let sym = &p.funcs[init.0 as usize].symbol;
        if m.here.contains(&init.0) && m.patch.is_none() {
            let _ = writeln!(m.consts, "@\"{sym}.value\" = global {ty} zeroinitializer");
            let _ = writeln!(m.consts, "@\"{sym}.init\" = global i8 0");
        } else if m.decls.contains_key(&format!("global {g}")) {
            let _ = writeln!(m.consts, "@\"{sym}.value\" = external global {ty}");
            let _ = writeln!(m.consts, "@\"{sym}.init\" = external global i8");
        }
    }
    if let Some(main) = p.main
        && m.here.contains(&main.0)
        && m.patch.is_none()
    {
        let f = &p.funcs[main.0 as usize];
        let _ = writeln!(
            m.body,
            "define void @rain_main() {{\n  %stack = load ptr, ptr @rain_stack_base\n  call {} @\"{}\"(i64 0, ptr %stack)\n  ret void\n}}\n",
            m.ty(&f.ret),
            f.symbol
        );
    }
    // An eval snippet's entry: its parameters from a stopped frame's table.
    if let Some(e) = &unit.eval_entry {
        // A snippet that replaces an earlier one is called through its
        // trampoline, in the program.
        m.use_fn(e.func);
        let f = &p.funcs[e.func.0 as usize];
        let (ret, params) = m.signature(f);
        let abi = m.abi(f);
        let mut body = String::new();
        let mut args = vec!["i64 0".to_string(), "ptr %stack".to_string()];
        for (i, (t, a)) in params.iter().zip(&abi).enumerate() {
            let k = e.slots.get(i).copied().unwrap_or(0);
            let _ = write!(
                body,
                "  %e{i}a = getelementptr inbounds ptr, ptr %table, i64 {k}\n  %e{i}p = load ptr, ptr %e{i}a\n"
            );
            match a {
                Abi::Pointer => args.push(format!("ptr %e{i}p")),
                Abi::Value => {
                    let _ = writeln!(body, "  %e{i} = load {t}, ptr %e{i}p");
                    args.push(format!("{t} %e{i}"));
                }
                // The snippet owns a copy of the frame's value.
                Abi::Owned => {
                    let lt = m.ty(&f.locals[i].ty);
                    let size = m.size_align(&f.locals[i].ty).0;
                    let _ = writeln!(
                        body,
                        "  %e{i} = alloca {lt}\n  call void @llvm.memcpy.p0.p0.i64(ptr %e{i}, ptr %e{i}p, i64 {size}, i1 false)"
                    );
                    args.push(format!("ptr %e{i}"));
                }
            }
        }
        let call = if m.ret_out(f) {
            let rt = m.ty(&f.ret);
            let _ = writeln!(body, "  %out = alloca {rt}");
            args.push("ptr %out".to_string());
            "call void".to_string()
        } else {
            format!("%r = call {ret}")
        };
        let _ = write!(
            m.body,
            "define void @\"{}\"(ptr %table) {{\nentry:\n  call void @rain_export_enter()\n  %stack = load ptr, ptr @rain_stack_base\n{body}  {call} @\"{}\"({})\n  ret void\n}}\n\n",
            e.name,
            f.symbol,
            args.join(", ")
        );
    }
    // The embedded files (SPEC §11), sorted by id as the runtime's search
    // expects: their contents, or in a dev build the path to read.
    if unit.embeds {
        let mut rows = Vec::new();
        for (i, e) in p.embeds.iter().enumerate() {
            let _ = writeln!(
                m.consts,
                "@rain_embed_id.{i} = private unnamed_addr constant [{} x i8] c\"{}\"",
                e.id.len(),
                escape_bytes(e.id.as_bytes())
            );
            let (data, len, disk) = if unit.dev {
                let path = e.path.to_string_lossy();
                let _ = writeln!(
                    m.consts,
                    "@rain_embed_disk.{i} = private unnamed_addr constant [{} x i8] c\"{}\\00\"",
                    path.len() + 1,
                    escape_bytes(path.as_bytes())
                );
                ("null".to_string(), 0, format!("@rain_embed_disk.{i}"))
            } else {
                let _ = writeln!(
                    m.consts,
                    "@rain_embed_data.{i} = private unnamed_addr constant [{} x i8] c\"{}\"",
                    e.bytes.len(),
                    escape_bytes(&e.bytes)
                );
                (
                    format!("@rain_embed_data.{i}"),
                    e.bytes.len(),
                    "null".to_string(),
                )
            };
            rows.push(format!(
                "%RainEmbed {{ ptr @rain_embed_id.{i}, i64 {}, ptr {data}, i64 {len}, ptr {disk} }}",
                e.id.len()
            ));
        }
        let _ = writeln!(
            m.consts,
            "%RainEmbed = type {{ ptr, i64, ptr, i64, ptr }}\n@rain_embed_table = constant [{} x %RainEmbed] [{}]\n@rain_embed_count = constant i64 {}",
            rows.len(),
            rows.join(", "),
            rows.len()
        );
    }
    // A patch's constructor points the slots at the new bodies when the
    // running program loads it.
    if !m.patch_inits.is_empty() {
        let mut stores = String::new();
        for (body, sym) in &m.patch_inits {
            let _ = writeln!(m.consts, "@\"{sym}.slot\" = external global ptr");
            let _ = writeln!(
                stores,
                "  store atomic ptr @\"{body}\", ptr @\"{sym}.slot\" release, align 8"
            );
        }
        let _ = write!(
            m.body,
            "define internal void @rain_dev_patch() {{\nentry:\n{stores}  ret void\n}}\n\n{}\n\n",
            patch_constructor()
        );
    }
    let mut out = String::new();
    let _ = writeln!(out, "; Rain unit {}", unit.name);
    // WASM has one thread: the runtime's per-thread globals are plain.
    if m.ptr == 4 {
        out.push_str(&DECLS.replace(" thread_local global", " global"));
    } else {
        out.push_str(DECLS);
    }
    out.push_str(&os_decls());
    if m.inspect {
        out.push_str("@rain_dev_pause = external global i8\ndeclare void @rain_dev_park(i64, ptr)\ndeclare void @rain_dev_seen(ptr)\n");
    }
    out.push('\n');
    out.push_str(&m.consts);
    for d in m.decls.values() {
        if !d.is_empty() {
            out.push_str(d);
            out.push('\n');
        }
    }
    out.push('\n');
    out.push_str(&m.body);
    for h in m.helpers.values() {
        out.push_str(h);
    }
    out.push_str(METADATA);
    mark_nounwind(&out, m.unwind, &m.c_functions)
}

/// Marks declarations that can't unwind `nounwind` ([`NOUNWIND`], C
/// functions); with `panic: abort` ([`Unit::panic_abort`]), every
/// declaration and definition, so no function gets unwind tables.
fn mark_nounwind(ir: &str, unwind: bool, c: &BTreeSet<String>) -> String {
    let mut out = String::with_capacity(ir.len() + 4096);
    for line in ir.lines() {
        out.push_str(line);
        if let Some(rest) = line.strip_prefix("declare ") {
            let name = callee_of(rest).unwrap_or("");
            if !unwind || NOUNWIND.contains(&name) || LIBM.contains(&name) || c.contains(name) {
                out.push_str(" nounwind");
            }
        } else if !unwind && line.starts_with("define ") && line.ends_with(" {") {
            out.truncate(out.len() - 2);
            out.push_str(" nounwind {");
        }
        out.push('\n');
    }
    out
}

/// One module being generated.
struct Module<'a> {
    p: &'a Program,
    map: &'a SourceMap,
    /// Functions defined in this unit.
    here: BTreeSet<u32>,
    /// The symbols this unit defines or copies in: two functions may share
    /// one (the same generic instance reached twice), and a unit defines
    /// each symbol once.
    symbols: BTreeSet<String>,
    /// C strings by text: their global's name.
    cstrs: BTreeMap<String, String>,
    /// Global constant definitions.
    consts: String,
    /// String literals by text: their global's name.
    lits: BTreeMap<String, String>,
    /// Sites made so far.
    sites: u32,
    /// Counter for `@.exitsites` tables ([`Module::exit_sites`]).
    exit_tables: u32,
    /// Declarations of functions and constants defined elsewhere.
    decls: BTreeMap<String, String>,
    /// Drop and clone helpers, by name.
    helpers: BTreeMap<String, String>,
    /// Functions from other units copied in for inlining, and those still
    /// to generate.
    copies: BTreeSet<u32>,
    pending: Vec<FnId>,
    /// The dev flavor ([`Unit::dev`]).
    dev: bool,
    /// Panic sites relative to their functions ([`Unit::relative_sites`]).
    relative: bool,
    /// Frame tables and safe points for `rain dev --api` ([`Unit::inspect`]).
    inspect: bool,
    /// For a patch, what it replaces ([`Unit::patch`]).
    patch: Option<&'a crate::Patch>,
    /// A patch's replaced bodies and the symbols whose slots they take.
    patch_inits: Vec<(String, String)>,
    /// Constants whose values are known when compiling ([`crate::fold`]).
    folded: crate::fold::Folded,
    /// Linkage of the function being generated (`available_externally `
    /// for a copy).
    linkage: &'static str,
    /// The drop this unit belongs to.
    drop: usize,
    /// The target's pointer size in bytes.
    ptr: u64,
    /// Function definitions.
    body: String,
    /// A panic unwinds ([`Unit::panic_abort`] is off): functions that own
    /// something get landing pads (SPEC §7).
    unwind: bool,
    /// The C functions of `lib` blocks: C doesn't unwind.
    c_functions: BTreeSet<String>,
}

fn escape_bytes(s: &[u8]) -> String {
    let mut o = String::new();
    for &b in s {
        if b.is_ascii_graphic() && b != b'"' && b != b'\\' || b == b' ' {
            o.push(b as char);
        } else {
            let _ = write!(o, "\\{b:02X}");
        }
    }
    o
}

impl Module<'_> {
    /// The C function for an `@[Export]` one: it sets up the runtime for
    /// the calling thread, turns C strings into `String`s and back (a
    /// `malloc`ed copy the caller frees), and calls the Rain function.
    fn export_wrapper(&mut self, id: FnId, cname: &str) {
        let f = &self.p.funcs[id.0 as usize];
        let abi = self.abi(f);
        let (ret, _) = self.signature(f);
        let sym = f.symbol.clone();
        let c_ty = |t: &Ty, m: &Module| -> String {
            match t {
                Ty::Prim(Prim::String) => "ptr".into(),
                Ty::Prim(Prim::Nil) => "void".into(),
                other => m.ty(other),
            }
        };
        let ext = |t: &Ty| match t {
            Ty::Prim(Prim::Bool | Prim::UInt8 | Prim::UInt16) => "zeroext ",
            Ty::Prim(Prim::Int8 | Prim::Int16) => "signext ",
            _ => "",
        };
        let params: Vec<(Ty, Abi)> = f.locals[..f.params]
            .iter()
            .zip(&abi)
            .map(|(l, a)| (l.ty.clone(), *a))
            .collect();
        let ret_ty = f.ret.clone();
        let mut body = String::new();
        let mut cparams = Vec::new();
        let mut args = vec!["i64 0".to_string(), "ptr %stack".to_string()];
        let mut strings = Vec::new();
        let _ = writeln!(body, "  call void @rain_export_enter()");
        let _ = writeln!(body, "  %stack = load ptr, ptr @rain_stack_base");
        for (i, (t, a)) in params.iter().enumerate() {
            cparams.push(format!("{} {}%p{i}", c_ty(t, self), ext(t)));
            if *t == Ty::Prim(Prim::String) {
                let _ = writeln!(body, "  %s{i} = alloca {STR}");
                let _ = writeln!(body, "  call void @rain_str_from_c(ptr %s{i}, ptr %p{i})");
                args.push(format!("ptr %s{i}"));
                strings.push(i);
                continue;
            }
            match a {
                Abi::Pointer | Abi::Owned => {
                    let lt = self.ty(t);
                    let _ = writeln!(body, "  %a{i} = alloca {lt}");
                    let _ = writeln!(body, "  store {lt} %p{i}, ptr %a{i}");
                    args.push(format!("ptr %a{i}"));
                }
                Abi::Value => args.push(format!("{} %p{i}", self.ty(t))),
            }
        }
        let _ = writeln!(body, "  %r = call {ret} @\"{sym}\"({})", args.join(", "));
        for i in strings {
            let _ = writeln!(body, "  call void @rain_str_drop(ptr %s{i})");
        }
        let cret = c_ty(&ret_ty, self);
        match ret_ty {
            Ty::Prim(Prim::Nil) => {
                let _ = writeln!(body, "  ret void");
            }
            Ty::Prim(Prim::String) => {
                let _ = writeln!(body, "  %rs = alloca {STR}");
                let _ = writeln!(body, "  store {STR} %r, ptr %rs");
                let _ = writeln!(body, "  %c = call ptr @rain_str_cstr(ptr %rs)");
                let _ = writeln!(body, "  call void @rain_str_drop(ptr %rs)");
                let _ = writeln!(body, "  ret ptr %c");
            }
            _ => {
                let _ = writeln!(body, "  ret {cret} %r");
            }
        }
        let _ = writeln!(
            self.body,
            "define {}{cret} @\"{cname}\"({}) {{\n{body}}}\n",
            ext(&f.ret.clone()),
            cparams.join(", ")
        );
    }

    fn ty(&self, t: &Ty) -> String {
        match t {
            Ty::Prim(p) => match p {
                Prim::Int32 | Prim::Char | Prim::UInt32 => "i32".into(),
                Prim::Int64 | Prim::UInt64 => "i64".into(),
                Prim::Int8 | Prim::UInt8 => "i8".into(),
                Prim::Int16 | Prim::UInt16 => "i16".into(),
                Prim::Float32 => "float".into(),
                Prim::Float64 => "double".into(),
                Prim::Bool => "i1".into(),
                Prim::Nil => "{}".into(),
                Prim::String => STR.into(),
            },
            // A class value is a pointer to its object (null once moved).
            Ty::Struct(s) if self.p.structs[*s as usize].heap => "ptr".into(),
            Ty::Struct(s) => self.body_ty(*s),
            Ty::Union(_) => format!("{{ i32, [{} x i64] }}", self.payload_words(t)),
            Ty::Array(_) => STR.into(),
            // The value's address and its type's vtable.
            Ty::Dyn(_) => "{ ptr, ptr }".into(),
            // A pointer to the control block (a guard tags it: bit 0 set
            // for a writable borrow).
            Ty::Shared(_) | Ty::Weak(_) | Ty::Guard | Ty::Arena => "ptr".into(),
            // A runtime fiber or scope record, or a lock (null: none, or
            // moved).
            Ty::Fiber(_) | Ty::Scope | Ty::Lock | Ty::Ptr(_) => "ptr".into(),
            // A `Bool` atomic is a byte: LLVM's atomics need whole bytes.
            Ty::Atomic(t) if **t == Ty::Prim(Prim::Bool) => "i8".into(),
            Ty::Atomic(t) => self.ty(t),
            // The elements, inline (SPEC §4).
            Ty::StaticArray(e, n) => {
                format!("[{} x {}]", n.expect("a known size"), self.ty(e))
            }
            Ty::Param(_) => unreachable!("check-only code isn't compiled"),
        }
    }

    /// A struct's fields as an LLVM struct, plus the "alive" byte of a value
    /// type with `finalize` (a class's null pointer serves instead). For a
    /// class, this is its heap object.
    fn body_ty(&self, s: u32) -> String {
        let def = &self.p.structs[s as usize];
        let mut parts: Vec<String> = def.fields.iter().map(|(_, t)| self.ty(t)).collect();
        if def.finalize.is_some() && !def.heap {
            parts.push("i8".into());
        }
        if parts.is_empty() {
            "{}".into()
        } else {
            format!("{{ {} }}", parts.join(", "))
        }
    }

    /// Size and alignment of a struct's fields (a class's heap object).
    fn body_size_align(&self, s: u32) -> (u64, u64) {
        crate::layout::body_size_align(self.p, s, self.ptr)
    }

    /// A `Shared(T)` control block: strong count, weak count, borrow flag,
    /// then the value. Its LLVM type and size.
    fn shared_block(&self, t: &Ty) -> (String, u64) {
        let (s, a) = self.size_align(t);
        let a = a.max(8);
        let size = (24u64.div_ceil(a) * a + s).div_ceil(a) * a;
        (format!("{{ i64, i64, i64, {} }}", self.ty(t)), size)
    }

    /// Size and alignment of a type's LLVM layout, in bytes.
    fn size_align(&self, t: &Ty) -> (u64, u64) {
        crate::layout::size_align(self.p, t, self.ptr)
    }

    /// How many 8-byte words a union's payload needs for its largest member.
    fn payload_words(&self, t: &Ty) -> u64 {
        crate::layout::payload_words(self.p, t, self.ptr)
    }

    /// A name for a type in helper function names.
    fn type_key(&self, t: &Ty) -> String {
        self.p.ty_name(t)
    }

    /// A NUL-terminated C string constant.
    fn cstr(&mut self, s: &str) -> String {
        if let Some(n) = self.cstrs.get(s) {
            return n.clone();
        }
        let name = format!("@.c{}", self.cstrs.len());
        let _ = writeln!(
            self.consts,
            "{name} = private unnamed_addr constant [{} x i8] c\"{}\\00\"",
            s.len() + 1,
            escape_bytes(s.as_bytes())
        );
        self.cstrs.insert(s.to_string(), name.clone());
        name
    }

    /// A `String` constant (static bytes, never freed).
    fn lit(&mut self, s: &str) -> String {
        if s.is_empty() {
            return format!("{STR} {{ ptr null, i64 0, i64 0 }}");
        }
        let name = match self.lits.get(s) {
            Some(n) => n.clone(),
            None => {
                let name = format!("@.s{}", self.lits.len());
                let _ = writeln!(
                    self.consts,
                    "{name} = private unnamed_addr constant [{} x i8] c\"{}\"",
                    s.len(),
                    escape_bytes(s.as_bytes())
                );
                self.lits.insert(s.to_string(), name.clone());
                name
            }
        };
        format!("{STR} {{ ptr {name}, i64 {}, i64 0 }}", s.len())
    }

    /// A site record for panic reports: function, span, and the rendered
    /// source snippet.
    fn site(
        &mut self,
        owner: &Function,
        span: Span,
        label: Option<&str>,
        secondary: Option<&(Span, String)>,
    ) -> String {
        let func = owner.name.as_str();
        if self.relative && span.file == owner.span.file {
            return self.relative_site(owner, span, label, secondary);
        }
        let file = self.map.file(span.file);
        let lc = file.line_col(span.start);
        let loc = format!("{}:{}:{}", file.name, lc.line, lc.col);
        // Render a diagnostic with marker text to get the exact layout.
        // The markers are private-use characters, not control characters,
        // which `render::human` shows as symbols.
        let (msg_mark, note_mark) = ('\u{e000}', '\u{e001}');
        let mut d = Diagnostic::new(&R0101, msg_mark.to_string()).at(span);
        if let Some(l) = label {
            d = d.label(l);
        }
        if let Some((s, m)) = secondary {
            d = d.secondary(*s, m.clone());
        }
        let d = d.note(note_mark.to_string());
        let text = render::human(self.map, &[d]);
        let after_msg = &text[text.find(msg_mark).map_or(0, |i| i + msg_mark.len_utf8())..];
        let after_msg = after_msg.strip_prefix('\n').unwrap_or(after_msg);
        let note_at = after_msg.find(note_mark).unwrap_or(after_msg.len());
        let before_note = &after_msg[..note_at];
        let line_start = before_note.rfind('\n').map_or(0, |i| i + 1);
        let snippet = &before_note[..line_start];
        let pad_len = before_note[line_start..].find(" = note: ").unwrap_or(0);
        let pad = " ".repeat(pad_len);
        let f = self.cstr(func);
        let fl = self.cstr(&file.name);
        let lo = self.cstr(&loc);
        let pd = self.cstr(&pad);
        let sn = self.cstr(snippet);
        // For panics inside a drop: the label and the second location, for
        // the machine-readable report (the snippet already shows them).
        let lb = label.map_or("null".to_string(), |l| self.cstr(l));
        let (sf, ss, se, sl) = match secondary {
            Some((s, m)) => {
                let name = self.map.file(s.file).name.clone();
                (self.cstr(&name), s.start, s.end, self.cstr(m))
            }
            None => ("null".to_string(), 0, 0, "null".to_string()),
        };
        let name = format!("@.site{}", self.sites);
        self.sites += 1;
        let _ = writeln!(
            self.consts,
            "{name} = private constant {{ ptr, ptr, i64, i64, ptr, ptr, ptr, ptr, ptr, i64, i64, ptr, ptr }} {{ ptr {f}, ptr {fl}, i64 {}, i64 {}, ptr {lo}, ptr {pd}, ptr {sn}, ptr {lb}, ptr {sf}, i64 {ss}, i64 {se}, ptr {sl}, ptr null }}",
            span.start, span.end
        );
        name
    }

    /// A table of sites (`ptr` constants, or `null`), one per return of a
    /// function, for a shared drop to pick its site from
    /// ([`FnGen::exit_drops`]).
    fn exit_sites(&mut self, sites: &[String]) -> String {
        let name = format!("@.exitsites{}", self.exit_tables);
        self.exit_tables += 1;
        let entries: Vec<String> = sites.iter().map(|s| format!("ptr {s}")).collect();
        let _ = writeln!(
            self.consts,
            "{name} = private constant [{} x ptr] [{}]",
            sites.len(),
            entries.join(", ")
        );
        name
    }

    /// A site record for a program `rain dev` runs: positions relative to
    /// `owner`'s start (a secondary span in another file stays as it is),
    /// `owner`'s symbol as its key, and no rendered text, which `rain dev`
    /// makes from the source as it is when a panic is reported. So the
    /// record, and the function's code, stay the same when an edit above
    /// it moves the function.
    fn relative_site(
        &mut self,
        owner: &Function,
        span: Span,
        label: Option<&str>,
        secondary: Option<&(Span, String)>,
    ) -> String {
        let base = i64::from(owner.span.start);
        let file = self.map.file(span.file).name.clone();
        let f = self.cstr(&owner.name);
        let fl = self.cstr(&file);
        let empty = self.cstr("");
        let key = self.cstr(&owner.symbol);
        let lb = label.map_or("null".to_string(), |l| self.cstr(l));
        let (sf, ss, se, sl) = match secondary {
            Some((s, m)) => {
                let name = self.map.file(s.file).name.clone();
                let shift = if s.file == owner.span.file { base } else { 0 };
                (
                    self.cstr(&name),
                    i64::from(s.start) - shift,
                    i64::from(s.end) - shift,
                    self.cstr(m),
                )
            }
            None => ("null".to_string(), 0, 0, "null".to_string()),
        };
        let name = format!("@.site{}", self.sites);
        self.sites += 1;
        let _ = writeln!(
            self.consts,
            "{name} = private constant {{ ptr, ptr, i64, i64, ptr, ptr, ptr, ptr, ptr, i64, i64, ptr, ptr }} {{ ptr {f}, ptr {fl}, i64 {}, i64 {}, ptr {empty}, ptr {empty}, ptr {empty}, ptr {lb}, ptr {sf}, i64 {ss}, i64 {se}, ptr {sl}, ptr {key} }}",
            i64::from(span.start) - base,
            i64::from(span.end) - base
        );
        name
    }

    /// How each parameter of a function is passed.
    fn abi(&self, f: &Function) -> Vec<Abi> {
        f.locals[..f.params]
            .iter()
            .map(|l| match l.kind {
                LocalKind::Param(ParamKind::Mut) | LocalKind::SelfParam(ParamKind::Mut) => {
                    Abi::Pointer
                }
                LocalKind::Param(ParamKind::Read) | LocalKind::SelfParam(ParamKind::Read)
                    if !self.p.is_copy(&l.ty) || self.big(&l.ty) =>
                {
                    Abi::Pointer
                }
                // Procs and spawned blocks are called from thunks that
                // keep their arguments as values.
                _ if self.big(&l.ty) && f.parent.is_none() => Abi::Owned,
                _ => Abi::Value,
            })
            .collect()
    }

    /// Whether a value of this type holds a big inline array (a
    /// `StaticArray` over 64 bytes, or a value holding one): moved and
    /// copied with `memcpy`, passed by pointer and returned through one
    /// (`ret_out`). LLVM takes a first-class array apart element by
    /// element, which took minutes to compile for a few thousand bytes.
    fn big(&self, t: &Ty) -> bool {
        fn has(p: &Program, t: &Ty, seen: &mut Vec<u32>) -> bool {
            match t {
                Ty::StaticArray(..) => true,
                Ty::Union(ms) => ms.iter().any(|m| has(p, m, seen)),
                Ty::Struct(s) if !p.structs[*s as usize].heap => {
                    if seen.contains(s) {
                        return false;
                    }
                    seen.push(*s);
                    p.structs[*s as usize]
                        .fields
                        .iter()
                        .any(|(_, f)| has(p, f, seen))
                }
                _ => false,
            }
        }
        has(self.p, t, &mut Vec::new()) && self.size_align(t).0 > 64
    }

    /// [`FnGen::global_locals`] for `f`: each lent local of a big type, or
    /// of one changed in place (an `Atomic`, a `Lock`: a change to a copy
    /// of it is lost), whose every assignment reads the same constant, with
    /// that constant's global.
    fn global_locals(&self, f: &Function) -> BTreeMap<u32, String> {
        let mut seen: BTreeMap<u32, Option<u32>> = BTreeMap::new();
        for b in &f.blocks {
            for (st, _) in &b.stmts {
                let Statement::Assign(p, rv) = st else {
                    continue;
                };
                if !p.fields.is_empty() || f.locals[p.local.0 as usize].kind != LocalKind::Lent {
                    continue;
                }
                let g = match rv {
                    Rvalue::Global(g) => Some(*g),
                    _ => None,
                };
                let e = seen.entry(p.local.0).or_insert(g);
                if *e != g {
                    *e = None;
                }
            }
        }
        seen.into_iter()
            .filter_map(|(l, g)| {
                let g = g?;
                let ty = &f.locals[l as usize].ty;
                if !self.big(ty) && !self.p.changed_in_place(ty) {
                    return None;
                }
                let (_, init) = self.p.globals[g as usize];
                Some((
                    l,
                    format!("@\"{}.value\"", self.p.funcs[init.0 as usize].symbol),
                ))
            })
            .collect()
    }

    /// The line that zeroes a value of type `t` at `ptr`: a `memset` for a
    /// big inline array, which LLVM would otherwise store element by
    /// element.
    fn zero_line(&self, t: &Ty, ptr: &str) -> String {
        if self.big(t) {
            let size = self.size_align(t).0;
            format!("call void @llvm.memset.p0.i64(ptr {ptr}, i8 0, i64 {size}, i1 false)")
        } else {
            format!("store {} zeroinitializer, ptr {ptr}", self.ty(t))
        }
    }

    /// Whether `f` returns its value through a pointer the caller passes
    /// last (a big inline array, as `big` says) rather than as a value.
    fn ret_out(&self, f: &Function) -> bool {
        f.parent.is_none() && self.big(&f.ret)
    }

    /// What LLVM may assume about parameter `i` of `f`'s definition. A
    /// pointer parameter points at the caller's place, valid for the whole
    /// call. And no other pointer reaches that memory while the call writes
    /// it (SPEC §1.3, §1.5): a `mut` parameter borrows it exclusively, and
    /// a read-only one is changed by nobody during the call, so it is
    /// `noalias`, as Rust's `&mut T` and `&T` are. The exceptions are
    /// values changed through a read-only borrow (an `Atomic`, a `Lock`)
    /// or by the runtime (handles of scopes, fibers, guards, arenas,
    /// `Shared`), which other fibers or threads may touch meanwhile. Dev
    /// builds, whose frames `rain dev --api` reads while stopped, assume
    /// nothing.
    fn param_attrs(&self, f: &Function, i: usize, abi: Abi) -> String {
        if self.dev || abi == Abi::Value {
            return String::new();
        }
        let ty = &f.locals[i].ty;
        let (size, align) = crate::layout::size_align(self.p, ty, self.ptr);
        let mut a = String::new();
        if plain_memory(self.p, ty, &mut Vec::new()) {
            a.push_str(" noalias");
        }
        a.push_str(&format!(" nonnull align {align}"));
        if size > 0 {
            a.push_str(&format!(" dereferenceable({size})"));
        }
        a
    }

    /// A function's LLVM return type and parameter types (after the
    /// hidden depth and stack). A function that returns through a pointer
    /// (`ret_out`) returns `void` and takes the pointer last.
    fn signature(&self, f: &Function) -> (String, Vec<String>) {
        let mut params: Vec<String> = self
            .abi(f)
            .iter()
            .zip(&f.locals)
            .map(|(a, l)| match a {
                Abi::Pointer | Abi::Owned => "ptr".to_string(),
                Abi::Value => self.ty(&l.ty),
            })
            .collect();
        if self.ret_out(f) {
            params.push("ptr".to_string());
            return ("void".to_string(), params);
        }
        (self.ty(&f.ret), params)
    }

    /// Declares a function defined in another unit.
    fn use_fn(&mut self, id: FnId) {
        if self.here.contains(&id.0) || self.copies.contains(&id.0) {
            return;
        }
        let f = &self.p.funcs[id.0 as usize];
        let size: usize = f.blocks.iter().map(|b| b.stmts.len() + 1).sum();
        // A dev build copies nothing: a copy wouldn't see a patch.
        if !self.dev
            && size <= INLINE_STATEMENTS
            && !f.check_only
            && (f.drop != self.drop || f.instance)
        {
            self.copies.insert(id.0);
            if self.symbols.insert(f.symbol.clone()) {
                self.pending.push(id);
            }
            return;
        }
        if self.symbols.contains(&f.symbol) {
            return;
        }
        let key = format!("fn {}", f.symbol);
        if self.decls.contains_key(&key) {
            return;
        }
        let (ret, params) = self.signature(f);
        let mut all = vec!["i64".to_string(), "ptr".to_string()];
        all.extend(params);
        let line = format!("declare {ret} @\"{}\"({})", f.symbol, all.join(", "));
        self.decls.insert(key, line);
    }

    /// The drop (or free-only) helper for a union: drops the member its tag
    /// names, then zeroes the value.
    fn union_helper(&mut self, kind: &str, ty: &Ty, free_only: bool) -> String {
        let name = format!("@\"{kind}.{}\"", self.type_key(ty));
        if self.helpers.contains_key(&name) {
            return name;
        }
        self.helpers.insert(name.clone(), String::new());
        let Ty::Union(ms) = ty else { unreachable!() };
        let lty = self.ty(ty);
        // A nilable value's tag check is inlined, as a class's is (see
        // `class_helper`), so LLVM drops the calls for places it knows are
        // nil or moved out of. Unions with more to drop stay calls.
        let small = ms.iter().filter(|m| self.p.needs_drop(m)).count() <= 2;
        let mut b = format!(
            "define internal void {name}(ptr %p){} {{\nentry:\n  %tp = getelementptr inbounds {lty}, ptr %p, i32 0, i32 0\n  %tag = load i32, ptr %tp\n  %pay = getelementptr inbounds {lty}, ptr %p, i32 0, i32 1\n",
            if small { " alwaysinline" } else { "" }
        );
        for (i, m) in ms.clone().iter().enumerate() {
            if !self.p.needs_drop(m) {
                continue;
            }
            let h = if free_only {
                self.free_helper(m)
            } else {
                self.drop_helper(m)
            };
            let _ = writeln!(
                b,
                "  %is{i} = icmp eq i32 %tag, {i}\n  br i1 %is{i}, label %d{i}, label %n{i}\nd{i}:\n  call void {h}(ptr %pay)\n  br label %n{i}\nn{i}:"
            );
        }
        if !free_only {
            let _ = writeln!(b, "  {}", self.zero_line(ty, "%p"));
        }
        let _ = writeln!(b, "  ret void\n}}\n");
        self.helpers.insert(name.clone(), b);
        name
    }

    /// The drop (or free-only) helper for an array: drops each element in
    /// order, then frees the buffer.
    fn array_helper(&mut self, kind: &str, ty: &Ty, free_only: bool) -> String {
        let name = format!("@\"{kind}.{}\"", self.type_key(ty));
        if self.helpers.contains_key(&name) {
            return name;
        }
        self.helpers.insert(name.clone(), String::new());
        let Ty::Array(e) = ty else { unreachable!() };
        let elty = self.ty(e);
        let size = self.size_align(e).0;
        let mut b = format!("define internal void {name}(ptr %p) {{\nentry:\n");
        if **e == Ty::Prim(Prim::String) {
            // Strings, the commonest elements (`split`, `lines`), are
            // dropped in one call that frees each and then the buffer.
            let _ = writeln!(
                b,
                "  call void @rain_array_drop_strs(ptr %p)\n  ret void\n}}\n"
            );
            self.helpers.insert(name.clone(), b);
            return name;
        }
        if self.p.needs_drop(e) {
            let h = if free_only {
                self.free_helper(e)
            } else {
                self.drop_helper(e)
            };
            let _ = write!(
                b,
                "  %i = alloca i64
  store i64 0, ptr %i
  %lp = getelementptr inbounds {STR}, ptr %p, i32 0, i32 1
  %bp = getelementptr inbounds {STR}, ptr %p, i32 0, i32 0
  br label %head
head:
  %iv = load i64, ptr %i
  %len = load i64, ptr %lp
  %more = icmp slt i64 %iv, %len
  br i1 %more, label %body, label %done
body:
  %buf = load ptr, ptr %bp
  %ep = getelementptr inbounds {elty}, ptr %buf, i64 %iv
  call void {h}(ptr %ep)
  %next = add i64 %iv, 1
  store i64 %next, ptr %i
  br label %head
done:
"
            );
        }
        // The buffer is freed only if there is one (no call otherwise), as
        // `rain_array_free` would, but without passing it the array: an
        // array whose address goes nowhere else stays in registers.
        let _ = writeln!(
            b,
            "  %cp = getelementptr inbounds {STR}, ptr %p, i32 0, i32 2\n  %cap = load i64, ptr %cp\n  %own = icmp ne i64 %cap, 0\n  br i1 %own, label %live, label %none\nlive:\n  %bp0 = getelementptr inbounds {STR}, ptr %p, i32 0, i32 0\n  %buf0 = load ptr, ptr %bp0\n  %bytes = mul i64 %cap, {size}\n  call void @rain_box_free(ptr %buf0, i64 %bytes)\n  store {STR} zeroinitializer, ptr %p\n  ret void\nnone:\n  store {STR} zeroinitializer, ptr %p\n  ret void\n}}\n"
        );
        self.helpers.insert(name.clone(), b);
        name
    }

    /// Drops (or frees) each element of a `StaticArray` in turn, first to
    /// last: `void(ptr)`. Each element's own helper leaves it zero.
    fn static_array_helper(&mut self, kind: &str, ty: &Ty, free_only: bool) -> String {
        let name = format!("@\"{kind}.{}\"", self.type_key(ty));
        if self.helpers.contains_key(&name) {
            return name;
        }
        self.helpers.insert(name.clone(), String::new());
        let Ty::StaticArray(e, n) = ty else {
            unreachable!()
        };
        let n = n.expect("a known size");
        let aty = self.ty(ty);
        let h = if free_only {
            self.free_helper(e)
        } else {
            self.drop_helper(e)
        };
        let b = format!(
            "define internal void {name}(ptr %p) {{
entry:
  br label %head
head:
  %iv = phi i64 [ 0, %entry ], [ %next, %body ]
  %more = icmp ult i64 %iv, {n}
  br i1 %more, label %body, label %done
body:
  %ep = getelementptr inbounds {aty}, ptr %p, i64 0, i64 %iv
  call void {h}(ptr %ep)
  %next = add i64 %iv, 1
  br label %head
done:
  ret void
}}
"
        );
        self.helpers.insert(name.clone(), b);
        name
    }

    /// The LLVM type of interface `d`'s vtables: the box's drop and free
    /// functions (or null), the value's size, then each method's thunk.
    fn vtable_ty(&self, d: u32) -> String {
        format!(
            "{{ ptr, ptr, i64, [{} x ptr]{} }}",
            self.p.dyns[d as usize].slots.len(),
            if self.inspect { ", i64" } else { "" }
        )
    }

    /// How a call through an interface passes each argument, `self` first.
    fn slot_abi(&self, slot: &DynSlot) -> Vec<Abi> {
        // `self` is always the box's (or lent place's) address.
        let mut out = vec![Abi::Pointer];
        for (t, k) in &slot.params {
            out.push(match k {
                ParamKind::Mut => Abi::Pointer,
                ParamKind::Read if !self.p.is_copy(t) || self.big(t) => Abi::Pointer,
                _ => Abi::Value,
            });
        }
        out
    }

    /// The vtable global for implementation `v`, defined in this unit. A
    /// named type's vtable is shared by every unit (`linkonce_odr`, named by
    /// the types), so its address identifies the type: what testing an
    /// abstract class's value compares. A proc's stays private.
    fn vtable(&mut self, v: u32) -> String {
        let shared = match &self.p.vtables[v as usize].ty {
            Ty::Struct(s) => !self.p.structs[*s as usize].name.ends_with(" env"),
            _ => true,
        };
        let name = if shared {
            let vt = &self.p.vtables[v as usize];
            format!(
                "@\"vt.{} as {}\"",
                self.p.ty_name(&vt.ty),
                self.p.dyns[vt.dyn_ as usize].name
            )
        } else {
            format!("@\"vt.{v}\"")
        };
        if self.helpers.contains_key(&name) {
            return name;
        }
        self.helpers.insert(name.clone(), String::new());
        let vt = self.p.vtables[v as usize].clone();
        let d = &self.p.dyns[vt.dyn_ as usize];
        let slots = d.slots.clone();
        let (drop, free) = if self.p.needs_drop(&vt.ty) {
            (self.drop_helper(&vt.ty), self.free_helper(&vt.ty))
        } else {
            ("null".to_string(), "null".to_string())
        };
        let size = self.size_align(&vt.ty).0;
        let mut thunks = Vec::new();
        for (i, slot) in slots.iter().enumerate() {
            thunks.push(format!(
                "ptr {}",
                self.thunk(v, i, slot, vt.methods[i], &vt.ty)
            ));
        }
        let lty = self.vtable_ty(vt.dyn_);
        let linkage = if shared { "linkonce_odr" } else { "internal" };
        let def = format!(
            "{name} = {linkage} constant {lty} {{ ptr {drop}, ptr {free}, i64 {size}, [{} x ptr] [{}]{} }}\n\n",
            slots.len(),
            thunks.join(", "),
            if self.inspect {
                format!(", i64 {v}")
            } else {
                String::new()
            }
        );
        self.helpers.insert(name.clone(), def);
        name
    }

    /// Calls `f`, a type's method for an interface slot, with `self` given
    /// as a pointer to the value (loaded first if `f` takes it by value).
    fn thunk(&mut self, v: u32, i: usize, slot: &DynSlot, f: FnId, ty: &Ty) -> String {
        let name = format!("@\"vt.{v}.{i}\"");
        self.use_fn(f);
        let callee = &self.p.funcs[f.0 as usize];
        let fabi = self.abi(callee);
        let (ret, ptys) = self.signature(callee);
        let sym = callee.symbol.clone();
        let cabi = self.slot_abi(slot);
        let mut params = vec![
            "i64 %depth".to_string(),
            "ptr %stack".to_string(),
            "ptr %self".to_string(),
        ];
        let mut args = vec!["i64 %depth".to_string(), "ptr %stack".to_string()];
        let mut b = String::new();
        if fabi[0] == Abi::Pointer {
            args.push("ptr %self".to_string());
        } else if fabi[0] == Abi::Owned {
            let lty = self.ty(ty);
            let size = self.size_align(ty).0;
            let _ = writeln!(
                b,
                "  %me = alloca {lty}\n  call void @llvm.memcpy.p0.p0.i64(ptr %me, ptr %self, i64 {size}, i1 false)"
            );
            args.push("ptr %me".to_string());
        } else {
            let lty = self.ty(ty);
            let _ = writeln!(b, "  %me = load {lty}, ptr %self");
            args.push(format!("{lty} %me"));
        }
        for k in 1..fabi.len() {
            let (pt, _) = &slot.params[k - 1];
            let lty = self.ty(pt);
            match (cabi[k], fabi[k]) {
                (Abi::Pointer, Abi::Pointer) => {
                    params.push(format!("ptr %p{k}"));
                    args.push(format!("ptr %p{k}"));
                }
                (Abi::Value, Abi::Value) => {
                    params.push(format!("{} %p{k}", ptys[k]));
                    args.push(format!("{} %p{k}", ptys[k]));
                }
                (Abi::Pointer, Abi::Value) => {
                    params.push(format!("ptr %p{k}"));
                    let _ = writeln!(b, "  %v{k} = load {lty}, ptr %p{k}");
                    args.push(format!("{lty} %v{k}"));
                }
                (Abi::Value, Abi::Pointer | Abi::Owned) => {
                    params.push(format!("{lty} %p{k}"));
                    let _ = writeln!(b, "  %s{k} = alloca {lty}\n  store {lty} %p{k}, ptr %s{k}");
                    args.push(format!("ptr %s{k}"));
                }
                // The callee owns its copy of a big value.
                (Abi::Pointer, Abi::Owned) => {
                    params.push(format!("ptr %p{k}"));
                    let size = self.size_align(pt).0;
                    let _ = writeln!(
                        b,
                        "  %s{k} = alloca {lty}\n  call void @llvm.memcpy.p0.p0.i64(ptr %s{k}, ptr %p{k}, i64 {size}, i1 false)"
                    );
                    args.push(format!("ptr %s{k}"));
                }
                (Abi::Owned, _) => unreachable!("interface slots take values or pointers"),
            }
        }
        let def = if self.ret_out(callee) {
            // The slot returns the value; the method writes it through a
            // pointer.
            let rt = self.ty(&callee.ret);
            args.push("ptr %out".to_string());
            format!(
                "define internal {rt} {name}({}) {{\nentry:\n  %out = alloca {rt}\n{b}  call void @\"{sym}\"({})\n  %r = load {rt}, ptr %out\n  ret {rt} %r\n}}\n\n",
                params.join(", "),
                args.join(", ")
            )
        } else {
            format!(
                "define internal {ret} {name}({}) {{\nentry:\n{b}  %r = call {ret} @\"{sym}\"({})\n  ret {ret} %r\n}}\n\n",
                params.join(", "),
                args.join(", ")
            )
        };
        self.helpers.insert(name.clone(), def);
        name
    }

    /// Drops (or with `free_only`, frees) an interface value's box: the
    /// value inside through its vtable, then the box. Null is moved out.
    fn dyn_helper(&mut self, free_only: bool) -> String {
        let kind = if free_only { "free" } else { "drop" };
        let name = format!("@\"{kind}.dyn\"");
        if self.helpers.contains_key(&name) {
            return name;
        }
        let slot = if free_only { 1 } else { 0 };
        let def = format!(
            "define internal void {name}(ptr %p) {{
entry:
  %data = load ptr, ptr %p
  %none = icmp eq ptr %data, null
  br i1 %none, label %done, label %some
some:
  %vp = getelementptr inbounds {{ ptr, ptr }}, ptr %p, i32 0, i32 1
  %vt = load ptr, ptr %vp
  %hp = getelementptr inbounds {{ ptr, ptr, i64 }}, ptr %vt, i32 0, i32 {slot}
  %h = load ptr, ptr %hp
  %noh = icmp eq ptr %h, null
  br i1 %noh, label %free, label %call
call:
  call void %h(ptr %data)
  br label %free
free:
  %sp = getelementptr inbounds {{ ptr, ptr, i64 }}, ptr %vt, i32 0, i32 2
  %size = load i64, ptr %sp
  call void @rain_box_free(ptr %data, i64 %size)
  store {{ ptr, ptr }} zeroinitializer, ptr %p
  br label %done
done:
  ret void
}}

"
        );
        self.helpers.insert(name.clone(), def);
        name
    }

    /// Drops a `Shared` handle (the last one drops the value), a `Weak`
    /// handle, or a borrow guard (releasing the borrow). Null is moved out.
    fn shared_helper(&mut self, ty: &Ty) -> String {
        let name = format!("@\"drop.{}\"", self.type_key(ty));
        if self.helpers.contains_key(&name) {
            return name;
        }
        self.helpers.insert(name.clone(), String::new());
        let mut b = format!(
            "define internal void {name}(ptr %p) {{
entry:
  %h = load ptr, ptr %p
  %gone = icmp eq ptr %h, null
  br i1 %gone, label %done, label %live
live:
"
        );
        match ty {
            Ty::Guard => {
                let _ = writeln!(
                    b,
                    "  call void @rain_unborrow(ptr %h)
  br label %clear"
                );
            }
            Ty::Shared(t) => {
                let (block, size) = self.shared_block(t);
                let _ = writeln!(
                    b,
                    "  %sp = getelementptr inbounds {block}, ptr %h, i32 0, i32 0
  %old = atomicrmw sub ptr %sp, i64 1 seq_cst
  %last = icmp eq i64 %old, 1
  br i1 %last, label %value, label %clear
value:"
                );
                if self.p.needs_drop(t) {
                    let h = self.drop_helper(t);
                    let _ = writeln!(
                        b,
                        "  %vp = getelementptr inbounds {block}, ptr %h, i32 0, i32 3\n  call void {h}(ptr %vp)"
                    );
                }
                let _ = writeln!(
                    b,
                    "  %wp = getelementptr inbounds {block}, ptr %h, i32 0, i32 1
  %oldw = atomicrmw sub ptr %wp, i64 1 seq_cst
  %lastw = icmp eq i64 %oldw, 1
  br i1 %lastw, label %free, label %clear
free:
  call void @rain_box_free(ptr %h, i64 {size})
  br label %clear"
                );
            }
            Ty::Weak(t) => {
                let (block, size) = self.shared_block(t);
                let _ = writeln!(
                    b,
                    "  %wp = getelementptr inbounds {block}, ptr %h, i32 0, i32 1
  %oldw = atomicrmw sub ptr %wp, i64 1 seq_cst
  %lastw = icmp eq i64 %oldw, 1
  br i1 %lastw, label %free, label %clear
free:
  call void @rain_box_free(ptr %h, i64 {size})
  br label %clear"
                );
            }
            _ => unreachable!("not a Shared type"),
        }
        let _ = writeln!(
            b,
            "clear:\n  store ptr null, ptr %p\n  br label %done\ndone:\n  ret void\n}}\n"
        );
        self.helpers.insert(name.clone(), b);
        name
    }

    /// Frees an explicit arena (null: moved out).
    fn arena_helper(&mut self) -> String {
        let name = "@\"drop.Arena\"".to_string();
        if !self.helpers.contains_key(&name) {
            self.helpers.insert(
                name.clone(),
                format!(
                    "define internal void {name}(ptr %p) {{\nentry:\n  %a = load ptr, ptr %p\n  call void @rain_arena_free(ptr %a)\n  store ptr null, ptr %p\n  ret void\n}}\n\n"
                ),
            );
        }
        name
    }

    /// Drops a fiber handle: `void(ptr)`.
    fn fiber_helper(&mut self, ty: &Ty) -> String {
        let name = format!("@\"drop.{}\"", self.type_key(ty));
        if !self.helpers.contains_key(&name) {
            self.helpers.insert(
                name.clone(),
                format!(
                    "define internal void {name}(ptr %p) {{\nentry:\n  %h = load ptr, ptr %p\n  %gone = icmp eq ptr %h, null\n  br i1 %gone, label %done, label %live\nlive:\n  call void @rain_fiber_release(ptr %h)\n  store ptr null, ptr %p\n  br label %done\ndone:\n  ret void\n}}\n\n"
                ),
            );
        }
        name
    }

    /// The thunk a spawned fiber starts in: it reads the arguments (a
    /// struct of type `args`, freed once read) and calls the function with
    /// them, storing its value: `void(ptr args, ptr out)`.
    fn spawn_thunk(
        &mut self,
        id: FnId,
        args: &str,
        params: &[String],
        inline: &[Option<String>],
    ) -> String {
        let f = &self.p.funcs[id.0 as usize];
        let name = format!("@\"spawn.thunk.{}\"", f.symbol);
        if self.helpers.contains_key(&name) {
            return name;
        }
        let (ret, _) = self.signature(f);
        let sym = f.symbol.clone();
        let pers = self.personality();
        let mut b = format!(
            "define internal void {name}(ptr %args, ptr %out){pers} {{\nentry:\n  %stack = load ptr, ptr @rain_stack_base\n"
        );
        let mut vals = vec!["i64 0".to_string(), "ptr %stack".to_string()];
        for (i, t) in params.iter().enumerate() {
            if let Some(Some(vt)) = inline.get(i) {
                // The fiber's own copy, on its stack (the record is freed
                // before the call).
                let _ = writeln!(
                    b,
                    "  %p{i} = getelementptr inbounds {args}, ptr %args, i32 0, i32 {i}\n  %c{i} = alloca {vt}\n  call void @llvm.memcpy.p0.p0.i64(ptr %c{i}, ptr %p{i}, i64 ptrtoint (ptr getelementptr ({vt}, ptr null, i32 1) to i64), i1 false)"
                );
                vals.push(format!("ptr %c{i}"));
                continue;
            }
            let _ = writeln!(
                b,
                "  %p{i} = getelementptr inbounds {args}, ptr %args, i32 0, i32 {i}\n  %a{i} = load {t}, ptr %p{i}"
            );
            vals.push(format!("{t} %a{i}"));
        }
        let _ = write!(
            b,
            "  call void @rain_spawn_args_free(ptr %args, i64 ptrtoint (ptr getelementptr ({args}, ptr null, i32 1) to i64))\n{}",
            self.entry_call(&ret, &sym, &vals, "store {ret} %r, ptr %out\n  ret void")
        );
        self.helpers.insert(name.clone(), b);
        name
    }

    /// For each parameter of spawned function `id`: the LLVM type of a
    /// copy-type value that its spawn record holds inline, where the
    /// parameter is passed by pointer (a big read-only one, `Abi::Pointer`).
    /// SPEC §9: a spawned block's copy-type captures are copied when it's
    /// spawned; a pointer to the spawner's variable let the fiber see later
    /// changes, and on other threads race them.
    ///
    fn spawn_inline(&self, id: FnId, abi: &[Abi]) -> Vec<Option<String>> {
        let f = &self.p.funcs[id.0 as usize];
        abi.iter()
            .enumerate()
            .map(|(i, a)| {
                let t = &f.locals[i].ty;
                (*a == Abi::Pointer && self.p.is_copy(t)).then(|| self.ty(t))
            })
            .collect()
    }

    /// A `par_map` task: `void(ptr env, i64 i)`, calling the block's
    /// function with the captures from `env` (a struct of type `env_ty`,
    /// then pointers to the elements and the results) and element `i`,
    /// storing the value as result `i`.
    fn par_task(
        &mut self,
        id: FnId,
        env_ty: &str,
        params: &[String],
        elem: &str,
        out: &str,
        elem_by_pointer: bool,
    ) -> String {
        let f = &self.p.funcs[id.0 as usize];
        let name = format!("@\"par.task.{}\"", f.symbol);
        if self.helpers.contains_key(&name) {
            return name;
        }
        let (ret, _) = self.signature(f);
        let sym = f.symbol.clone();
        let k = params.len() - 1;
        let pers = self.personality();
        let mut b = format!(
            "define internal void {name}(ptr %env, i64 %i){pers} {{\nentry:\n  %stack = load ptr, ptr @rain_stack_base\n"
        );
        let mut vals = vec!["i64 0".to_string(), "ptr %stack".to_string()];
        for (i, t) in params[..k].iter().enumerate() {
            let _ = writeln!(
                b,
                "  %p{i} = getelementptr inbounds {env_ty}, ptr %env, i32 0, i32 {i}\n  %a{i} = load {t}, ptr %p{i}"
            );
            vals.push(format!("{t} %a{i}"));
        }
        let _ = writeln!(
            b,
            "  %dp = getelementptr inbounds {env_ty}, ptr %env, i32 0, i32 {k}\n  %data = load ptr, ptr %dp\n  %e = getelementptr inbounds {elem}, ptr %data, i64 %i"
        );
        if elem_by_pointer {
            vals.push("ptr %e".into());
        } else {
            let _ = writeln!(b, "  %ev = load {elem}, ptr %e");
            vals.push(format!("{elem} %ev"));
        }
        let after = format!(
            "%op = getelementptr inbounds {env_ty}, ptr %env, i32 0, i32 {}\n  %odata = load ptr, ptr %op\n  %slot = getelementptr inbounds {out}, ptr %odata, i64 %i\n  store {ret} %r, ptr %slot\n  ret void",
            k + 1
        );
        b.push_str(&self.entry_call(&ret, &sym, &vals, &after));
        self.helpers.insert(name.clone(), b);
        name
    }

    /// The personality a definition with landing pads names.
    fn personality(&self) -> &'static str {
        if self.unwind {
            " personality ptr @rain_personality"
        } else {
            ""
        }
    }

    /// The end of a fiber's entry thunk: the call of the fiber's function
    /// (`%r`), then `after`. Where a panic unwinds, the call is an `invoke`
    /// whose landing pad catches it and ends the fiber (`rain_fiber_caught`;
    /// SPEC §7), so no panic unwinds past a fiber's entry.
    fn entry_call(&self, ret: &str, sym: &str, vals: &[String], after: &str) -> String {
        let after = after.replace("{ret}", ret);
        if !self.unwind {
            return format!(
                "  %r = call {ret} @\"{sym}\"({})\n  {after}\n}}\n",
                vals.join(", ")
            );
        }
        format!(
            "  %r = invoke {ret} @\"{sym}\"({}) to label %done unwind label %caught\ndone:\n  {after}\ncaught:\n  %lp = landingpad {{ ptr, i32 }} catch ptr null\n  %x = extractvalue {{ ptr, i32 }} %lp, 0\n  call void @rain_fiber_caught(ptr %x)\n  ret void\n}}\n",
            vals.join(", ")
        )
    }

    /// Frees a lock: `void(ptr)`.
    fn lock_helper(&mut self) -> String {
        let name = "@\"drop.Lock\"".to_string();
        if !self.helpers.contains_key(&name) {
            self.helpers.insert(
                name.clone(),
                format!(
                    "define internal void {name}(ptr %p) {{\nentry:\n  %h = load ptr, ptr %p\n  %gone = icmp eq ptr %h, null\n  br i1 %gone, label %done, label %live\nlive:\n  call void @rain_lock_free(ptr %h)\n  store ptr null, ptr %p\n  br label %done\ndone:\n  ret void\n}}\n\n"
                ),
            );
        }
        name
    }

    /// Drops a string: `void(ptr)`. Inline, so a literal or a moved-out
    /// string (no buffer of its own) costs no call into the runtime, and
    /// LLVM can drop the check where it knows the string.
    fn str_helper(&mut self) -> String {
        let name = "@\"drop.String\"".to_string();
        if !self.helpers.contains_key(&name) {
            self.helpers.insert(
                name.clone(),
                format!(
                    "define internal void {name}(ptr %p) alwaysinline {{\nentry:\n  %cp = getelementptr inbounds {STR}, ptr %p, i32 0, i32 2\n  %cap = load i64, ptr %cp\n  %own = icmp sgt i64 %cap, 0\n  br i1 %own, label %live, label %done\nlive:\n  call void @rain_str_drop(ptr %p)\n  ret void\ndone:\n  store {STR} zeroinitializer, ptr %p\n  ret void\n}}\n\n"
                ),
            );
        }
        name
    }

    /// Whether two strings hold the same bytes: `i1(ptr, ptr)`. Inline,
    /// with C's `memcmp`, which LLVM expands for a literal's known length.
    fn str_eq_helper(&mut self) -> String {
        let name = "@\"str.eq\"".to_string();
        if !self.helpers.contains_key(&name) {
            // `size_t` is the pointer's size (32 bits on WASM).
            let (size, len) = if self.ptr == 4 {
                ("i32", "  %n = trunc i64 %la to i32\n")
            } else {
                ("i64", "  %n = add i64 %la, 0\n")
            };
            self.decls
                .entry("c memcmp".into())
                .or_insert_with(|| format!("declare i32 @\"memcmp\"(ptr, ptr, {size})"));
            self.helpers.insert(
                name.clone(),
                format!(
                    "define internal i1 {name}(ptr %a, ptr %b) alwaysinline {{\nentry:\n  %lap = getelementptr inbounds {STR}, ptr %a, i32 0, i32 1\n  %la = load i64, ptr %lap\n  %lbp = getelementptr inbounds {STR}, ptr %b, i32 0, i32 1\n  %lb = load i64, ptr %lbp\n  %same = icmp eq i64 %la, %lb\n  br i1 %same, label %len, label %no\nlen:\n  %empty = icmp eq i64 %la, 0\n  br i1 %empty, label %yes, label %cmp\ncmp:\n  %pa = load ptr, ptr %a\n  %pb = load ptr, ptr %b\n{len}  %c = call i32 @\"memcmp\"(ptr %pa, ptr %pb, {size} %n)\n  %eq = icmp eq i32 %c, 0\n  ret i1 %eq\nyes:\n  ret i1 true\nno:\n  ret i1 false\n}}\n\n"
                ),
            );
        }
        name
    }

    /// `String#byte_raw`: the byte at an index, or -1 outside the string:
    /// `i64(ptr, i64)`, inline (parsers call it per byte).
    fn str_byte_helper(&mut self) -> String {
        let name = "@\"str.byte\"".to_string();
        if !self.helpers.contains_key(&name) {
            self.helpers.insert(
                name.clone(),
                format!(
                    "define internal i64 {name}(ptr %s, i64 %i) alwaysinline {{\nentry:\n  %lp = getelementptr inbounds {STR}, ptr %s, i32 0, i32 1\n  %len = load i64, ptr %lp\n  %in = icmp ult i64 %i, %len\n  br i1 %in, label %get, label %out\nget:\n  %p = load ptr, ptr %s\n  %bp = getelementptr inbounds i8, ptr %p, i64 %i\n  %b = load i8, ptr %bp\n  %v = zext i8 %b to i64\n  ret i64 %v\nout:\n  ret i64 -1\n}}\n\n"
                ),
            );
        }
        name
    }

    /// The drop helper for a type: `void(ptr)`.
    fn drop_helper(&mut self, ty: &Ty) -> String {
        if let Ty::Arena = ty {
            return self.arena_helper();
        }
        if let Ty::Lock = ty {
            return self.lock_helper();
        }
        if let Ty::Fiber(_) = ty {
            return self.fiber_helper(ty);
        }
        if let Ty::Shared(_) | Ty::Weak(_) | Ty::Guard = ty {
            return self.shared_helper(ty);
        }
        if let Ty::Dyn(_) = ty {
            return self.dyn_helper(false);
        }
        if let Ty::Union(_) = ty {
            return self.union_helper("drop", ty, false);
        }
        if let Ty::Array(_) = ty {
            return self.array_helper("drop", ty, false);
        }
        if let Ty::StaticArray(..) = ty {
            return self.static_array_helper("drop", ty, false);
        }
        let Ty::Struct(s) = ty else {
            return self.str_helper();
        };
        let def = &self.p.structs[*s as usize];
        let name = format!("@\"drop.{}\"", def.name);
        if self.helpers.contains_key(&name) {
            return name;
        }
        if def.heap {
            return self.class_helper(*s, &name, false);
        }
        self.helpers.insert(name.clone(), String::new());
        let lty = self.ty(ty);
        let mut b = String::new();
        let _ = writeln!(b, "define internal void {name}(ptr %p) {{\nentry:");
        if let Some(fin) = def.finalize {
            self.use_fn(fin);
            let fin_sym = self.p.funcs[fin.0 as usize].symbol.clone();
            let flag = def.fields.len();
            let _ = writeln!(
                b,
                "  %fp = getelementptr inbounds {lty}, ptr %p, i32 0, i32 {flag}
  %alive = load i8, ptr %fp
  %dead = icmp eq i8 %alive, 0
  br i1 %dead, label %done, label %live
live:
{}",
                finalize_call(&fin_sym)
            );
        }
        let fields = def.fields.clone();
        for (i, (_, fty)) in fields.iter().enumerate() {
            if self.p.needs_drop(fty) {
                let h = self.drop_helper(fty);
                let _ = writeln!(
                    b,
                    "  %f{i} = getelementptr inbounds {lty}, ptr %p, i32 0, i32 {i}\n  call void {h}(ptr %f{i})"
                );
            }
        }
        let _ = writeln!(b, "  {}", self.zero_line(ty, "%p"));
        if def.finalize.is_some() {
            let _ = writeln!(b, "  br label %done\ndone:");
        }
        let _ = writeln!(b, "  ret void\n}}\n");
        self.helpers.insert(name.clone(), b);
        name
    }

    /// Drops (or with `free_only`, frees without `finalize`) a class value:
    /// nothing if it was moved out (null); otherwise its `finalize`, its
    /// fields, then its object, leaving the place null.
    fn class_helper(&mut self, s: u32, name: &str, free_only: bool) -> String {
        self.helpers.insert(name.to_string(), String::new());
        let def = self.p.structs[s as usize].clone();
        let body = self.body_ty(s);
        let size = self.body_size_align(s).0;
        // The helper callers see only checks for an object, inlined, so
        // LLVM drops the calls for places it knows are empty (moved out of,
        // or never set); the work is out of line, where recursive types
        // (trees, lists) recurse.
        let work = format!("{}.live\"", name.trim_end_matches('"'));
        let mut b = format!(
            "define internal void {name}(ptr %p) alwaysinline {{
entry:
  %obj = load ptr, ptr %p
  %gone = icmp eq ptr %obj, null
  br i1 %gone, label %done, label %live
live:
  call void {work}(ptr %p)
  ret void
done:
  ret void
}}

define internal void {work}(ptr %p) {{
entry:
  %obj = load ptr, ptr %p
  %gone = icmp eq ptr %obj, null
  br i1 %gone, label %done, label %live
live:
"
        );
        if let Some(fin) = def.finalize.filter(|_| !free_only) {
            self.use_fn(fin);
            let fin_sym = self.p.funcs[fin.0 as usize].symbol.clone();
            let _ = writeln!(b, "{}", finalize_call(&fin_sym));
        }
        for (i, (_, fty)) in def.fields.iter().enumerate() {
            if self.p.needs_drop(fty) {
                let h = if free_only {
                    self.free_helper(fty)
                } else {
                    self.drop_helper(fty)
                };
                let _ = writeln!(
                    b,
                    "  %f{i} = getelementptr inbounds {body}, ptr %obj, i32 0, i32 {i}\n  call void {h}(ptr %f{i})"
                );
            }
        }
        let _ = writeln!(
            b,
            "  call void @rain_box_free(ptr %obj, i64 {size})\n  store ptr null, ptr %p\n  br label %done\ndone:\n  ret void\n}}\n"
        );
        self.helpers.insert(name.to_string(), b);
        name.to_string()
    }

    /// A function that frees the memory a constant's value owns, without
    /// running `finalize` (see `rain_at_exit` in the runtime).
    fn free_global(&mut self, sym: &str, ty: &Ty) -> String {
        let name = format!("@\"{sym}.free\"");
        if !self.helpers.contains_key(&name) {
            let h = self.free_helper(ty);
            let def = format!(
                "define internal void {name}() {{\nentry:\n  call void {h}(ptr @\"{sym}.value\")\n  ret void\n}}\n\n"
            );
            self.helpers.insert(name.clone(), def);
        }
        name
    }

    /// Frees what a value owns without running `finalize`: `void(ptr)`.
    fn free_helper(&mut self, ty: &Ty) -> String {
        if let Ty::Arena = ty {
            return self.arena_helper();
        }
        if let Ty::Lock = ty {
            return self.lock_helper();
        }
        if let Ty::Fiber(_) = ty {
            return self.fiber_helper(ty);
        }
        if let Ty::Shared(_) | Ty::Weak(_) | Ty::Guard = ty {
            return self.shared_helper(ty);
        }
        if let Ty::Dyn(_) = ty {
            return self.dyn_helper(true);
        }
        if let Ty::Union(_) = ty {
            return self.union_helper("free", ty, true);
        }
        if let Ty::Array(_) = ty {
            return self.array_helper("free", ty, true);
        }
        if let Ty::StaticArray(..) = ty {
            return self.static_array_helper("free", ty, true);
        }
        let Ty::Struct(s) = ty else {
            return self.str_helper();
        };
        let def = self.p.structs[*s as usize].clone();
        let name = format!("@\"free.{}\"", def.name);
        if self.helpers.contains_key(&name) {
            return name;
        }
        if def.heap {
            return self.class_helper(*s, &name, true);
        }
        self.helpers.insert(name.clone(), String::new());
        let lty = self.ty(ty);
        let mut b = format!("define internal void {name}(ptr %p) {{\nentry:\n");
        for (i, (_, fty)) in def.fields.iter().enumerate() {
            if self.p.needs_drop(fty) {
                let h = self.free_helper(fty);
                let _ = writeln!(
                    b,
                    "  %f{i} = getelementptr inbounds {lty}, ptr %p, i32 0, i32 {i}\n  call void {h}(ptr %f{i})"
                );
            }
        }
        let _ = writeln!(b, "  ret void\n}}\n");
        self.helpers.insert(name.clone(), b);
        name
    }

    /// For `rain dev --api` ([`Unit::inspect`]): the function's frame table
    /// (its id, then each named local's address, `crate::inspect_locals`,
    /// then the address of one byte per named local, set once it's been
    /// assigned: [`FnGen::mark_assigned`]), put in its call stack's second
    /// half, and a safe point; then the branch to the first block.
    fn frame_table(&mut self, id: FnId, g: &FnGen, f: &Function) -> String {
        let locals = crate::inspect_locals(f);
        let n = locals.len() + 2;
        let k_all = locals.len().max(1);
        let mut out = format!(
            "  %dev.frame = alloca [{n} x ptr]\n  store ptr inttoptr (i64 {} to ptr), ptr %dev.frame\n  %dev.set = alloca [{k_all} x i8]\n  store [{k_all} x i8] zeroinitializer, ptr %dev.set\n",
            id.0
        );
        for (k, &i) in locals.iter().enumerate() {
            let at = if g.by_pointer(Local(i as u32)) {
                format!("%a{i}")
            } else if let Some(gl) = g.global_locals.get(&(i as u32)) {
                gl.clone()
            } else {
                format!("%l{i}")
            };
            let _ = write!(
                out,
                "  %dev.f{k} = getelementptr inbounds [{n} x ptr], ptr %dev.frame, i64 0, i64 {}\n  store ptr {at}, ptr %dev.f{k}\n  %dev.a{k} = getelementptr inbounds [{k_all} x i8], ptr %dev.set, i64 0, i64 {k}\n",
                k + 1
            );
            // Parameters come assigned.
            if i < f.params {
                let _ = writeln!(out, "  store i8 1, ptr %dev.a{k}");
            }
        }
        let _ = write!(
            out,
            "  %dev.fs = getelementptr inbounds [{n} x ptr], ptr %dev.frame, i64 0, i64 {}\n  store ptr %dev.set, ptr %dev.fs\n",
            n - 1
        );
        // An eval's `rain_dev_see(value)` shows `rain dev` the value.
        if f.name.starts_with("rain_dev_see") && f.params >= 1 {
            let at = if g.by_pointer(Local(0)) { "%a0" } else { "%l0" };
            let _ = writeln!(out, "  call void @rain_dev_seen(ptr {at})");
        }
        let site = self.site(f, f.span, None, None);
        let _ = write!(
            out,
            "  %dev.ti = add i64 %depth, {}\n  %dev.t = getelementptr inbounds ptr, ptr %stack, i64 %dev.ti\n  store ptr %dev.frame, ptr %dev.t\n  %dev.p = load atomic i8, ptr @rain_dev_pause monotonic, align 1\n  %dev.s = icmp ne i8 %dev.p, 0\n  br i1 %dev.s, label %dev.park, label %bb0\ndev.park:\n  store ptr {site}, ptr %slot\n  call void @rain_dev_park(i64 %depth1, ptr %stack)\n  br label %bb0\n",
            crate::FRAME_TABLES
        );
        out
    }

    /// A dev build's `@sym`: calls whatever `@"sym.slot"` points at (a
    /// plain call: `musttail` fails at -O0 for some signatures),
    /// first `@body`. With `define_slot` false the slot is another unit's.
    /// `params` are the definition's (`i64 %depth`, ...).
    fn trampoline(
        &mut self,
        sym: &str,
        body: &str,
        ret: &str,
        params: &[String],
        define_slot: bool,
    ) {
        let slot = if define_slot {
            format!("@\"{sym}.slot\" = global ptr @\"{body}\"\n")
        } else {
            format!("@\"{sym}.slot\" = external global ptr\n")
        };
        let args: Vec<&str> = params.iter().map(String::as_str).collect();
        let _ = write!(
            self.body,
            "{slot}define {ret} @\"{sym}\"({}) {{\nentry:\n  %f = load atomic ptr, ptr @\"{sym}.slot\" monotonic, align 8\n{}\n}}\n\n",
            params.join(", "),
            if ret == "void" {
                format!("  tail call void %f({})\n  ret void", args.join(", "))
            } else {
                format!(
                    "  %r = tail call {ret} %f({})\n  ret {ret} %r",
                    args.join(", ")
                )
            }
        );
    }

    fn function(&mut self, id: FnId) {
        let f = &self.p.funcs[id.0 as usize];
        let global_locals = self.global_locals(f);
        let mut g = FnGen {
            f,
            abi: self.abi(f),
            out: String::new(),
            allocas: String::new(),
            n: 0,
            reachable: reachable(f),
            site: None,
            catches: false,
            cold: String::new(),
            fails: Vec::new(),
            marks: false,
            pos: (0, 0),
            unwinds: Vec::new(),
            global_locals,
            proof: if crate::keep_checks() {
                None
            } else {
                proven::find(self.p, f)
            },
        };
        // A panic unwinding through a function that owns something drops
        // it on the way (SPEC §7): every call that may unwind becomes an
        // `invoke` whose landing pad does that.
        let cleanup = self.unwind && needs_cleanup(self.p, f);
        g.marks = cleanup;
        g.body(self);
        g.fail_blocks();
        if cleanup {
            g.landing_pad(self);
        }
        let begins_scopes = f.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|(s, _)| matches!(s, Statement::ScopeEnter(..)))
        });
        let enters_arenas = f.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|(s, _)| matches!(s, Statement::ArenaEnter(..)))
        });
        let (ret, params) = self.signature(f);
        // The call depth comes in as a hidden first argument: keeping it in
        // a register instead of a global is most of a call's cost.
        let params: Vec<String> = ["i64 %depth".to_string(), "ptr %stack".to_string()]
            .into_iter()
            .chain(params.iter().enumerate().map(|(i, t)| match g.abi.get(i) {
                Some(a) => format!("{t}{} %a{i}", self.param_attrs(f, i, *a)),
                // Where a big result goes (`ret_out`).
                None => format!("{t} %out"),
            }))
            .collect();
        let mut def = String::new();
        // In a dev build `@f` is a trampoline through `@"f.slot"`, which a
        // patch can point at a new body; the body is `@"f.body"`.
        let name = if let Some(p) = self.patch.filter(|p| p.replaces.contains_key(&id.0)) {
            let body = format!("{}.dev{}", f.symbol, p.number);
            self.patch_inits.push((body.clone(), f.symbol.clone()));
            body
        } else if self.dev {
            self.trampoline(
                &f.symbol,
                &format!("{}.body", f.symbol),
                &ret,
                &params,
                true,
            );
            format!("{}.body", f.symbol)
        } else {
            f.symbol.clone()
        };
        let _ = writeln!(
            def,
            "define {}{ret} @\"{}\"({}){} {{\nentry:",
            self.linkage,
            name,
            params.join(", "),
            if cleanup || g.catches {
                " personality ptr @rain_personality"
            } else {
                ""
            }
        );
        def.push_str(&g.allocas);
        let entry = if self.inspect {
            self.frame_table(id, &g, f)
        } else {
            "  br label %bb0\n".to_string()
        };
        let _ = write!(
            def,
            "{}  %depth1 = add i64 %depth, 1
  %slot = getelementptr inbounds ptr, ptr %stack, i64 %depth
  %toodeep = icmp sge i64 %depth1, {MAX_DEPTH}
{entry}",
            // A function that picks allocators records the arena state it
            // was called with, and so does one whose landing pad leaves its
            // arena blocks; one whose landing pad ends its scopes records
            // the innermost scope it began in.
            if f.blocks.iter().any(|b| b
                .stmts
                .iter()
                .any(|(s, _)| matches!(s, Statement::AllocAt(_))))
                || (cleanup && enters_arenas)
            {
                "  %arena_top = call i64 @rain_arena_top()\n  %alloc_level = call i64 @rain_alloc_level()\n"
            } else {
                ""
            }
            .to_string()
                + if cleanup && begins_scopes {
                    "  %scope_mark = call ptr @rain_scope_mark()\n"
                } else {
                    ""
                }
        );
        def.push_str(&g.out);
        def.push_str("}\n\n");
        self.body.push_str(&def);
    }
}

/// Whether a value of this type is memory that only Rain code writes, and
/// only through a `mut` borrow or ownership: none of its bytes (its own,
/// not what its pointers reach) is changed through a read-only borrow or
/// by the runtime on another fiber's behalf. See `Module::param_attrs`.
fn plain_memory(p: &Program, ty: &Ty, seen: &mut Vec<u32>) -> bool {
    match ty {
        Ty::Prim(_) | Ty::Array(_) | Ty::Dyn(_) | Ty::Ptr(_) => true,
        // A class's value is a pointer to its object.
        Ty::Struct(s) if p.structs[*s as usize].heap => true,
        Ty::Struct(s) => {
            if seen.contains(s) {
                return true;
            }
            seen.push(*s);
            p.structs[*s as usize]
                .fields
                .iter()
                .all(|(_, t)| plain_memory(p, t, seen))
        }
        Ty::Union(ms) => ms.iter().all(|m| plain_memory(p, m, seen)),
        Ty::StaticArray(e, _) => plain_memory(p, e, seen),
        Ty::Atomic(_)
        | Ty::Lock
        | Ty::Shared(_)
        | Ty::Weak(_)
        | Ty::Guard
        | Ty::Arena
        | Ty::Scope
        | Ty::Fiber(_)
        | Ty::Param(_) => false,
    }
}

/// Whether dropping a value of this type may run a `finalize` method.
fn may_finalize(p: &Program, ty: &Ty, seen: &mut Vec<u32>) -> bool {
    match ty {
        Ty::Struct(s) => {
            if seen.contains(s) {
                return false;
            }
            seen.push(*s);
            let def = &p.structs[*s as usize];
            def.finalize.is_some() || def.fields.iter().any(|(_, t)| may_finalize(p, t, seen))
        }
        Ty::Union(ms) => ms.iter().any(|m| may_finalize(p, m, seen)),
        Ty::Array(e) | Ty::StaticArray(e, _) => may_finalize(p, e, seen),
        // A box may hold any type.
        Ty::Dyn(_) => true,
        Ty::Shared(t) => may_finalize(p, t, seen),
        Ty::Weak(_) | Ty::Guard | Ty::Atomic(_) | Ty::Arena | Ty::Scope | Ty::Lock | Ty::Ptr(_) => {
            false
        }
        // Dropping a handle may drop the fiber's value.
        Ty::Fiber(t) => may_finalize(p, t, seen),
        Ty::Prim(_) | Ty::Param(_) => false,
    }
}

/// The locals a landing pad drops: those the function owns (as its exit
/// drops them, `lower.rs`) whose type needs dropping.
fn owned_drops(p: &Program, f: &Function) -> Vec<usize> {
    f.locals
        .iter()
        .enumerate()
        .filter(|(_, l)| {
            matches!(
                l.kind,
                LocalKind::Var
                    | LocalKind::Temp
                    | LocalKind::Param(ParamKind::Own)
                    | LocalKind::SelfParam(ParamKind::Own)
            ) && p.needs_drop(&l.ty)
        })
        .map(|(i, _)| i)
        .collect()
}

/// Whether a panic unwinding through the function has something to do
/// there: values to drop, scopes to end or arena blocks to leave.
fn needs_cleanup(p: &Program, f: &Function) -> bool {
    !owned_drops(p, f).is_empty()
        || f.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|(s, _)| matches!(s, Statement::ScopeEnter(..) | Statement::ArenaEnter(..)))
        })
}

/// For each local: whether it may hold a value to drop at any of the
/// statements `at` (block, index; a block's length for its terminator),
/// those where the function may unwind. A landing pad drops only those:
/// the others are zero there (never assigned, dropped or moved out, which
/// zeroes them), and dropping a zero value does nothing. A forward
/// "maybe assigned" analysis over the MIR: a statement's writes count from
/// its start (a value may be half made when it unwinds), and a `mut`
/// borrow counts as a write; only dropping or moving the whole local
/// clears it, after the statement.
fn live_at(p: &Program, f: &Function, at: &[(usize, usize)]) -> Vec<bool> {
    let n = f.locals.len();
    let words = n.div_ceil(64);
    let mut all = vec![0u64; words];
    for here in live_sets(p, f, at) {
        for (x, y) in all.iter_mut().zip(&here) {
            *x |= *y;
        }
    }
    (0..n).map(|l| all[l / 64] >> (l % 64) & 1 == 1).collect()
}

/// [`live_at`] for each of the statements `at` (sorted) on its own: the
/// locals that may hold a value to drop there, as bits (local `l` is bit
/// `l % 64` of word `l / 64`).
fn live_sets(p: &Program, f: &Function, at: &[(usize, usize)]) -> Vec<Vec<u64>> {
    let n = f.locals.len();
    if at.is_empty() {
        return Vec::new();
    }
    let words = n.div_ceil(64);
    let tracked: Vec<bool> = f.locals.iter().map(|l| p.needs_drop(&l.ty)).collect();
    // Each statement's writes and clears, worked out once.
    let effects: Vec<Vec<(Vec<usize>, Vec<usize>)>> = f
        .blocks
        .iter()
        .map(|b| {
            b.stmts
                .iter()
                .map(|(s, _)| {
                    let mut assigned = Vec::new();
                    let mut cleared = Vec::new();
                    match s {
                        Statement::Assign(pl, _) | Statement::ScopeEnter(pl, _, _) => {
                            assigned.push(pl.local.0 as usize)
                        }
                        Statement::ScopeLeave { status, failed, .. } => {
                            assigned.push(status.local.0 as usize);
                            assigned.extend(failed.iter().flatten().map(|p| p.local.0 as usize));
                        }
                        Statement::Drop(pl, _, _) if pl.fields.is_empty() => {
                            cleared.push(pl.local.0 as usize)
                        }
                        _ => {}
                    }
                    for o in s.operands() {
                        match o {
                            Operand::RefMut(pl) => assigned.push(pl.local.0 as usize),
                            Operand::Move(pl, _) if pl.fields.is_empty() => {
                                cleared.push(pl.local.0 as usize)
                            }
                            _ => {}
                        }
                    }
                    assigned.retain(|&l| tracked[l]);
                    (assigned, cleared)
                })
                .collect()
        })
        .collect();
    let set = |bits: &mut [u64], l: usize, on: bool| {
        if on {
            bits[l / 64] |= 1 << (l % 64);
        } else {
            bits[l / 64] &= !(1 << (l % 64));
        }
    };
    let apply = |bits: &mut [u64], (assigned, cleared): &(Vec<usize>, Vec<usize>)| {
        for &l in assigned {
            set(bits, l, true);
        }
        for &l in cleared {
            set(bits, l, false);
        }
    };
    // What may hold a value at each block's start: the parameters, which
    // the caller passed in, at the entry.
    let mut entry: Vec<Option<Vec<u64>>> = vec![None; f.blocks.len()];
    let mut first = vec![0u64; words];
    for (i, &t) in tracked.iter().enumerate().take(f.params) {
        set(&mut first, i, t);
    }
    entry[0] = Some(first);
    let mut queued = vec![false; f.blocks.len()];
    let mut work = vec![0usize];
    queued[0] = true;
    while let Some(b) = work.pop() {
        queued[b] = false;
        let mut bits = entry[b].clone().expect("a visited block");
        for e in &effects[b] {
            apply(&mut bits, e);
        }
        let succs = match &f.blocks[b].term {
            Terminator::Goto(t) => [Some(t.0 as usize), None],
            Terminator::If(_, a, c) => [Some(a.0 as usize), Some(c.0 as usize)],
            Terminator::Return(_) | Terminator::Unreachable => [None, None],
        };
        for t in succs.into_iter().flatten() {
            let changed = match &mut entry[t] {
                Some(e) => {
                    let mut changed = false;
                    for (x, y) in e.iter_mut().zip(&bits) {
                        changed |= *y & !*x != 0;
                        *x |= *y;
                    }
                    changed
                }
                e @ None => {
                    *e = Some(bits.clone());
                    true
                }
            };
            if changed && !queued[t] {
                queued[t] = true;
                work.push(t);
            }
        }
    }
    // `at` is sorted: each block is walked once.
    let mut sets = Vec::with_capacity(at.len());
    let mut k = 0;
    while k < at.len() {
        let b = at[k].0;
        let Some(mut bits) = entry[b].clone() else {
            while k < at.len() && at[k].0 == b {
                sets.push(vec![0u64; words]);
                k += 1;
            }
            continue;
        };
        let mut i = 0;
        while k < at.len() && at[k].0 == b {
            let stop = at[k].1;
            while i < stop.min(effects[b].len()) {
                apply(&mut bits, &effects[b][i]);
                i += 1;
            }
            // Its own writes count from its start.
            let mut here = bits.clone();
            if let Some((assigned, _)) = effects[b].get(stop) {
                for &l in assigned {
                    set(&mut here, l, true);
                }
            }
            sets.push(here);
            k += 1;
        }
    }
    sets
}

/// Blocks reachable from the entry.
fn reachable(f: &Function) -> Vec<bool> {
    let mut seen = vec![false; f.blocks.len()];
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        if seen[b] {
            continue;
        }
        seen[b] = true;
        match &f.blocks[b].term {
            Terminator::Goto(t) => work.push(t.0 as usize),
            Terminator::If(_, a, c) => {
                work.push(a.0 as usize);
                work.push(c.0 as usize);
            }
            Terminator::Return(_) | Terminator::Unreachable => {}
        }
    }
    seen
}

/// One function being generated.
struct FnGen<'f> {
    f: &'f Function,
    abi: Vec<Abi>,
    /// Instructions after the entry block.
    out: String,
    /// `alloca`s (and parameter stores), placed in the entry block.
    allocas: String,
    /// Counter for value and label names.
    n: u32,
    reachable: Vec<bool>,
    /// The site of the statement being generated. It's written to the
    /// frame's stack slot only where it can matter: before a call (the
    /// caller's line in a stack trace) and in a panic's cold path. Stores
    /// in loops would stop LLVM from optimizing them.
    site: Option<String>,
    /// It has a `call_catching`, whose `invoke` needs the personality.
    catches: bool,
    /// The cold block [`Self::fail_branch`] started last.
    cold: String,
    /// Whether the function gets a landing pad: the body then marks where
    /// each MIR statement's code starts (`; @pos B I` lines, which
    /// [`Self::landing_pad`] takes out), so it can tell which statements
    /// may unwind.
    marks: bool,
    /// The MIR statement being generated: (block, index; the block's
    /// length for its terminator).
    pos: (usize, usize),
    /// The statements that may unwind: a call that may unwind, or a check
    /// that may panic.
    unwinds: Vec<(usize, usize)>,
    /// The checks the MIR proves can't fail, per block and statement
    /// ([`proven::find`]).
    proof: Option<Vec<Vec<u8>>>,
    /// Lent locals that only ever read one constant holding a big inline
    /// array (`Module::big`): they are the constant's global itself, so
    /// `K[i]` reads one element rather than copying the whole array first.
    /// A lent constant is never changed, moved or dropped (SPEC §1.9).
    global_locals: BTreeMap<u32, String>,
    /// In a function with a landing pad, its panic paths, merged: one
    /// block per runtime function that each check's cold block branches to
    /// ([`Self::fail_blocks`]).
    fails: Vec<FailGroup>,
}

/// The returns of a function and their drops ([`FnGen::exit_plan`]).
struct ExitPlan {
    /// Each returning block that ends with drops, by index.
    blocks: BTreeMap<usize, ExitBlock>,
    /// The shared drops: each drops one local, then goes on.
    nodes: Vec<ExitNode>,
    /// How many returns jump to them.
    count: usize,
    /// Whether the returns share their drops (two or more drop something);
    /// otherwise each drops its own `kept` in place.
    shared: bool,
    /// Whether a shared drop may run `finalize`, whose panic reports the
    /// return it came from, at a node returns at different places come
    /// through: each return then records its number.
    indexed: bool,
}

impl ExitNode {
    /// Whether the returns through here drop it at different places.
    fn many_sites(&self) -> bool {
        self.sites.iter().any(|s| s.1 != self.sites[0].1)
    }
}

/// A returning block of an [`ExitPlan`].
struct ExitBlock {
    /// Its drops start at this statement.
    tail: usize,
    /// Those that may have something to drop.
    kept: Vec<usize>,
    /// Its first shared drop, if the drops are shared and it has any.
    entry: Option<usize>,
    /// Its number among the returns that jump to shared drops.
    index: usize,
}

/// One shared drop of an [`ExitPlan`].
struct ExitNode {
    local: Local,
    ty: Ty,
    /// The next drop, or `None` for the return.
    next: Option<usize>,
    /// The returns that come through here, and the span of each one's
    /// drop of this local.
    sites: Vec<(usize, Span)>,
}

/// The cold blocks that panic through one `rain_fail_*` function: the
/// block that calls it takes the site and the values as phis.
struct FailGroup {
    callee: String,
    /// The arguments' types (after the depth).
    tys: Vec<String>,
    /// Each cold block: its label and its arguments.
    from: Vec<(String, Vec<String>)>,
}

impl FnGen<'_> {
    fn fresh(&mut self) -> String {
        self.n += 1;
        format!("%v{}", self.n)
    }

    fn label(&mut self, base: &str) -> String {
        self.n += 1;
        format!("{base}{}", self.n)
    }

    /// Turns each call in the body that may unwind into an `invoke` whose
    /// landing pad (`lpad`) ends the scopes the function began, drops what
    /// it owns (a `borrow_mut` guard poisons its value), leaves its arena
    /// blocks, then its explicit `Arena`s go, and the panic goes on.
    fn landing_pad(&mut self, m: &mut Module) {
        let body = std::mem::take(&mut self.out);
        let mut out = String::with_capacity(body.len() + body.len() / 2);
        let mut pos = None;
        let mut unwinds = std::mem::take(&mut self.unwinds);
        for line in body.lines() {
            if let Some(p) = line.strip_prefix("; @pos ") {
                pos = p
                    .split_once(' ')
                    .map(|(b, i)| (b.parse().expect("a block"), i.parse().expect("a statement")));
                continue;
            }
            let t = line.trim_start();
            let (lhs, rest) = if let Some(r) = t.strip_prefix("call ") {
                ("", r)
            } else if let Some(i) = t.find(" = call ") {
                (&t[..i + 3], &t[i + 8..])
            } else {
                out.push_str(line);
                out.push('\n');
                continue;
            };
            if callee_of(rest).is_some_and(|c| call_nounwind(m, c)) {
                out.push_str(line);
                out.push('\n');
                continue;
            }
            if let Some(p) = pos {
                unwinds.push(p);
            }
            self.n += 1;
            let k = self.n;
            let _ = writeln!(
                out,
                "  {lhs}invoke {rest} to label %uw{k} unwind label %lpad\nuw{k}:"
            );
        }
        let f = self.f;
        unwinds.sort_unstable();
        unwinds.dedup();
        let live = live_at(m.p, f, &unwinds);
        out.push_str("lpad:\n  %lp = landingpad { ptr, i32 } cleanup\n");
        if f.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|(s, _)| matches!(s, Statement::ScopeEnter(..)))
        }) {
            out.push_str("  call void @rain_scope_unwind(ptr %scope_mark)\n");
        }
        // Drops that run `finalize` read the depth (as a panic report does).
        out.push_str("  store i64 %depth1, ptr @rain_depth\n");
        let owned = owned_drops(m.p, f);
        for &i in owned.iter().rev() {
            match &f.locals[i].ty {
                Ty::Arena => {}
                // Zero wherever the function may unwind: nothing to drop.
                _ if !live[i] => {}
                Ty::Guard => {
                    let _ = writeln!(
                        out,
                        "  %lpg{i} = load ptr, ptr %l{i}\n  call void @rain_unborrow_unwind(ptr %lpg{i})\n  store ptr null, ptr %l{i}"
                    );
                }
                // A big value, or a parameter the caller passed a copy of
                // (`Abi::Owned`): dropped where it is.
                ty if m.big(ty) || self.by_pointer(Local(i as u32)) => {
                    let h = m.drop_helper(ty);
                    let at = if self.by_pointer(Local(i as u32)) {
                        format!("%a{i}")
                    } else {
                        format!("%l{i}")
                    };
                    let _ = writeln!(out, "  call void {h}(ptr {at}) noinline cold");
                }
                ty => {
                    // The value is copied to a slot of the landing pad's
                    // own, which the drop gets: the local's address goes
                    // nowhere, so LLVM still keeps it in registers. And
                    // landing pads are cold: the drop stays a call, not a
                    // copy of the drop's code. Measured 2026-11-04 on the
                    // HTTP server: passing the local itself
                    // cost 1.2% of requests per second, and inlining the
                    // drops 2%; this, 0.4% (within noise), for 3% more code
                    // than the first.
                    let h = m.drop_helper(ty);
                    let lty = m.ty(ty);
                    let _ = writeln!(self.allocas, "  %lpt{i} = alloca {lty}");
                    let _ = writeln!(
                        out,
                        "  %lpv{i} = load {lty}, ptr %l{i}\n  store {lty} %lpv{i}, ptr %lpt{i}\n  call void {h}(ptr %lpt{i}) noinline cold"
                    );
                }
            }
        }
        if f.blocks.iter().any(|b| {
            b.stmts
                .iter()
                .any(|(s, _)| matches!(s, Statement::ArenaEnter(..)))
        }) {
            out.push_str("  call void @rain_arena_unwind(i64 %arena_top, i64 %alloc_level)\n");
        }
        for &i in owned.iter().rev() {
            if f.locals[i].ty == Ty::Arena {
                let h = m.drop_helper(&Ty::Arena);
                let _ = writeln!(out, "  call void {h}(ptr %l{i})");
            }
        }
        out.push_str("  resume { ptr, i32 } %lp\n");
        self.out = out;
    }

    fn line(&mut self, s: impl AsRef<str>) {
        self.out.push_str("  ");
        self.out.push_str(s.as_ref());
        self.out.push('\n');
    }

    fn start_block(&mut self, label: &str) {
        let _ = writeln!(self.out, "{label}:");
    }

    /// Whether the statement being generated has a check of this kind
    /// ([`proven::FITS`] and the others) that can't fail, so is left out.
    fn proven(&self, check: u8) -> bool {
        let (b, i) = self.pos;
        self.proof
            .as_ref()
            .and_then(|p| p[b].get(i))
            .is_some_and(|f| f & check != 0)
    }

    /// Code for MIR statement `i` of block `b` (its terminator if `i` is
    /// the block's length) starts here.
    fn mark(&mut self, b: usize, i: usize) {
        self.pos = (b, i);
        if self.marks {
            let _ = writeln!(self.out, "; @pos {b} {i}");
        }
    }

    /// Whether a local is a parameter received by pointer.
    fn by_pointer(&self, l: Local) -> bool {
        (l.0 as usize) < self.f.params
            && matches!(self.abi[l.0 as usize], Abi::Pointer | Abi::Owned)
    }

    fn body(&mut self, m: &mut Module) {
        // Locals.
        for (i, l) in self.f.locals.iter().enumerate() {
            if self.by_pointer(Local(i as u32)) || self.global_locals.contains_key(&(i as u32)) {
                continue;
            }
            let ty = m.ty(&l.ty);
            let _ = writeln!(self.allocas, "  %l{i} = alloca {ty}");
            if i < self.f.params {
                let _ = writeln!(self.allocas, "  store {ty} %a{i}, ptr %l{i}");
            } else if m.p.needs_drop(&l.ty) || (m.inspect && l.name.is_some()) {
                // `rain dev --api` reads named locals at any time: one not
                // assigned yet shows its zero value, not old stack contents.
                let _ = writeln!(self.allocas, "  {}", m.zero_line(&l.ty, &format!("%l{i}")));
            }
        }
        // Dev builds keep loops as written: they're compiled at -O1, and
        // `rain dev --api` stops at loop ends.
        let sums = if m.dev || m.inspect || m.patch.is_some() {
            Vec::new()
        } else {
            sum_loop::find(m.p, self.f)
        };
        // A summing loop's fast path writes the index and the total but
        // not the body's other locals: keep every check there, rather
        // than reason about what the facts say after it.
        if !sums.is_empty() {
            self.proof = None;
        }
        let exits = self.exit_plan(m);
        for (b, block) in self.f.blocks.iter().enumerate() {
            if !self.reachable[b] {
                continue;
            }
            self.start_block(&format!("bb{b}"));
            self.mark(b, 0);
            if let Some(s) = sums.iter().find(|s| s.header == b) {
                self.sum_fast_path(m, s);
            }
            let exit = exits.blocks.get(&b);
            for (i, (s, span)) in block.stmts.iter().enumerate() {
                if let Some(x) = exit
                    && i >= x.tail
                    && (exits.shared || !x.kept.contains(&i))
                {
                    continue;
                }
                self.mark(b, i);
                self.statement(m, s, *span);
            }
            self.mark(b, block.stmts.len());
            // A loop's end is a safe point for `rain dev --api`.
            if m.inspect && jumps_back(&block.term, b) {
                self.safe_point(m, block.term_span);
            }
            match exit {
                Some(x) if exits.shared => self.exit_jump(m, &exits, x, &block.term),
                _ => self.terminator(m, &block.term),
            }
        }
        if exits.shared {
            self.exit_drops(m, &exits);
        }
    }

    /// Where the function returns, and what each return drops: the drops
    /// that end a returning block (lowering drops every owned local there,
    /// `lower.rs`'s `ret`), less those of locals that can't hold a value
    /// there ([`live_sets`]: never assigned, or already dropped or moved
    /// out, which zeroes them, so the drop would do nothing). When two or
    /// more returns drop something, they share their drops: each return
    /// jumps into one chain of drop blocks ([`Self::exit_drops`]), where
    /// returns whose drops end the same way share that end, as rustc's
    /// drop ladders do. Each return still runs exactly its own drops, in
    /// its own order; a function with many early returns (`try`, `in
    /// Error then return`) no longer repeats every drop at each of them.
    ///
    fn exit_plan(&self, m: &Module) -> ExitPlan {
        let f = self.f;
        let rty = m.ty(&f.ret);
        let mut at = Vec::new();
        for (b, block) in f.blocks.iter().enumerate() {
            if !self.reachable[b] {
                continue;
            }
            let Terminator::Return(op) = &block.term else {
                continue;
            };
            // A return of a `Never` value is `unreachable`.
            if m.ty(&self.operand_ty(m, op)) != rty {
                continue;
            }
            let mut tail = block.stmts.len();
            while tail > 0
                && matches!(
                    &block.stmts[tail - 1].0,
                    Statement::Drop(pl, _, DropReason::Exit)
                        if pl.fields.is_empty() && op.place().is_none_or(|r| r.local != pl.local)
                )
            {
                tail -= 1;
            }
            if tail < block.stmts.len() {
                at.push((b, tail));
            }
        }
        let live = live_sets(m.p, f, &at);
        let mut plan = ExitPlan {
            blocks: BTreeMap::new(),
            nodes: Vec::new(),
            count: 0,
            shared: false,
            indexed: false,
        };
        let mut seqs = Vec::new();
        for (&(b, tail), mut bits) in at.iter().zip(live) {
            let mut kept = Vec::new();
            for (i, (s, _)) in f.blocks[b].stmts.iter().enumerate().skip(tail) {
                let Statement::Drop(pl, ty, _) = s else {
                    unreachable!("an exit's drop")
                };
                let l = pl.local.0 as usize;
                if m.p.needs_drop(ty) && bits[l / 64] >> (l % 64) & 1 == 1 {
                    kept.push(i);
                    // Dropping it zeroes it.
                    bits[l / 64] &= !(1 << (l % 64));
                }
            }
            if !kept.is_empty() {
                seqs.push(b);
            }
            plan.blocks.insert(
                b,
                ExitBlock {
                    tail,
                    kept,
                    entry: None,
                    index: 0,
                },
            );
        }
        if seqs.len() < 2 {
            return plan;
        }
        plan.shared = true;
        // Nodes by (local, next node): the chains, shared from their ends.
        let mut by_key: BTreeMap<(u32, Option<usize>), usize> = BTreeMap::new();
        for b in seqs {
            let index = plan.count;
            plan.count += 1;
            let x = plan.blocks.get_mut(&b).expect("an exit");
            x.index = index;
            let mut next = None;
            for &i in x.kept.iter().rev() {
                let (Statement::Drop(pl, ty, _), span) = &f.blocks[b].stmts[i] else {
                    unreachable!("an exit's drop")
                };
                let key = (pl.local.0, next);
                let node = *by_key.entry(key).or_insert_with(|| {
                    plan.nodes.push(ExitNode {
                        local: pl.local,
                        ty: ty.clone(),
                        next,
                        sites: Vec::new(),
                    });
                    plan.nodes.len() - 1
                });
                plan.nodes[node].sites.push((index, *span));
                next = Some(node);
            }
            x.entry = next;
        }
        plan.indexed = plan
            .nodes
            .iter()
            .any(|n| n.many_sites() && may_finalize(m.p, &n.ty, &mut Vec::new()));
        plan
    }

    /// The end of a returning block whose drops are shared: the value
    /// goes where the return will take it from, then the block jumps to
    /// its first drop.
    fn exit_jump(&mut self, m: &mut Module, plan: &ExitPlan, x: &ExitBlock, term: &Terminator) {
        let Some(entry) = x.entry else {
            self.terminator(m, term);
            return;
        };
        let Terminator::Return(op) = term else {
            unreachable!("an exit returns")
        };
        if m.ret_out(self.f) {
            self.copy_into(m, op, "%out");
        } else {
            let rty = m.ty(&self.f.ret);
            let (_, v) = self.value(m, op);
            self.line(format!("store {rty} {v}, ptr %exit.ret"));
        }
        if plan.indexed {
            self.line(format!("store i32 {}, ptr %exit.index", x.index));
        }
        self.line(format!("br label %exit{entry}"));
    }

    /// The shared drops of [`Self::exit_plan`]: a block per node, which
    /// drops its local and goes on to the next node or the return. A
    /// `finalize` that panics there reports the return it came from (each
    /// drop's site, as the return's own drops had it): from a table by
    /// return when the node is shared by returns at different places.
    fn exit_drops(&mut self, m: &mut Module, plan: &ExitPlan) {
        if !m.ret_out(self.f) {
            let rty = m.ty(&self.f.ret);
            let _ = writeln!(self.allocas, "  %exit.ret = alloca {rty}");
        }
        if plan.indexed {
            let _ = writeln!(self.allocas, "  %exit.index = alloca i32");
        }
        for (k, node) in plan.nodes.iter().enumerate() {
            self.start_block(&format!("exit{k}"));
            let place = Place::local(node.local);
            let h = m.drop_helper(&node.ty);
            let a = self.addr(m, &place);
            if may_finalize(m.p, &node.ty, &mut Vec::new()) {
                let (label, secondary) = drop_labels(m.p, self.f, &place, DropReason::Exit);
                let site = if !node.many_sites() {
                    m.site(self.f, node.sites[0].1, Some(&label), secondary.as_ref())
                } else {
                    let mut table = vec!["null".to_string(); plan.count];
                    let mut made: Vec<(Span, String)> = Vec::new();
                    for &(e, span) in &node.sites {
                        let s = match made.iter().find(|(sp, _)| *sp == span) {
                            Some((_, s)) => s.clone(),
                            None => {
                                let s = m.site(self.f, span, Some(&label), secondary.as_ref());
                                made.push((span, s.clone()));
                                s
                            }
                        };
                        table[e] = s;
                    }
                    let name = m.exit_sites(&table);
                    let (e, p, s) = (self.fresh(), self.fresh(), self.fresh());
                    self.line(format!("{e} = load i32, ptr %exit.index"));
                    self.line(format!(
                        "{p} = getelementptr inbounds [{} x ptr], ptr {name}, i32 0, i32 {e}",
                        plan.count
                    ));
                    self.line(format!("{s} = load ptr, ptr {p}"));
                    s
                };
                self.line(format!("store ptr {site}, ptr %slot"));
                self.line("store i64 %depth1, ptr @rain_depth");
            }
            self.line(format!("call void {h}(ptr {a})"));
            match node.next {
                Some(n) => self.line(format!("br label %exit{n}")),
                None => self.line("br label %exit.return"),
            }
        }
        self.start_block("exit.return");
        if m.ret_out(self.f) {
            self.line("ret void");
        } else {
            let rty = m.ty(&self.f.ret);
            let v = self.fresh();
            self.line(format!("{v} = load {rty}, ptr %exit.ret"));
            self.line(format!("ret {rty} {v}"));
        }
    }

    // ----- places and operands -----

    fn place_ty(&self, m: &Module, p: &Place) -> Ty {
        m.p.place_ty(self.f, p)
    }

    /// The address of a place.
    fn addr(&mut self, m: &Module, p: &Place) -> String {
        let mut base = if self.by_pointer(p.local) {
            format!("%a{}", p.local.0)
        } else if let Some(g) = self.global_locals.get(&p.local.0) {
            g.clone()
        } else {
            format!("%l{}", p.local.0)
        };
        let mut ty = self.f.locals[p.local.0 as usize].ty.clone();
        let mut idx = p.indices.iter();
        for &i in &p.fields {
            if i == INDEX {
                // An array element: the buffer plus the index (checked);
                // a static array's is inside the value.
                let l = idx.next().expect("an index local per INDEX step");
                let ia = self.addr(m, &Place::local(*l));
                let iv = self.fresh();
                self.line(format!("{iv} = load i64, ptr {ia}"));
                let e = match ty.clone() {
                    Ty::Array(e) => {
                        base = self.elem_ptr(m, &base, &e, &iv);
                        e
                    }
                    Ty::StaticArray(e, _) => {
                        base = self.static_elem_ptr(m, &base, &ty, &iv);
                        e
                    }
                    _ => unreachable!("indexing a non-array"),
                };
                ty = *e;
                continue;
            }
            // A `Shared` value is in its control block, behind the handle.
            if i == DEREF {
                let Ty::Shared(inner) = ty.clone() else {
                    unreachable!("deref of a non-Shared value")
                };
                let (block, _) = m.shared_block(&inner);
                let (h, v) = (self.fresh(), self.fresh());
                self.line(format!("{h} = load ptr, ptr {base}"));
                self.line(format!(
                    "{v} = getelementptr inbounds {block}, ptr {h}, i32 0, i32 3"
                ));
                base = v;
                ty = *inner;
                continue;
            }
            // A class's fields are in its object, behind the pointer.
            if let Ty::Struct(s) = ty
                && m.p.structs[s as usize].heap
            {
                let obj = self.fresh();
                self.line(format!("{obj} = load ptr, ptr {base}"));
                let body = m.body_ty(s);
                let v = self.fresh();
                self.line(format!(
                    "{v} = getelementptr inbounds {body}, ptr {obj}, i32 0, i32 {i}"
                ));
                base = v;
                ty = m.p.field_ty(&ty, i);
                continue;
            }
            let lty = m.ty(&ty);
            let v = self.fresh();
            // A union member lives in the payload, whichever member it is.
            let index = if matches!(ty, Ty::Union(_)) { 1 } else { i };
            self.line(format!(
                "{v} = getelementptr inbounds {lty}, ptr {base}, i32 0, i32 {index}"
            ));
            base = v;
            ty = m.p.field_ty(&ty, i);
        }
        base
    }

    fn const_value(&mut self, m: &mut Module, c: &Const) -> (String, String) {
        match c {
            Const::Int(v, p) => {
                // Written as the signed value of the same bits.
                let (bits, _) = p.int_bits().expect("an integer type");
                let w = if bits == 64 {
                    i128::from(*v as u64 as i64)
                } else {
                    let m = v & ((1i128 << bits) - 1);
                    if m >= 1i128 << (bits - 1) {
                        m - (1i128 << bits)
                    } else {
                        m
                    }
                };
                (format!("i{bits}"), w.to_string())
            }
            Const::Float(v, Prim::Float32) => (
                "float".into(),
                format!("0x{:016X}", f64::from(*v as f32).to_bits()),
            ),
            Const::Float(v, _) => ("double".into(), format!("0x{:016X}", v.to_bits())),
            Const::Bool(b) => ("i1".into(), b.to_string()),
            Const::DevBuild => ("i1".into(), m.dev.to_string()),
            Const::Char(c) => ("i32".into(), (*c as u32).to_string()),
            Const::Nil => ("{}".into(), "zeroinitializer".into()),
            Const::Str(s) => {
                let full = m.lit(s);
                (STR.into(), full[STR.len() + 1..].to_string())
            }
        }
    }

    fn operand_ty(&self, m: &Module, op: &Operand) -> Ty {
        match op {
            Operand::Const(c) => Ty::Prim(match c {
                Const::Int(_, p) => *p,
                Const::Float(_, p) => *p,
                Const::Bool(_) => Prim::Bool,
                Const::Char(_) => Prim::Char,
                Const::Nil => Prim::Nil,
                Const::Str(_) => Prim::String,
                Const::DevBuild => Prim::Bool,
            }),
            other => self.place_ty(m, other.place().expect("place")),
        }
    }

    /// An operand's value: `(llvm type, value)`. Moving zeroes the old place
    /// if its type needs dropping.
    fn value(&mut self, m: &mut Module, op: &Operand) -> (String, String) {
        match op {
            Operand::Const(c) => self.const_value(m, c),
            Operand::Copy(p) | Operand::Ref(p) | Operand::RefMut(p) | Operand::Move(p, _) => {
                let ty = self.place_ty(m, p);
                let lty = m.ty(&ty);
                let a = self.addr(m, p);
                let v = self.fresh();
                let tag = place_tag(p, &ty);
                self.line(format!("{v} = load {lty}, ptr {a}{tag}"));
                if matches!(op, Operand::Move(..)) && m.p.needs_drop(&ty) {
                    self.line(m.zero_line(&ty, &a));
                }
                (lty, v)
            }
        }
    }

    /// A pointer to an operand's value: the place itself for borrows, or a
    /// temporary holding a constant.
    /// The pointer a read-only parameter (`Abi::Pointer`) gets for `op`,
    /// one of the call's `args`. A copy-type place is passed in place
    /// unless another argument of the same call may change it while the
    /// callee reads it: lent `mut` (a mutating receiver, `mix!(@state)`;
    /// `f(x, mut x)`) or moved. The checker allows those for copy types,
    /// which are passed as copies (SPEC §1.2), so the callee then gets a
    /// copy, as LLVM's `noalias` on the parameter assumes.
    ///
    fn read_pointer(&mut self, m: &mut Module, op: &Operand, args: &[Operand]) -> String {
        if let Operand::Copy(p) = op
            && args.iter().any(|o| match o {
                Operand::RefMut(q) | Operand::Move(q, _) => q.overlaps(p),
                _ => false,
            })
        {
            return self.owned_copy(m, op);
        }
        self.pointer(m, op)
    }

    fn pointer(&mut self, m: &mut Module, op: &Operand) -> String {
        match op {
            Operand::Ref(p) | Operand::RefMut(p) | Operand::Copy(p) => self.addr(m, p),
            Operand::Const(_) | Operand::Move(..) => {
                let (lty, v) = self.value(m, op);
                let t = self.temp_slot(&lty);
                self.line(format!("store {lty} {v}, ptr {t}"));
                t
            }
        }
    }

    /// `memcpy(dest, src, size)`.
    fn memcpy(&mut self, dest: &str, src: &str, size: u64) {
        self.line(format!(
            "call void @llvm.memcpy.p0.p0.i64(ptr {dest}, ptr {src}, i64 {size}, i1 false)"
        ));
    }

    /// A copy of an operand's value in a fresh slot, for a callee that
    /// owns it (`Abi::Owned`): copied byte for byte, and a moved value's
    /// old place zeroed, as `value` does.
    fn owned_copy(&mut self, m: &mut Module, op: &Operand) -> String {
        let ty = self.operand_ty(m, op);
        let lty = m.ty(&ty);
        let t = self.temp_slot(&lty);
        self.copy_into(m, op, &t);
        t
    }

    /// Writes an operand's value at `dest` without making it an LLVM value:
    /// `memcpy` from its place (zeroing a moved value's old place, as
    /// `value` does), for big inline arrays (`Module::big`).
    fn copy_into(&mut self, m: &mut Module, op: &Operand, dest: &str) {
        let ty = self.operand_ty(m, op);
        match op.place() {
            Some(p) => {
                let size = m.size_align(&ty).0;
                let a = self.addr(m, p);
                self.memcpy(dest, &a, size);
                if matches!(op, Operand::Move(..)) && m.p.needs_drop(&ty) {
                    self.line(format!(
                        "call void @llvm.memset.p0.i64(ptr {a}, i8 0, i64 {size}, i1 false)"
                    ));
                }
            }
            None => {
                let (lty, v) = self.value(m, op);
                self.line(format!("store {lty} {v}, ptr {dest}"));
            }
        }
    }

    /// A fresh stack slot (in the entry block).
    fn temp_slot(&mut self, lty: &str) -> String {
        self.n += 1;
        let name = format!("%s{}", self.n);
        let _ = writeln!(self.allocas, "  {name} = alloca {lty}");
        name
    }

    /// The source name of an operand that reads a named variable or field,
    /// as a C string pointer or `null` (as the interpreter shows values).
    fn operand_name(&mut self, m: &mut Module, op: &Operand) -> String {
        let Some(p) = op.place() else {
            return "null".into();
        };
        let decl = &self.f.locals[p.local.0 as usize];
        let Some(mut name) = decl.name.clone() else {
            return "null".into();
        };
        let mut ty = decl.ty.clone();
        for &f in &p.fields {
            if f == INDEX {
                return "null".into();
            }
            let Ty::Struct(s) = ty else {
                return "null".into();
            };
            let (fname, fty) = &m.p.structs[s as usize].fields[f as usize];
            name = if name == "self" {
                format!("@{fname}")
            } else {
                format!("{name}.@{fname}")
            };
            ty = fty.clone();
        }
        m.cstr(&name)
    }

    /// Records the current statement's site in this frame's slot.
    fn set_site(&mut self, m: &mut Module, span: Span) {
        self.site = Some(m.site(self.f, span, None, None));
    }

    /// Writes the current statement's site to the frame's slot.
    fn store_site(&mut self) {
        if let Some(s) = self.site.clone() {
            self.line(format!("store ptr {s}, ptr %slot"));
        }
    }

    /// Branches to a cold block that calls `fail` (a noreturn runtime
    /// function) when `cond` is true, and continues otherwise.
    fn fail_if(&mut self, cond: &str, fail: &str) {
        let ok = self.fail_branch(cond);
        self.fail_end(&ok, fail);
    }

    /// The first half of [`Self::fail_if`]: branches on `cond` and starts
    /// the cold block, where the caller may compute the panic's values
    /// (without calls: the block's label must stay its own, see
    /// [`Self::fail_blocks`]). Returns the label to pass to
    /// [`Self::fail_end`].
    fn fail_branch(&mut self, cond: &str) -> String {
        let bad = self.label("fail");
        let ok = self.label("ok");
        self.line(format!("br i1 {cond}, label %{bad}, label %{ok}"));
        self.start_block(&bad);
        self.cold = bad;
        ok
    }

    /// Ends the cold block started by [`Self::fail_branch`]: stores the
    /// site and calls `fail`, or, in a function with a landing pad,
    /// branches to the function's one call of it ([`Self::fail_blocks`]).
    /// Continues at `ok`.
    ///
    /// The panic report reads the depth from the global, and the
    /// location from the slot. Every `rain_fail_*` takes this frame's
    /// `%depth` first and stores `%depth + 1` there itself: a cold path
    /// that stored `%depth1` kept it in a callee-saved register across
    /// every call of the function (fib's prologue saved one more pair of
    /// registers for it), and a separate call per cold path made small
    /// checked functions too costly for LLVM to inline (spectral's
    /// `a(i, j)`).
    fn fail_end(&mut self, ok: &str, fail: &str) {
        self.unwinds.push(self.pos);
        // The site is stored in the check's own cold block either way. As
        // a phi of a shared block, or once LLVM sinks the stores into one,
        // each check's site is a constant the hot path makes ready for the
        // branch: in a loop that probes twice, as `Hash#index` does, a
        // register and a `mov` per probe (3.7% more instructions in
        // `bench/hash.rn`). So only functions with a landing pad, where
        // the merging pays, merge.
        self.store_site();
        let (callee, args) = fail.split_once('(').expect("a call");
        if !self.marks {
            let sep = if args.starts_with(')') { "" } else { ", " };
            self.line(format!("call void {callee}(i64 %depth{sep}{args}"));
            self.line("unreachable");
            self.start_block(ok);
            return;
        }
        let args = args.strip_suffix(')').expect("a call");
        let (tys, vals): (Vec<String>, Vec<String>) = if args.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            args.split(", ")
                .map(|a| {
                    let (t, v) = a.split_once(' ').expect("a typed argument");
                    debug_assert!(!v.contains(['(', ',']), "a plain value: {v}");
                    (t.to_string(), v.to_string())
                })
                .unzip()
        };
        let g = match self
            .fails
            .iter()
            .position(|g| g.callee == callee && g.tys == tys)
        {
            Some(g) => g,
            None => {
                self.fails.push(FailGroup {
                    callee: callee.to_string(),
                    tys,
                    from: Vec::new(),
                });
                self.fails.len() - 1
            }
        };
        self.fails[g].from.push((self.cold.clone(), vals));
        self.line(format!("br label %panic{g}"));
        self.start_block(ok);
    }

    /// In a function with a landing pad, its panic paths: one block per
    /// runtime function (and argument types), which every check's cold
    /// block that panics through it branches to, passing its values as
    /// phis. So each `rain_fail_*` is invoked once per function, with one
    /// edge to the landing pad for all of its checks, rather than one per
    /// check (an `Int64` `+` has one). It saves a little of LLVM's work;
    /// [`live_at`] saves more.
    fn fail_blocks(&mut self) {
        let groups = std::mem::take(&mut self.fails);
        if self.marks && !groups.is_empty() {
            // Their statements were recorded by `fail_end`.
            self.out.push_str("; @pos -\n");
        }
        for (g, group) in groups.iter().enumerate() {
            let _ = writeln!(self.out, "panic{g}:");
            let phi = |out: &mut String, name: String, ty: &str, vals: Vec<&String>| {
                if vals.iter().all(|v| *v == vals[0]) {
                    return vals[0].clone();
                }
                let _ = write!(out, "  {name} = phi {ty} ");
                for (k, ((from, _), v)) in group.from.iter().zip(&vals).enumerate() {
                    let sep = if k == 0 { "" } else { ", " };
                    let _ = write!(out, "{sep}[ {v}, %{from} ]");
                }
                out.push('\n');
                name
            };
            let mut args = String::new();
            for (k, ty) in group.tys.iter().enumerate() {
                let vals = group.from.iter().map(|f| &f.1[k]).collect();
                let v = phi(&mut self.out, format!("%panic{g}.{k}"), ty, vals);
                let _ = write!(args, ", {ty} {v}");
            }
            let _ = writeln!(
                self.out,
                "  call void {}(i64 %depth{args})\n  unreachable",
                group.callee
            );
        }
    }

    /// Before a call that may switch fibers (and may report a deadlock):
    /// records this statement's site and publishes the depth.
    fn before_blocking(&mut self, m: &mut Module, span: Span) {
        self.set_site(m, span);
        self.store_site();
        self.line("store i64 %depth1, ptr @rain_depth");
    }

    /// Before a drop helper that may run `finalize` (which reads the depth
    /// from the global, like a panic report): publishes this frame's depth.
    fn publish_depth(&mut self, m: &Module, ty: &Ty) {
        if may_finalize(m.p, ty, &mut Vec::new()) {
            self.store_site();
            self.line("store i64 %depth1, ptr @rain_depth");
        }
    }

    /// Starts a constant initializer or `finalize` call: panics inside are
    /// reported at this statement (the outermost such statement wins).
    fn barrier_begin(&mut self) -> String {
        let old = self.fresh();
        let none = self.fresh();
        let nb = self.fresh();
        self.line(format!("{old} = load i64, ptr @rain_barrier"));
        self.line(format!("{none} = icmp slt i64 {old}, 0"));
        self.line(format!("{nb} = select i1 {none}, i64 %depth1, i64 {old}"));
        self.line(format!("store i64 {nb}, ptr @rain_barrier"));
        self.fail_if("%toodeep", "@rain_fail_depth(i32 1)");
        old
    }

    fn barrier_end(&mut self, old: &str) {
        self.line(format!("store i64 {old}, ptr @rain_barrier"));
    }

    // ----- statements -----

    fn statement(&mut self, m: &mut Module, s: &Statement, span: Span) {
        self.statement_code(m, s, span);
        if m.inspect {
            self.mark_assigned(s);
        }
    }

    /// For `rain dev --api`: sets the frame table's byte of each named local
    /// the statement assigns as a whole, so `/inspect` leaves out one that
    /// isn't assigned yet ([`Module::frame_table`]). (A write to part of a
    /// local needs the whole assigned first.)
    fn mark_assigned(&mut self, s: &Statement) {
        let mut places: Vec<&Place> = Vec::new();
        match s {
            Statement::Assign(p, _) | Statement::ScopeEnter(p, _, _) => places.push(p),
            Statement::ScopeLeave { status, failed, .. } => {
                places.push(status);
                places.extend(failed.iter().flatten());
            }
            _ => {}
        }
        for p in places {
            if !p.fields.is_empty() {
                continue;
            }
            let i = p.local.0 as usize;
            if let Some(k) = crate::inspect_locals(self.f).iter().position(|&l| l == i) {
                self.line(format!("store i8 1, ptr %dev.a{k}"));
            }
        }
    }

    fn statement_code(&mut self, m: &mut Module, s: &Statement, span: Span) {
        match s {
            Statement::ScopeEnter(place, timeout, parallel) => {
                let (has, ns) = match timeout {
                    Some(op) => ("1", self.value(m, op).1),
                    None => ("0", "0".to_string()),
                };
                let par = i64::from(*parallel);
                let s = self.fresh();
                self.line(format!(
                    "{s} = call ptr @rain_scope_enter(i64 {has}, i64 {ns}, i64 {par})"
                ));
                let a = self.addr(m, place);
                self.line(format!("store ptr {s}, ptr {a}"));
            }
            Statement::ScopeCancel(op) => {
                let (_, s) = self.value(m, op);
                self.line(format!("call void @rain_scope_cancel(ptr {s})"));
            }
            Statement::ScopeLeave {
                scope,
                status,
                failed,
            } => {
                self.before_blocking(m, span);
                let (_, s) = self.value(m, scope);
                let fp = self.temp_slot("ptr");
                let sp = self.temp_slot("i64");
                let st = self.fresh();
                self.line(format!(
                    "{st} = call i64 @rain_scope_leave(ptr {s}, ptr {fp}, ptr {sp})"
                ));
                let a = self.addr(m, status);
                self.line(format!("store i64 {st}, ptr {a}"));
                if failed.iter().any(Option::is_some) {
                    let (f, site) = (self.fresh(), self.fresh());
                    self.line(format!("{f} = load ptr, ptr {fp}"));
                    self.line(format!("{site} = load i64, ptr {sp}"));
                    for (i, p) in failed.iter().enumerate() {
                        let Some(p) = p else { continue };
                        let (c, v) = (self.fresh(), self.fresh());
                        self.line(format!("{c} = icmp eq i64 {site}, {i}"));
                        self.line(format!("{v} = select i1 {c}, ptr {f}, ptr null"));
                        let a = self.addr(m, p);
                        self.line(format!("store ptr {v}, ptr {a}"));
                    }
                }
            }
            Statement::FiberFail => self.line("call void @rain_fiber_fail()"),
            Statement::Detach(id, args) => {
                m.use_fn(*id);
                let callee = &m.p.funcs[id.0 as usize];
                let abi = m.abi(callee);
                let (_, ptys) = m.signature(callee);
                let rty = m.ty(&callee.ret.clone());
                let ret = callee.ret.clone();
                let inline = m.spawn_inline(*id, &abi);
                let fields: Vec<String> = ptys
                    .iter()
                    .zip(&inline)
                    .map(|(t, v)| v.clone().unwrap_or_else(|| t.clone()))
                    .collect();
                let sty = format!("{{ {} }}", fields.join(", "));
                let args_p = self.fresh();
                self.line(format!(
                    "{args_p} = call ptr @rain_spawn_args(i64 ptrtoint (ptr getelementptr ({sty}, ptr null, i32 1) to i64))"
                ));
                for (i, op) in args.iter().enumerate() {
                    if inline[i].is_some() {
                        // A copy-type value, copied as it's spawned.
                        let fp = self.fresh();
                        self.line(format!(
                            "{fp} = getelementptr inbounds {sty}, ptr {args_p}, i32 0, i32 {i}"
                        ));
                        self.copy_into(m, op, &fp);
                        continue;
                    }
                    let v = match abi[i] {
                        Abi::Pointer => self.pointer(m, op),
                        Abi::Value => self.value(m, op).1,
                        Abi::Owned => unreachable!("spawned blocks take values"),
                    };
                    let fp = self.fresh();
                    self.line(format!(
                        "{fp} = getelementptr inbounds {sty}, ptr {args_p}, i32 0, i32 {i}"
                    ));
                    self.line(format!("store {} {v}, ptr {fp}", ptys[i]));
                }
                let thunk = m.spawn_thunk(*id, &sty, &ptys, &inline);
                let drop = if m.p.needs_drop(&ret) {
                    m.drop_helper(&ret)
                } else {
                    "null".into()
                };
                self.line(format!(
                    "call void @rain_detach(ptr {thunk}, ptr {args_p}, i64 ptrtoint (ptr getelementptr ({rty}, ptr null, i32 1) to i64), ptr {drop})"
                ));
            }
            Statement::Assign(place, rv) => self.assign(m, place, rv, span),
            Statement::Puts(op) => {
                let p = self.pointer(m, op);
                self.line(format!("call void @rain_puts(ptr {p})"));
            }
            Statement::Panic(op) => {
                self.set_site(m, span);
                let p = self.pointer(m, op);
                self.fail_if("true", &format!("@rain_fail_panic(ptr {p})"));
            }
            // Proved: only the check goes, what computed `cond` stays.
            Statement::Contract(..) if self.proven(proven::HOLDS) => {}
            Statement::Contract(cond, message) => {
                self.set_site(m, span);
                let (_, v) = self.value(m, cond);
                let p = self.pointer(m, message);
                let bad = self.fresh();
                self.line(format!("{bad} = xor i1 {v}, true"));
                self.fail_if(&bad, &format!("@rain_fail_contract(ptr {p})"));
            }
            Statement::Assert(op) => {
                self.set_site(m, span);
                let (_, v) = self.value(m, op);
                let bad = self.fresh();
                self.line(format!("{bad} = xor i1 {v}, true"));
                self.fail_if(&bad, "@rain_fail_assert()");
            }
            Statement::AssertEq {
                cond,
                actual,
                expected,
                quote,
            } => {
                self.set_site(m, span);
                let (_, c) = self.value(m, cond);
                let a = self.pointer(m, actual);
                let e = self.pointer(m, expected);
                let bad = self.fresh();
                self.line(format!("{bad} = xor i1 {c}, true"));
                self.fail_if(
                    &bad,
                    &format!(
                        "@rain_fail_assert_eq(ptr {a}, ptr {e}, i32 {})",
                        i32::from(*quote)
                    ),
                );
            }
            Statement::CheckIndex(..) if self.proven(proven::IN_BOUNDS) => {}
            Statement::CheckIndex(arr, index) => {
                self.set_site(m, span);
                let aty = self.operand_ty(m, arr);
                let p = self.pointer(m, arr);
                let (_, i) = self.value(m, index);
                let len = self.index_len(&p, &aty);
                let ok = self.in_range(&i, &len, false);
                let bad = self.fresh();
                self.line(format!("{bad} = xor i1 {ok}, true"));
                self.fail_if(&bad, &format!("@rain_fail_index(i64 {i}, i64 {len})"));
            }
            Statement::ArenaEnter(a) => {
                let p = match a {
                    Some(op) => self.value(m, op).1,
                    None => "null".into(),
                };
                self.line(format!("call void @rain_arena_enter(ptr {p})"));
            }
            Statement::ArenaLeave => self.line("call void @rain_arena_leave()"),
            // Only for the ownership check.
            Statement::Hold(_) | Statement::HandOut { .. } | Statement::HandBack(_) => {}
            Statement::AllocAt(d) => self.line(format!(
                "call void @rain_alloc_at(i64 {d}, i64 %arena_top, i64 %alloc_level)"
            )),
            Statement::CheckKey(index) => {
                self.set_site(m, span);
                let (_, i) = self.value(m, index);
                let bad = self.fresh();
                self.line(format!("{bad} = icmp slt i64 {i}, 0"));
                self.fail_if(&bad, "@rain_fail_key()");
            }
            Statement::Drop(place, ty, reason) => {
                if !m.p.needs_drop(ty) {
                    return;
                }
                let (label, secondary) = drop_labels(m.p, self.f, place, *reason);
                self.site = Some(m.site(self.f, span, Some(&label), secondary.as_ref()));
                let h = m.drop_helper(ty);
                let a = self.addr(m, place);
                self.publish_depth(m, ty);
                self.line(format!("call void {h}(ptr {a})"));
            }
        }
    }

    fn assign(&mut self, m: &mut Module, place: &Place, rv: &Rvalue, span: Span) {
        let ty = self.place_ty(m, place);
        let lty = m.ty(&ty);
        match rv {
            Rvalue::Spawn(scope, id, args, site) => {
                m.use_fn(*id);
                let callee = &m.p.funcs[id.0 as usize];
                let abi = m.abi(callee);
                let (_, ptys) = m.signature(callee);
                let rty = m.ty(&callee.ret.clone());
                let ret = callee.ret.clone();
                let inline = m.spawn_inline(*id, &abi);
                let fields: Vec<String> = ptys
                    .iter()
                    .zip(&inline)
                    .map(|(t, v)| v.clone().unwrap_or_else(|| t.clone()))
                    .collect();
                let sty = format!("{{ {} }}", fields.join(", "));
                let (_, s) = self.value(m, scope);
                let args_p = self.fresh();
                self.line(format!(
                    "{args_p} = call ptr @rain_spawn_args(i64 ptrtoint (ptr getelementptr ({sty}, ptr null, i32 1) to i64))"
                ));
                for (i, op) in args.iter().enumerate() {
                    if inline[i].is_some() {
                        // A copy-type value, copied as it's spawned.
                        let fp = self.fresh();
                        self.line(format!(
                            "{fp} = getelementptr inbounds {sty}, ptr {args_p}, i32 0, i32 {i}"
                        ));
                        self.copy_into(m, op, &fp);
                        continue;
                    }
                    let v = match abi[i] {
                        Abi::Pointer => self.pointer(m, op),
                        Abi::Value => self.value(m, op).1,
                        Abi::Owned => unreachable!("spawned blocks take values"),
                    };
                    let fp = self.fresh();
                    self.line(format!(
                        "{fp} = getelementptr inbounds {sty}, ptr {args_p}, i32 0, i32 {i}"
                    ));
                    self.line(format!("store {} {v}, ptr {fp}", ptys[i]));
                }
                let thunk = m.spawn_thunk(*id, &sty, &ptys, &inline);
                let drop = if m.p.needs_drop(&ret) {
                    m.drop_helper(&ret)
                } else {
                    "null".into()
                };
                let h = self.fresh();
                self.line(format!(
                    "{h} = call ptr @rain_spawn(ptr {s}, ptr {thunk}, ptr {args_p}, i64 ptrtoint (ptr getelementptr ({rty}, ptr null, i32 1) to i64), ptr {drop}, i64 {site})"
                ));
                let a = self.addr(m, place);
                self.line(format!("store ptr {h}, ptr {a}"));
            }
            Rvalue::ParMap(id, args, array) => {
                self.before_blocking(m, span);
                m.use_fn(*id);
                let callee = &m.p.funcs[id.0 as usize];
                let abi = m.abi(callee);
                let (_, ptys) = m.signature(callee);
                let Ty::Array(elem) = self.operand_ty(m, array) else {
                    unreachable!("par_map over an array")
                };
                let Ty::Array(out_elem) = ty.clone() else {
                    unreachable!("par_map makes an array")
                };
                let (elem_l, out_l) = (m.ty(&elem), m.ty(&out_elem));
                // The task's environment, on this stack (this fiber waits
                // until every task is done): the captures, then the
                // elements and the results.
                let mut fields: Vec<String> = ptys[..args.len()].to_vec();
                fields.push("ptr".into());
                fields.push("ptr".into());
                let sty = format!("{{ {} }}", fields.join(", "));
                let env = self.temp_slot(&sty);
                for (i, op) in args.iter().enumerate() {
                    let v = match abi[i] {
                        Abi::Pointer => self.pointer(m, op),
                        Abi::Value => self.value(m, op).1,
                        Abi::Owned => unreachable!("spawned blocks take values"),
                    };
                    let fp = self.fresh();
                    self.line(format!(
                        "{fp} = getelementptr inbounds {sty}, ptr {env}, i32 0, i32 {i}"
                    ));
                    self.line(format!("store {} {v}, ptr {fp}", ptys[i]));
                }
                let arr = self.pointer(m, array);
                let (dp, data, lp, n) = (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                self.line(format!(
                    "{dp} = getelementptr inbounds {STR}, ptr {arr}, i32 0, i32 0"
                ));
                self.line(format!("{data} = load ptr, ptr {dp}"));
                self.line(format!(
                    "{lp} = getelementptr inbounds {STR}, ptr {arr}, i32 0, i32 1"
                ));
                self.line(format!("{n} = load i64, ptr {lp}"));
                // The result array, room for every value.
                let out = self.addr(m, place);
                self.line(format!("store {STR} zeroinitializer, ptr {out}"));
                self.line(format!(
                    "call void @rain_array_reserve(ptr {out}, i64 ptrtoint (ptr getelementptr ({out_l}, ptr null, i32 1) to i64), i64 {n})"
                ));
                let (op_, odata) = (self.fresh(), self.fresh());
                self.line(format!(
                    "{op_} = getelementptr inbounds {STR}, ptr {out}, i32 0, i32 0"
                ));
                self.line(format!("{odata} = load ptr, ptr {op_}"));
                let k = args.len();
                for (i, v) in [(k, &data), (k + 1, &odata)] {
                    let fp = self.fresh();
                    self.line(format!(
                        "{fp} = getelementptr inbounds {sty}, ptr {env}, i32 0, i32 {i}"
                    ));
                    self.line(format!("store ptr {v}, ptr {fp}"));
                }
                let task = m.par_task(*id, &sty, &ptys, &elem_l, &out_l, abi[k] == Abi::Pointer);
                // If an element panics, the runtime drops the others'
                // values and panics again here (SPEC §7).
                let drop = if m.p.needs_drop(&out_elem) {
                    m.drop_helper(&out_elem)
                } else {
                    "null".into()
                };
                self.line(format!(
                    "call void @rain_par_map(i64 {n}, ptr {task}, ptr {env}, ptr {odata}, i64 ptrtoint (ptr getelementptr ({out_l}, ptr null, i32 1) to i64), ptr {drop})"
                ));
                let olp = self.fresh();
                self.line(format!(
                    "{olp} = getelementptr inbounds {STR}, ptr {out}, i32 0, i32 1"
                ));
                self.line(format!("store i64 {n}, ptr {olp}"));
            }
            Rvalue::Wait(op) => {
                self.before_blocking(m, span);
                let (_, h) = self.value(m, op);
                let a = self.addr(m, place);
                self.line(format!("call void @rain_fiber_wait(ptr {h}, ptr {a})"));
            }
            Rvalue::Call(Callee::Lock(op), args) => {
                let a = self.addr(m, place);
                if *op == "new" {
                    let r = self.fresh();
                    self.line(format!("{r} = call ptr @rain_lock_new()"));
                    self.line(format!("store ptr {r}, ptr {a}"));
                } else {
                    let p = self.pointer(m, &args[0]);
                    let h = self.fresh();
                    self.line(format!("{h} = load ptr, ptr {p}"));
                    if *op == "poisoned?" {
                        let (r, b) = (self.fresh(), self.fresh());
                        self.line(format!("{r} = call i32 @rain_lock_poisoned(ptr {h})"));
                        self.line(format!("{b} = icmp ne i32 {r}, 0"));
                        self.line(format!("store i1 {b}, ptr {a}"));
                    } else {
                        self.line(format!("call void @rain_lock_{op}(ptr {h})"));
                        self.line(format!("store {{}} zeroinitializer, ptr {a}"));
                    }
                }
            }
            Rvalue::Call(Callee::Os(op), args) => {
                let a = self.addr(m, place);
                let o = rain_mir::os_op(op).expect("an Os operation");
                if *op == "exit" {
                    // Inside a test, `exit` is a panic (R0111) reported here.
                    self.before_blocking(m, span);
                }
                let mut vals = Vec::new();
                if matches!(o.ret, 'S' | 'Y' | 'A' | 'L') {
                    vals.push(format!("ptr {a}"));
                }
                for (k, arg) in o.params.chars().zip(args) {
                    match k {
                        'I' => vals.push(format!("i64 {}", self.value(m, arg).1)),
                        'i' | 'C' => vals.push(format!("i32 {}", self.value(m, arg).1)),
                        'F' => vals.push(format!("double {}", self.value(m, arg).1)),
                        'B' => {
                            let (_, v) = self.value(m, arg);
                            let w = self.fresh();
                            self.line(format!("{w} = zext i1 {v} to i32"));
                            vals.push(format!("i32 {w}"));
                        }
                        _ => vals.push(format!("ptr {}", self.pointer(m, arg))),
                    }
                }
                // Reading a byte is inline: parsers do it per byte.
                let call = if *op == "str_byte_raw" {
                    format!("{}({})", m.str_byte_helper(), vals.join(", "))
                } else {
                    format!("@rain_os_{}({})", o.name, vals.join(", "))
                };
                match o.ret {
                    'I' | 'i' | 'C' | 'F' => {
                        let lty = match o.ret {
                            'I' => "i64",
                            'F' => "double",
                            _ => "i32",
                        };
                        let r = self.fresh();
                        self.line(format!("{r} = call {lty} {call}"));
                        self.line(format!("store {lty} {r}, ptr {a}"));
                    }
                    'B' => {
                        let (r, c) = (self.fresh(), self.fresh());
                        self.line(format!("{r} = call i32 {call}"));
                        self.line(format!("{c} = icmp ne i32 {r}, 0"));
                        self.line(format!("store i1 {c}, ptr {a}"));
                    }
                    'N' => {
                        self.line(format!("call void {call}"));
                        self.line(format!("store {{}} zeroinitializer, ptr {a}"));
                    }
                    _ => self.line(format!("call void {call}")),
                }
            }
            Rvalue::Call(Callee::Net(op), args) => {
                let a = self.addr(m, place);
                match *op {
                    "wait_readable" | "wait_writable" => {
                        self.before_blocking(m, span);
                        let (_, fd) = self.value(m, &args[0]);
                        let w = i32::from(*op == "wait_writable");
                        let (r, c) = (self.fresh(), self.fresh());
                        self.line(format!("{r} = call i32 @rain_net_wait(i64 {fd}, i32 {w})"));
                        self.line(format!("{c} = icmp ne i32 {r}, 0"));
                        self.line(format!("store i1 {c}, ptr {a}"));
                    }
                    "wait_until" => {
                        self.before_blocking(m, span);
                        let (_, fd) = self.value(m, &args[0]);
                        let (_, w) = self.value(m, &args[1]);
                        let (_, d) = self.value(m, &args[2]);
                        let (wi, r, x) = (self.fresh(), self.fresh(), self.fresh());
                        self.line(format!("{wi} = zext i1 {w} to i32"));
                        self.line(format!(
                            "{r} = call i32 @rain_net_wait_until(i64 {fd}, i32 {wi}, i64 {d})"
                        ));
                        self.line(format!("{x} = sext i32 {r} to i64"));
                        self.line(format!("store i64 {x}, ptr {a}"));
                    }
                    "resolve" => {
                        // A name is looked up while the fiber waits.
                        self.before_blocking(m, span);
                        let h = self.pointer(m, &args[0]);
                        self.line(format!("call void @rain_net_resolve(ptr {a}, ptr {h})"));
                    }
                    "read" | "read_bytes" | "error_message" | "peer_address" => {
                        let mut vals = vec![format!("ptr {a}")];
                        for op in args {
                            vals.push(format!("i64 {}", self.value(m, op).1));
                        }
                        self.line(format!("call void @rain_net_{op}({})", vals.join(", ")));
                    }
                    "close" => {
                        let (_, fd) = self.value(m, &args[0]);
                        self.line(format!("call void @rain_net_close(i64 {fd})"));
                        self.line(format!("store {{}} zeroinitializer, ptr {a}"));
                    }
                    _ => {
                        // A host name is looked up while the fiber waits.
                        if matches!(
                            *op,
                            "listen"
                                | "listen_reuse_port"
                                | "connect"
                                | "bind_udp"
                                | "bind_udp_reuse_port"
                        ) {
                            self.before_blocking(m, span);
                        }
                        // An Int64 result; String, Array and struct
                        // (`SocketAddress`) arguments by pointer.
                        let mut vals = Vec::new();
                        for op in args {
                            let t = self.operand_ty(m, op);
                            if t == Ty::Prim(Prim::String)
                                || matches!(t, Ty::Array(_) | Ty::Struct(_))
                            {
                                vals.push(format!("ptr {}", self.pointer(m, op)));
                            } else {
                                vals.push(format!("i64 {}", self.value(m, op).1));
                            }
                        }
                        let r = self.fresh();
                        self.line(format!(
                            "{r} = call i64 @rain_net_{op}({})",
                            vals.join(", ")
                        ));
                        self.line(format!("store i64 {r}, ptr {a}"));
                    }
                }
            }
            Rvalue::Call(Callee::Sched(op), args) => {
                let a = self.addr(m, place);
                let flag = |b: &mut Self, call: String| {
                    let (r, c) = (b.fresh(), b.fresh());
                    b.line(format!("{r} = call i32 {call}"));
                    b.line(format!("{c} = icmp ne i32 {r}, 0"));
                    b.line(format!("store i1 {c}, ptr {a}"));
                };
                match *op {
                    "sleep" => {
                        self.before_blocking(m, span);
                        let (_, ns) = self.value(m, &args[0]);
                        flag(self, format!("@rain_sched_sleep(i64 {ns})"));
                    }
                    "park" => {
                        self.before_blocking(m, span);
                        flag(self, "@rain_sched_park()".into());
                    }
                    "join" => {
                        self.before_blocking(m, span);
                        let p = self.pointer(m, &args[0]);
                        let h = self.fresh();
                        self.line(format!("{h} = load ptr, ptr {p}"));
                        flag(self, format!("@rain_fiber_join(ptr {h})"));
                    }
                    "cancelled?" => flag(self, "@rain_sched_cancelled()".into()),
                    "unpark" => {
                        let (_, id) = self.value(m, &args[0]);
                        self.line(format!("call void @rain_sched_unpark(i64 {id})"));
                        self.line(format!("store {{}} zeroinitializer, ptr {a}"));
                    }
                    "current" => {
                        let r = self.fresh();
                        self.line(format!("{r} = call i64 @rain_sched_current()"));
                        self.line(format!("store i64 {r}, ptr {a}"));
                    }
                    other => unreachable!("unknown Scheduler operation {other}"),
                }
            }
            Rvalue::Use(op) if m.big(&ty) => {
                let a = self.addr(m, place);
                self.copy_into(m, op, &a);
            }
            Rvalue::Use(op) => {
                let (_, v) = self.value(m, op);
                let a = self.addr(m, place);
                self.line(format!("store {lty} {v}, ptr {a}"));
            }
            Rvalue::Dyn(v, op) => {
                // Lent: the place's address. Kept: a new box.
                let vt = m.vtable(*v);
                let data = match op {
                    Operand::Ref(_) | Operand::RefMut(_) => self.pointer(m, op),
                    _ => {
                        let cty = m.p.vtables[*v as usize].ty.clone();
                        let size = m.size_align(&cty).0;
                        let (clty, val) = self.value(m, op);
                        let b = self.fresh();
                        self.line(format!("{b} = call ptr @rain_box_alloc(i64 {size})"));
                        self.line(format!("store {clty} {val}, ptr {b}"));
                        b
                    }
                };
                let (x, y) = (self.fresh(), self.fresh());
                self.line(format!(
                    "{x} = insertvalue {{ ptr, ptr }} undef, ptr {data}, 0"
                ));
                self.line(format!("{y} = insertvalue {{ ptr, ptr }} {x}, ptr {vt}, 1"));
                let a = self.addr(m, place);
                self.line(format!("store {{ ptr, ptr }} {y}, ptr {a}"));
            }
            Rvalue::Variant(_, j, op) => {
                let a = self.addr(m, place);
                let tp = self.fresh();
                self.line(format!(
                    "{tp} = getelementptr inbounds {lty}, ptr {a}, i32 0, i32 0"
                ));
                self.line(format!("store i32 {j}, ptr {tp}"));
                let (vty, v) = self.value(m, op);
                if vty != "{}" {
                    let pp = self.fresh();
                    self.line(format!(
                        "{pp} = getelementptr inbounds {lty}, ptr {a}, i32 0, i32 1"
                    ));
                    self.line(format!("store {vty} {v}, ptr {pp}"));
                }
            }
            Rvalue::StaticArray(ops) => {
                // Each value moves into its element, in order.
                let a = self.addr(m, place);
                for (k, op) in ops.iter().enumerate() {
                    let (vty, v) = self.value(m, op);
                    let ep = self.static_elem_ptr(m, &a, &ty, &k.to_string());
                    if vty != "{}" {
                        self.line(format!("store {vty} {v}, ptr {ep}"));
                    }
                }
            }
            Rvalue::Call(Callee::StaticArray("zeroed"), _) => {
                let a = self.addr(m, place);
                self.line(m.zero_line(&ty, &a));
            }
            Rvalue::Call(Callee::StaticArray("swap!"), args) => {
                // Both indexes checked, then the elements' bytes exchanged.
                self.set_site(m, span);
                let aty = self.operand_ty(m, &args[0]);
                let Ty::StaticArray(elem, _) = aty.clone() else {
                    unreachable!("swap! on a static array")
                };
                let p = self.pointer(m, &args[0]);
                let len = self.index_len(&p, &aty);
                let mut eps = Vec::new();
                for op in &args[1..3] {
                    let (_, i) = self.value(m, op);
                    let ok = self.in_range(&i, &len, false);
                    let bad = self.fresh();
                    self.line(format!("{bad} = xor i1 {ok}, true"));
                    self.fail_if(&bad, &format!("@rain_fail_index(i64 {i}, i64 {len})"));
                    eps.push(self.static_elem_ptr(m, &p, &aty, &i));
                }
                let elty = m.ty(&elem);
                if elty != "{}" {
                    let (x, y) = (self.fresh(), self.fresh());
                    self.line(format!("{x} = load {elty}, ptr {}", eps[0]));
                    self.line(format!("{y} = load {elty}, ptr {}", eps[1]));
                    self.line(format!("store {elty} {y}, ptr {}", eps[0]));
                    self.line(format!("store {elty} {x}, ptr {}", eps[1]));
                }
            }
            Rvalue::Call(Callee::StaticArray(op), _) => {
                unreachable!("unknown StaticArray operation {op}")
            }
            Rvalue::Array(elem, ops) => {
                let a = self.addr(m, place);
                let elty = m.ty(elem);
                let size = m.size_align(elem).0;
                if ops.is_empty() {
                    self.line(format!("store {STR} zeroinitializer, ptr {a}"));
                } else {
                    // The buffer `rain_array_reserve` would make (room for
                    // at least four), allocated here: LLVM then sees a new
                    // block of known size and the array's length and
                    // capacity as constants.
                    let n = ops.len() as u64;
                    let cap = n.max(4);
                    let buf = self.fresh();
                    self.line(format!(
                        "{buf} = call ptr @rain_box_alloc(i64 {})",
                        cap * size
                    ));
                    let h0 = self.fresh();
                    self.line(format!(
                        "{h0} = insertvalue {STR} {{ ptr poison, i64 0, i64 {cap} }}, ptr {buf}, 0"
                    ));
                    self.line(format!("store {STR} {h0}, ptr {a}"));
                    for (k, op) in ops.iter().enumerate() {
                        let (vty, v) = self.value(m, op);
                        let ep = self.fresh();
                        self.line(format!(
                            "{ep} = getelementptr inbounds {elty}, ptr {buf}, i64 {k}"
                        ));
                        if vty != "{}" {
                            self.line(format!("store {vty} {v}, ptr {ep}"));
                        }
                    }
                    let lp = self.fresh();
                    self.line(format!(
                        "{lp} = getelementptr inbounds {STR}, ptr {a}, i32 0, i32 1"
                    ));
                    self.line(format!("store i64 {}, ptr {lp}", ops.len()));
                }
            }
            Rvalue::Index(arr, index, nilable, field) => {
                self.set_site(m, span);
                let aty = self.operand_ty(m, arr);
                let (Ty::Array(elem) | Ty::StaticArray(elem, _)) = aty.clone() else {
                    unreachable!("indexing a non-array")
                };
                let p = self.pointer(m, arr);
                let (_, i) = self.value(m, index);
                let len = self.index_len(&p, &aty);
                let ok = self.in_range(&i, &len, false);
                let d = self.addr(m, place);
                // What's read: the element, or one field of it (a struct's,
                // in place).
                let item = match field {
                    Some(f) => m.p.field_ty(&elem, *f),
                    None => (*elem).clone(),
                };
                if *nilable {
                    let yes = self.label("in");
                    let no = self.label("out");
                    let join = self.label("join");
                    self.line(format!("br i1 {ok}, label %{yes}, label %{no}"));
                    self.start_block(&yes);
                    let ep = self.index_ptr(m, &p, &aty, &i);
                    let ep = self.elem_field(m, &elem, ep, *field);
                    self.wrap_into(m, &d, &ty, &item, &ep);
                    self.line(format!("br label %{join}"));
                    self.start_block(&no);
                    self.store_nil(m, &d, &ty);
                    self.line(format!("br label %{join}"));
                    self.start_block(&join);
                } else {
                    if !self.proven(proven::IN_BOUNDS) {
                        let bad = self.fresh();
                        self.line(format!("{bad} = xor i1 {ok}, true"));
                        self.fail_if(&bad, &format!("@rain_fail_index(i64 {i}, i64 {len})"));
                    }
                    let ep = self.index_ptr(m, &p, &aty, &i);
                    let ep = self.elem_field(m, &elem, ep, *field);
                    let elty = m.ty(&item);
                    if m.big(&item) {
                        let size = m.size_align(&item).0;
                        self.memcpy(&d, &ep, size);
                    } else if elty != "{}" {
                        let v = self.fresh();
                        self.line(format!("{v} = load {elty}, ptr {ep}"));
                        self.line(format!("store {elty} {v}, ptr {d}"));
                    }
                }
            }
            Rvalue::IsMember(op, members) if matches!(self.operand_ty(m, op), Ty::Dyn(_)) => {
                // An abstract class's value: compare its vtable.
                let p = self.pointer(m, op);
                let (vp, vt) = (self.fresh(), self.fresh());
                self.line(format!(
                    "{vp} = getelementptr inbounds {{ ptr, ptr }}, ptr {p}, i32 0, i32 1"
                ));
                self.line(format!("{vt} = load ptr, ptr {vp}"));
                let mut acc = "false".to_string();
                for v in members {
                    let g = m.vtable(*v);
                    let (c, o) = (self.fresh(), self.fresh());
                    self.line(format!("{c} = icmp eq ptr {vt}, {g}"));
                    self.line(format!("{o} = or i1 {acc}, {c}"));
                    acc = o;
                }
                let a = self.addr(m, place);
                self.line(format!("store i1 {acc}, ptr {a}"));
            }
            Rvalue::Guard(op, writable) => {
                // The runtime records the borrow in the block's flag
                // (readers, or -1 while lent for changing) and in the
                // fiber's list of borrows, waiting for one held on
                // another thread and panicking (R0109) at one held on
                // this thread. The guard is the block, tagged with 1 when
                // writable.
                // It may panic or switch fibers: the site goes in the slot,
                // and the depth is passed for the runtime to publish then.
                self.set_site(m, span);
                self.store_site();
                let (_, h) = self.value(m, op);
                let g = self.fresh();
                let w = i32::from(*writable);
                self.line(format!(
                    "{g} = call ptr @rain_borrow(ptr {h}, i32 {w}, i64 %depth1)"
                ));
                let a = self.addr(m, place);
                self.line(format!("store ptr {g}, ptr {a}"));
            }
            Rvalue::Call(Callee::Shared("same?"), args) => {
                let (_, x) = self.value(m, &args[0]);
                let (_, y) = self.value(m, &args[1]);
                let c = self.fresh();
                self.line(format!("{c} = icmp eq ptr {x}, {y}"));
                let a = self.addr(m, place);
                self.line(format!("store i1 {c}, ptr {a}"));
            }
            Rvalue::Call(Callee::Shared(op), args) => self.shared_op(m, place, op, &args[0]),
            Rvalue::Call(Callee::Atomic(op), args) => self.atomic_op(m, place, op, args),
            Rvalue::Call(Callee::ArenaNew, _) => {
                let r = self.fresh();
                self.line(format!("{r} = call ptr @rain_arena_new()"));
                let a = self.addr(m, place);
                self.line(format!("store ptr {r}, ptr {a}"));
            }
            Rvalue::Call(Callee::Replace, args) => {
                // Read the old value, put the new one in, keep the old.
                let p = self.pointer(m, &args[0]);
                let (_, v) = self.value(m, &args[1]);
                let old = self.fresh();
                self.line(format!("{old} = load {lty}, ptr {p}"));
                self.line(format!("store {lty} {v}, ptr {p}"));
                let a = self.addr(m, place);
                self.line(format!("store {lty} {old}, ptr {a}"));
            }
            Rvalue::Inner(op) => {
                // The value inside: a shallow copy, lent.
                let p = self.pointer(m, op);
                let (dp, data, v) = (self.fresh(), self.fresh(), self.fresh());
                self.line(format!(
                    "{dp} = getelementptr inbounds {{ ptr, ptr }}, ptr {p}, i32 0, i32 0"
                ));
                self.line(format!("{data} = load ptr, ptr {dp}"));
                self.line(format!("{v} = load {lty}, ptr {data}"));
                let a = self.addr(m, place);
                self.line(format!("store {lty} {v}, ptr {a}"));
            }
            Rvalue::IsMember(op, members) => {
                let uty = self.operand_ty(m, op);
                let ulty = m.ty(&uty);
                let p = self.pointer(m, op);
                let tp = self.fresh();
                let tag = self.fresh();
                self.line(format!(
                    "{tp} = getelementptr inbounds {ulty}, ptr {p}, i32 0, i32 0"
                ));
                self.line(format!("{tag} = load i32, ptr {tp}"));
                let mut acc = "false".to_string();
                for mi in members {
                    let c = self.fresh();
                    let o = self.fresh();
                    self.line(format!("{c} = icmp eq i32 {tag}, {mi}"));
                    self.line(format!("{o} = or i1 {acc}, {c}"));
                    acc = o;
                }
                let a = self.addr(m, place);
                self.line(format!("store i1 {acc}, ptr {a}"));
            }
            Rvalue::Not(op) => {
                let (_, v) = self.value(m, op);
                let r = self.fresh();
                self.line(format!("{r} = xor i1 {v}, true"));
                let a = self.addr(m, place);
                self.line(format!("store i1 {r}, ptr {a}"));
            }
            Rvalue::Struct(s, ops) if m.p.structs[*s as usize].heap => {
                // A new object on the heap; the value is its address.
                let body = m.body_ty(*s);
                let size = m.body_size_align(*s).0;
                let mut cur = "undef".to_string();
                for (i, op) in ops.iter().enumerate() {
                    let (fty, v) = self.value(m, op);
                    let r = self.fresh();
                    self.line(format!("{r} = insertvalue {body} {cur}, {fty} {v}, {i}"));
                    cur = r;
                }
                if ops.is_empty() {
                    cur = "zeroinitializer".into();
                }
                let obj = self.fresh();
                self.line(format!("{obj} = call ptr @rain_box_alloc(i64 {size})"));
                self.line(format!("store {body} {cur}, ptr {obj}"));
                let a = self.addr(m, place);
                self.line(format!("store ptr {obj}, ptr {a}"));
            }
            Rvalue::Struct(s, ops) => {
                let mut cur = "undef".to_string();
                for (i, op) in ops.iter().enumerate() {
                    let (fty, v) = self.value(m, op);
                    let r = self.fresh();
                    self.line(format!("{r} = insertvalue {lty} {cur}, {fty} {v}, {i}"));
                    cur = r;
                }
                if m.p.structs[*s as usize].finalize.is_some() {
                    let r = self.fresh();
                    self.line(format!(
                        "{r} = insertvalue {lty} {cur}, i8 1, {}",
                        ops.len()
                    ));
                    cur = r;
                }
                if ops.is_empty() && m.p.structs[*s as usize].finalize.is_none() {
                    cur = "zeroinitializer".into();
                }
                let a = self.addr(m, place);
                self.line(format!("store {lty} {cur}, ptr {a}"));
            }
            Rvalue::Concat(ops) => {
                let arr = self.temp_slot(&format!("[{} x ptr]", ops.len().max(1)));
                for (i, op) in ops.iter().enumerate() {
                    let p = self.pointer(m, op);
                    let e = self.fresh();
                    self.line(format!(
                        "{e} = getelementptr inbounds [{} x ptr], ptr {arr}, i64 0, i64 {i}",
                        ops.len().max(1)
                    ));
                    self.line(format!("store ptr {p}, ptr {e}"));
                }
                let a = self.addr(m, place);
                self.line(format!(
                    "call void @rain_str_concat(ptr {a}, ptr {arr}, i64 {})",
                    ops.len()
                ));
            }
            Rvalue::Global(g)
                if !m.dev
                    && let Some(c) = crate::fold::value(m.p, *g, &mut m.folded) =>
            {
                // Known when compiling: no flag to check, nothing to call.
                let (lty, v) = self.const_value(m, &c);
                self.store(m, place, &lty, &v);
            }
            Rvalue::Global(g) => {
                self.set_site(m, span);
                let (_, init) = m.p.globals[*g as usize];
                m.use_fn(init);
                m.decls.entry(format!("global {g}")).or_default();
                let f = &m.p.funcs[init.0 as usize];
                let sym = f.symbol.clone();
                let gty = f.ret.clone();
                let glty = m.ty(&gty);
                // Once, whichever thread gets there first (the lock is
                // recursive: an initializer may read other constants).
                let (done, done1, done2, again) =
                    (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                let have = self.label("have");
                let make = self.label("make");
                let init = self.label("init");
                let unlock = self.label("unlock");
                self.line(format!(
                    "{done} = load atomic i8, ptr @\"{sym}.init\" acquire, align 1"
                ));
                self.line(format!("{done1} = icmp ne i8 {done}, 0"));
                self.line(format!("br i1 {done1}, label %{have}, label %{make}"));
                self.start_block(&make);
                self.line("call void @rain_const_lock()");
                self.line(format!("{again} = load i8, ptr @\"{sym}.init\""));
                self.line(format!("{done2} = icmp ne i8 {again}, 0"));
                self.line(format!("br i1 {done2}, label %{unlock}, label %{init}"));
                self.start_block(&init);
                let old = self.barrier_begin();
                let v = self.fresh();
                self.store_site();
                if m.ret_out(f) {
                    self.line(format!(
                        "call void @\"{sym}\"(i64 %depth1, ptr %stack, ptr @\"{sym}.value\")"
                    ));
                } else {
                    self.line(format!(
                        "{v} = call {glty} @\"{sym}\"(i64 %depth1, ptr %stack)"
                    ));
                    self.line(format!("store {glty} {v}, ptr @\"{sym}.value\""));
                }
                self.line(format!(
                    "store atomic i8 1, ptr @\"{sym}.init\" release, align 1"
                ));
                if m.p.needs_drop(&gty) {
                    let free = m.free_global(&sym, &gty);
                    self.line(format!("call void @rain_at_exit(ptr {free})"));
                }
                self.barrier_end(&old);
                self.line(format!("br label %{unlock}"));
                self.start_block(&unlock);
                self.line("call void @rain_const_unlock()");
                self.line(format!("br label %{have}"));
                self.start_block(&have);
                // Lent (SPEC §1.9): a shallow copy that is never dropped.
                let a = self.addr(m, place);
                if a == format!("@\"{sym}.value\"") {
                    // The local is the global (`global_locals`).
                } else if m.big(&gty) {
                    let size = m.size_align(&gty).0;
                    self.memcpy(&a, &format!("@\"{sym}.value\""), size);
                } else {
                    let v = self.fresh();
                    self.line(format!("{v} = load {glty}, ptr @\"{sym}.value\""));
                    self.line(format!("store {glty} {v}, ptr {a}"));
                }
            }
            // `x.succ` or `x.pred` whose result fits ([`proven::summary`]):
            // made in place, after the call's depth check.
            Rvalue::Call(Callee::Fn(id), args) if self.proven(proven::FITS) => {
                let (t, op, c) = proven::summary(m.p, *id).expect("a summary");
                self.set_site(m, span);
                self.fail_if("%toodeep", "@rain_fail_depth(i32 0)");
                let (bits, signed) = t.int_bits().expect("an integer type");
                let (_, a) = self.value(m, &args[0]);
                let r = self.fresh();
                let (op, flag) = match (op, signed) {
                    ("+", true) => ("add", "nsw"),
                    ("+", false) => ("add", "nuw"),
                    (_, true) => ("sub", "nsw"),
                    (_, false) => ("sub", "nuw"),
                };
                let (_, cv) = self.const_value(m, &Const::Int(c, t));
                self.line(format!("{r} = {op} {flag} i{bits} {a}, {cv}"));
                self.store(m, place, &format!("i{bits}"), &r);
            }
            Rvalue::Call(Callee::Fn(id), args) => {
                self.set_site(m, span);
                self.fail_if("%toodeep", "@rain_fail_depth(i32 0)");
                m.use_fn(*id);
                let callee = &m.p.funcs[id.0 as usize];
                let abi = m.abi(callee);
                let (ret, ptys) = m.signature(callee);
                let sym = callee.symbol.clone();
                let mut vals = vec!["i64 %depth1".to_string(), "ptr %stack".to_string()];
                for (i, op) in args.iter().enumerate() {
                    match abi[i] {
                        Abi::Pointer => {
                            let p = self.read_pointer(m, op, args);
                            vals.push(format!("ptr {p}"));
                        }
                        Abi::Value => {
                            let (_, v) = self.value(m, op);
                            vals.push(format!("{} {v}", ptys[i]));
                        }
                        Abi::Owned => {
                            let p = self.owned_copy(m, op);
                            vals.push(format!("ptr {p}"));
                        }
                    }
                }
                // A big value comes back through a pointer to a slot of
                // ours (not the place itself, which an argument may borrow).
                let out = m.ret_out(callee).then(|| {
                    let rty = m.ty(&callee.ret);
                    let t = self.temp_slot(&rty);
                    vals.push(format!("ptr {t}"));
                    t
                });
                let r = self.fresh();
                // Nothing in a quiet function reads where it was called
                // from. In a loop the store costs more than such a call,
                // which is usually inlined (`Math.min`).
                if m.dev || !rain_mir::quiet(m.p, *id) {
                    self.store_site();
                }
                // A doc example's `# => value`: dev mode compares in the
                // interpreter; natively the runtime compares the text.
                if callee.name.starts_with("rain_doc_expect") && callee.drop == m.drop {
                    // A failed check reports here: publish this frame's depth.
                    self.line("store i64 %depth1, ptr @rain_depth");
                    if callee.name.starts_with("rain_doc_expect_text") {
                        let (a, e) = (self.pointer(m, &args[0]), self.pointer(m, &args[1]));
                        self.line(format!("call void @rain_doc_expect_text(ptr {a}, ptr {e})"));
                    } else {
                        let e = self.pointer(m, &args[1]);
                        self.line(format!("call void @rain_doc_expect_value(ptr {e})"));
                    }
                }
                if let Some(t) = out {
                    self.line(format!("call void @\"{sym}\"({})", vals.join(", ")));
                    let a = self.addr(m, place);
                    let size = m.size_align(&ty).0;
                    self.memcpy(&a, &t, size);
                } else {
                    self.line(format!("{r} = call {ret} @\"{sym}\"({})", vals.join(", ")));
                    let a = self.addr(m, place);
                    self.line(format!("store {ret} {r}, ptr {a}"));
                }
            }
            Rvalue::Call(Callee::Dyn(d, slot), args) => {
                self.set_site(m, span);
                self.fail_if("%toodeep", "@rain_fail_depth(i32 0)");
                let s = m.p.dyns[*d as usize].slots[*slot as usize].clone();
                let abi = m.slot_abi(&s);
                let ret = m.ty(&s.ret);
                let vlty = m.vtable_ty(*d);
                let recv = self.pointer(m, &args[0]);
                let (dp, data, vp, vt, fp, f) = (
                    self.fresh(),
                    self.fresh(),
                    self.fresh(),
                    self.fresh(),
                    self.fresh(),
                    self.fresh(),
                );
                self.line(format!(
                    "{dp} = getelementptr inbounds {{ ptr, ptr }}, ptr {recv}, i32 0, i32 0"
                ));
                self.line(format!("{data} = load ptr, ptr {dp}"));
                self.line(format!(
                    "{vp} = getelementptr inbounds {{ ptr, ptr }}, ptr {recv}, i32 0, i32 1"
                ));
                self.line(format!("{vt} = load ptr, ptr {vp}"));
                self.line(format!(
                    "{fp} = getelementptr inbounds {vlty}, ptr {vt}, i32 0, i32 3, i64 {slot}"
                ));
                self.line(format!("{f} = load ptr, ptr {fp}"));
                let mut vals = vec![
                    "i64 %depth1".to_string(),
                    "ptr %stack".to_string(),
                    format!("ptr {data}"),
                ];
                for (i, op) in args.iter().enumerate().skip(1) {
                    match abi[i] {
                        Abi::Pointer => {
                            let p = self.read_pointer(m, op, args);
                            vals.push(format!("ptr {p}"));
                        }
                        Abi::Value => {
                            let (lty, v) = self.value(m, op);
                            vals.push(format!("{lty} {v}"));
                        }
                        Abi::Owned => unreachable!("interface slots take values or pointers"),
                    }
                }
                let r = self.fresh();
                self.store_site();
                self.line(format!("{r} = call {ret} {f}({})", vals.join(", ")));
                let a = self.addr(m, place);
                self.line(format!("store {ret} {r}, ptr {a}"));
            }
            Rvalue::Call(Callee::DynCatch(d, panic), args) => {
                self.call_catching(m, place, &ty, *d, *panic, args, span);
            }
            Rvalue::Call(Callee::Check, _) => unreachable!("check-only code isn't compiled"),
            Rvalue::Call(Callee::Array(op), args) => self.array_op(m, place, op, args, span),
            Rvalue::Call(Callee::Intrinsic(t, name), args) => {
                self.intrinsic(m, place, *t, name, args, span);
            }
            Rvalue::Call(Callee::Extern(e), args) => {
                let f = m.p.externs[*e as usize].clone();
                // C's view of a type: small integers are widened by the
                // caller (`signext`/`zeroext`), as C expects.
                let c_ty = |m: &Module, t: &Ty| -> String {
                    match t {
                        Ty::Prim(Prim::Bool) => "i1 zeroext".into(),
                        Ty::Prim(Prim::Nil) => "void".into(),
                        Ty::Prim(Prim::String) | Ty::Ptr(_) => "ptr".into(),
                        Ty::Prim(p) => match p.int_bits() {
                            Some((b, true)) if b < 32 => format!("i{b} signext"),
                            Some((b, false)) if b < 32 => format!("i{b} zeroext"),
                            _ => m.ty(t),
                        },
                        other => m.ty(other),
                    }
                };
                let ret = c_ty(m, &f.ret);
                let params: Vec<String> = f.params.iter().map(|t| c_ty(m, t)).collect();
                let name = f.c_name.clone();
                m.decls
                    .entry(format!("c {name}"))
                    .or_insert_with(|| format!("declare {ret} @\"{name}\"({})", params.join(", ")));
                let mut vals = Vec::new();
                let mut cstrs = Vec::new();
                for ((op, pty), t) in args.iter().zip(&params).zip(&f.params) {
                    let v = match (op, t) {
                        // `pointerof(x)` or `array.to_unsafe`.
                        (Operand::RefMut(p), _) => {
                            let a = self.addr(m, p);
                            if let Ty::Array(_) = self.place_ty(m, p) {
                                let (dp, data) = (self.fresh(), self.fresh());
                                self.line(format!(
                                    "{dp} = getelementptr inbounds {STR}, ptr {a}, i32 0, i32 0"
                                ));
                                self.line(format!("{data} = load ptr, ptr {dp}"));
                                data
                            } else {
                                a
                            }
                        }
                        (_, Ty::Prim(Prim::String)) => {
                            let sp = self.pointer(m, op);
                            let c = self.fresh();
                            self.line(format!("{c} = call ptr @rain_str_cstr(ptr {sp})"));
                            cstrs.push(c.clone());
                            c
                        }
                        _ => self.value(m, op).1,
                    };
                    vals.push(format!("{pty} {v}"));
                }
                let call = format!("call {ret} @\"{name}\"({})", vals.join(", "));
                if ret == "void" {
                    self.line(call);
                    let a = self.addr(m, place);
                    self.line(format!("store {{}} zeroinitializer, ptr {a}"));
                } else {
                    let r = self.fresh();
                    self.line(format!("{r} = {call}"));
                    let lty = m.ty(&f.ret);
                    let a = self.addr(m, place);
                    self.line(format!("store {lty} {r}, ptr {a}"));
                }
                for c in cstrs {
                    self.line(format!("call void @rain_cstr_free(ptr {c})"));
                }
            }
            Rvalue::Call(Callee::Ptr(op), args) => {
                let a = self.addr(m, place);
                match *op {
                    "null" => self.line(format!("store ptr null, ptr {a}")),
                    "from_c" => {
                        let (_, p) = self.value(m, &args[0]);
                        self.line(format!("call void @rain_str_from_c(ptr {a}, ptr {p})"));
                    }
                    _ => {
                        let pty = self.operand_ty(m, &args[0]);
                        let elem = match &pty {
                            Ty::Ptr(e) => (**e).clone(),
                            _ => Ty::Prim(Prim::Nil),
                        };
                        let el = m.ty(&elem);
                        let (_, p) = self.value(m, &args[0]);
                        let r = self.fresh();
                        match *op {
                            "null?" => {
                                self.line(format!("{r} = icmp eq ptr {p}, null"));
                                self.line(format!("store i1 {r}, ptr {a}"));
                            }
                            "address" => {
                                self.line(format!("{r} = ptrtoint ptr {p} to i64"));
                                self.line(format!("store i64 {r}, ptr {a}"));
                            }
                            "==" | "!=" => {
                                let (_, q) = self.value(m, &args[1]);
                                let pred = if *op == "==" { "eq" } else { "ne" };
                                self.line(format!("{r} = icmp {pred} ptr {p}, {q}"));
                                self.line(format!("store i1 {r}, ptr {a}"));
                            }
                            "+" => {
                                let (_, n) = self.value(m, &args[1]);
                                self.line(format!("{r} = getelementptr {el}, ptr {p}, i64 {n}"));
                                self.line(format!("store ptr {r}, ptr {a}"));
                            }
                            "value" => {
                                self.line(format!("{r} = load {el}, ptr {p}, align 1"));
                                self.line(format!("store {el} {r}, ptr {a}"));
                            }
                            "[]" => {
                                let (_, n) = self.value(m, &args[1]);
                                let g = self.fresh();
                                self.line(format!("{g} = getelementptr {el}, ptr {p}, i64 {n}"));
                                self.line(format!("{r} = load {el}, ptr {g}, align 1"));
                                self.line(format!("store {el} {r}, ptr {a}"));
                            }
                            "value=" => {
                                let (_, v) = self.value(m, &args[1]);
                                self.line(format!("store {el} {v}, ptr {p}, align 1"));
                                self.line(format!("store {{}} zeroinitializer, ptr {a}"));
                            }
                            "[]=" => {
                                let (_, n) = self.value(m, &args[1]);
                                let (_, v) = self.value(m, &args[2]);
                                let g = self.fresh();
                                self.line(format!("{g} = getelementptr {el}, ptr {p}, i64 {n}"));
                                self.line(format!("store {el} {v}, ptr {g}, align 1"));
                                self.line(format!("store {{}} zeroinitializer, ptr {a}"));
                            }
                            other => unreachable!("unknown Pointer operation {other}"),
                        }
                    }
                }
            }
        }
    }

    // ----- atomics -----

    /// `p.call_catching(args)` (SPEC §7): the proc's call, as a
    /// [`Callee::Dyn`] call, in an `invoke` whose landing pad catches a
    /// panic inside (`catch ptr null`); the result, a union of the proc's
    /// value and the `Panic` struct `panic`, holds one or the other. The
    /// runtime notes the call (`rain_catch_enter`), so a panic inside it
    /// unwinds even on the main fiber, and puts back what it began with
    /// when one is caught (`rain_catch_panic`). With `panic: abort`, a
    /// plain call.
    #[allow(clippy::too_many_arguments)]
    fn call_catching(
        &mut self,
        m: &mut Module,
        place: &Place,
        ty: &Ty,
        d: u32,
        panic: u32,
        args: &[Operand],
        span: Span,
    ) {
        self.set_site(m, span);
        self.fail_if("%toodeep", "@rain_fail_depth(i32 0)");
        let s = m.p.dyns[d as usize].slots[0].clone();
        let abi = m.slot_abi(&s);
        let ret = m.ty(&s.ret);
        let vlty = m.vtable_ty(d);
        let recv = self.pointer(m, &args[0]);
        let (dp, data, vp, vt, fp, f) = (
            self.fresh(),
            self.fresh(),
            self.fresh(),
            self.fresh(),
            self.fresh(),
            self.fresh(),
        );
        self.line(format!(
            "{dp} = getelementptr inbounds {{ ptr, ptr }}, ptr {recv}, i32 0, i32 0"
        ));
        self.line(format!("{data} = load ptr, ptr {dp}"));
        self.line(format!(
            "{vp} = getelementptr inbounds {{ ptr, ptr }}, ptr {recv}, i32 0, i32 1"
        ));
        self.line(format!("{vt} = load ptr, ptr {vp}"));
        self.line(format!(
            "{fp} = getelementptr inbounds {vlty}, ptr {vt}, i32 0, i32 3, i64 0"
        ));
        self.line(format!("{f} = load ptr, ptr {fp}"));
        let mut vals = vec![
            "i64 %depth1".to_string(),
            "ptr %stack".to_string(),
            format!("ptr {data}"),
        ];
        for (i, op) in args.iter().enumerate().skip(1) {
            match abi[i] {
                Abi::Pointer => {
                    let p = self.read_pointer(m, op, args);
                    vals.push(format!("ptr {p}"));
                }
                Abi::Value => {
                    let (lty, v) = self.value(m, op);
                    vals.push(format!("{lty} {v}"));
                }
                Abi::Owned => unreachable!("interface slots take values or pointers"),
            }
        }
        self.store_site();
        let dest = self.addr(m, place);
        let rt = self.temp_slot(&ret);
        let r = self.fresh();
        if !m.unwind {
            self.line(format!("{r} = call {ret} {f}({})", vals.join(", ")));
            self.line(format!("store {ret} {r}, ptr {rt}"));
            self.wrap_into(m, &dest, ty, &s.ret, &rt);
            return;
        }
        self.catches = true;
        let c = self.temp_slot("[8 x i64]");
        self.line(format!("call void @rain_catch_enter(ptr {c})"));
        let (ok, pad, done) = (
            self.label("caught.ok"),
            self.label("caught.pad"),
            self.label("caught.done"),
        );
        self.line(format!(
            "{r} = invoke {ret} {f}({}) to label %{ok} unwind label %{pad}",
            vals.join(", ")
        ));
        self.start_block(&ok);
        self.line(format!("call void @rain_catch_leave(ptr {c})"));
        self.line(format!("store {ret} {r}, ptr {rt}"));
        self.wrap_into(m, &dest, ty, &s.ret, &rt);
        self.line(format!("br label %{done}"));
        self.start_block(&pad);
        let (lp, x) = (self.fresh(), self.fresh());
        self.line(format!("{lp} = landingpad {{ ptr, i32 }} catch ptr null"));
        self.line(format!("{x} = extractvalue {{ ptr, i32 }} {lp}, 0"));
        let pty = Ty::Struct(panic);
        let pv = self.temp_slot(&m.ty(&pty));
        self.line(format!(
            "call void @rain_catch_panic(ptr {x}, ptr {c}, ptr {pv})"
        ));
        self.wrap_into(m, &dest, ty, &pty, &pv);
        self.line(format!("br label %{done}"));
        self.start_block(&done);
    }

    fn atomic_op(&mut self, m: &mut Module, place: &Place, op: &str, args: &[Operand]) {
        let aty = if op == "new" {
            self.place_ty(m, place)
        } else {
            self.operand_ty(m, &args[0])
        };
        let Ty::Atomic(inner) = &aty else {
            unreachable!("not an atomic")
        };
        // A `Bool` is stored as a byte.
        let is_bool = **inner == Ty::Prim(Prim::Bool);
        let st = if is_bool {
            "i8".to_string()
        } else {
            m.ty(inner)
        };
        let align = if is_bool { 1 } else { m.size_align(inner).1 };
        let vlty = m.ty(inner);
        if op == "new" {
            let (_, v) = self.value(m, &args[0]);
            let s = self.widen_atomic(is_bool, &v);
            let a = self.addr(m, place);
            self.line(format!("store {st} {s}, ptr {a}"));
            return;
        }
        let p = self.pointer(m, &args[0]);
        let result = match op {
            "get" => {
                let v = self.fresh();
                self.line(format!(
                    "{v} = load atomic {st}, ptr {p} seq_cst, align {align}"
                ));
                Some(self.narrow_atomic(is_bool, &v))
            }
            "set" => {
                let (_, v) = self.value(m, &args[1]);
                let s = self.widen_atomic(is_bool, &v);
                self.line(format!(
                    "store atomic {st} {s}, ptr {p} seq_cst, align {align}"
                ));
                None
            }
            "add" | "sub" | "swap" => {
                let (_, v) = self.value(m, &args[1]);
                let s = self.widen_atomic(is_bool, &v);
                let rmw = match op {
                    "add" => "add",
                    "sub" => "sub",
                    _ => "xchg",
                };
                let old = self.fresh();
                self.line(format!("{old} = atomicrmw {rmw} ptr {p}, {st} {s} seq_cst"));
                Some(self.narrow_atomic(is_bool, &old))
            }
            "compare_and_set" => {
                let (_, e) = self.value(m, &args[1]);
                let (_, n) = self.value(m, &args[2]);
                let e = self.widen_atomic(is_bool, &e);
                let n = self.widen_atomic(is_bool, &n);
                let (pair, ok) = (self.fresh(), self.fresh());
                self.line(format!(
                    "{pair} = cmpxchg ptr {p}, {st} {e}, {st} {n} seq_cst seq_cst"
                ));
                self.line(format!("{ok} = extractvalue {{ {st}, i1 }} {pair}, 1"));
                let a = self.addr(m, place);
                self.line(format!("store i1 {ok}, ptr {a}"));
                return;
            }
            other => unreachable!("unknown Atomic op {other}"),
        };
        let a = self.addr(m, place);
        match result {
            Some(v) => self.line(format!("store {vlty} {v}, ptr {a}")),
            None => self.line(format!("store {{}} zeroinitializer, ptr {a}")),
        }
    }

    /// An atomic's value as stored (a `Bool` widened to a byte).
    fn widen_atomic(&mut self, is_bool: bool, v: &str) -> String {
        if !is_bool {
            return v.to_string();
        }
        let z = self.fresh();
        self.line(format!("{z} = zext i1 {v} to i8"));
        z
    }

    fn narrow_atomic(&mut self, is_bool: bool, v: &str) -> String {
        if !is_bool {
            return v.to_string();
        }
        let t = self.fresh();
        self.line(format!("{t} = trunc i8 {v} to i1"));
        t
    }

    // ----- shared values -----

    fn shared_op(&mut self, m: &mut Module, place: &Place, op: &str, arg: &Operand) {
        if op == "new" {
            let Ty::Shared(t) = self.place_ty(m, place) else {
                unreachable!("Shared.new gives a Shared")
            };
            let (block, size) = m.shared_block(&t);
            let (vlty, v) = self.value(m, arg);
            let b = self.fresh();
            self.line(format!("{b} = call ptr @rain_box_alloc(i64 {size})"));
            for (i, init) in [(0, 1), (1, 1), (2, 0)] {
                let f = self.fresh();
                self.line(format!(
                    "{f} = getelementptr inbounds {block}, ptr {b}, i32 0, i32 {i}"
                ));
                self.line(format!("store i64 {init}, ptr {f}"));
            }
            let vp = self.fresh();
            self.line(format!(
                "{vp} = getelementptr inbounds {block}, ptr {b}, i32 0, i32 3"
            ));
            if vlty != "{}" {
                self.line(format!("store {vlty} {v}, ptr {vp}"));
            }
            let a = self.addr(m, place);
            self.line(format!("store ptr {b}, ptr {a}"));
            return;
        }
        let (_, h) = self.value(m, arg);
        match op {
            // Poisoning (SPEC §9): a bit of the block's borrow flag.
            "poisoned?" => {
                let (r, b) = (self.fresh(), self.fresh());
                self.line(format!("{r} = call i32 @rain_shared_poisoned(ptr {h})"));
                self.line(format!("{b} = icmp ne i32 {r}, 0"));
                let a = self.addr(m, place);
                self.line(format!("store i1 {b}, ptr {a}"));
            }
            "clear_poison" => {
                self.line(format!("call void @rain_shared_clear_poison(ptr {h})"));
                let a = self.addr(m, place);
                self.line(format!("store {{}} zeroinitializer, ptr {a}"));
            }
            "share" | "weak" => {
                let field = if op == "share" { 0 } else { 1 };
                let fp = self.fresh();
                self.line(format!(
                    "{fp} = getelementptr inbounds {{ i64, i64, i64 }}, ptr {h}, i32 0, i32 {field}"
                ));
                let old = self.fresh();
                self.line(format!("{old} = atomicrmw add ptr {fp}, i64 1 seq_cst"));
                let a = self.addr(m, place);
                self.line(format!("store ptr {h}, ptr {a}"));
            }
            "upgrade" => {
                // `Shared(T)?`: the handle if a strong one is left, else nil.
                let dest = self.place_ty(m, place);
                let Ty::Union(ms) = &dest else {
                    unreachable!("upgrade gives a Shared(T)?")
                };
                let some = ms
                    .iter()
                    .position(|t| matches!(t, Ty::Shared(_)))
                    .unwrap_or(0);
                let none = ms
                    .iter()
                    .position(|t| *t == Ty::Prim(Prim::Nil))
                    .unwrap_or(1);
                let ulty = m.ty(&dest);
                let fp = self.fresh();
                self.line(format!(
                    "{fp} = getelementptr inbounds {{ i64, i64, i64 }}, ptr {h}, i32 0, i32 0"
                ));
                let strong = self.fresh();
                self.line(format!(
                    "{strong} = load atomic i64, ptr {fp} seq_cst, align 8"
                ));
                let alive = self.fresh();
                self.line(format!("{alive} = icmp sgt i64 {strong}, 0"));
                let (yes, no, join) = (
                    self.label("alive"),
                    self.label("gone"),
                    self.label("upgraded"),
                );
                self.line(format!("br i1 {alive}, label %{yes}, label %{no}"));
                let a = self.addr(m, place);
                self.start_block(&yes);
                let old = self.fresh();
                self.line(format!("{old} = atomicrmw add ptr {fp}, i64 1 seq_cst"));
                let (tp, pp) = (self.fresh(), self.fresh());
                self.line(format!(
                    "{tp} = getelementptr inbounds {ulty}, ptr {a}, i32 0, i32 0"
                ));
                self.line(format!("store i32 {some}, ptr {tp}"));
                self.line(format!(
                    "{pp} = getelementptr inbounds {ulty}, ptr {a}, i32 0, i32 1"
                ));
                self.line(format!("store ptr {h}, ptr {pp}"));
                self.line(format!("br label %{join}"));
                self.start_block(&no);
                let tp2 = self.fresh();
                self.line(format!(
                    "{tp2} = getelementptr inbounds {ulty}, ptr {a}, i32 0, i32 0"
                ));
                self.line(format!("store i32 {none}, ptr {tp2}"));
                self.line(format!("br label %{join}"));
                self.start_block(&join);
            }
            other => unreachable!("unknown Shared op {other}"),
        }
    }

    // ----- arrays -----

    fn array_len(&mut self, p: &str) -> String {
        let lp = self.fresh();
        let len = self.fresh();
        self.line(format!(
            "{lp} = getelementptr inbounds {STR}, ptr {p}, i32 0, i32 1"
        ));
        self.line(format!("{len} = load i64, ptr {lp}{HEADER}"));
        len
    }

    /// Makes room for one more element. The runtime is called only when
    /// the array is full, so a push in a loop stays a load, a compare and
    /// a store.
    fn reserve_one(&mut self, p: &str, size: u64) {
        let len = self.array_len(p);
        let cp = self.fresh();
        let cap = self.fresh();
        let full = self.fresh();
        self.line(format!(
            "{cp} = getelementptr inbounds {STR}, ptr {p}, i32 0, i32 2"
        ));
        self.line(format!("{cap} = load i64, ptr {cp}{HEADER}"));
        self.line(format!("{full} = icmp eq i64 {len}, {cap}"));
        let rare = self.fresh();
        self.line(format!(
            "{rare} = call i1 @llvm.expect.i1(i1 {full}, i1 false)"
        ));
        let grow = self.label("grow");
        let done = self.label("grown");
        self.line(format!("br i1 {rare}, label %{grow}, label %{done}"));
        self.start_block(&grow);
        self.line(format!(
            "call void @rain_array_reserve(ptr {p}, i64 {size}, i64 1)"
        ));
        self.line(format!("br label %{done}"));
        self.start_block(&done);
    }

    /// Whether `0 <= i < len` (`<=` with `end_ok`).
    fn in_range(&mut self, i: &str, len: &str, end_ok: bool) -> String {
        let lo = self.fresh();
        let hi = self.fresh();
        let ok = self.fresh();
        self.line(format!("{lo} = icmp sge i64 {i}, 0"));
        let pred = if end_ok { "sle" } else { "slt" };
        self.line(format!("{hi} = icmp {pred} i64 {i}, {len}"));
        self.line(format!("{ok} = and i1 {lo}, {hi}"));
        ok
    }

    /// How many elements the array at `p` (of type `aty`) holds: an
    /// `Array`'s length, or a `StaticArray`'s `N`.
    fn index_len(&mut self, p: &str, aty: &Ty) -> String {
        match aty {
            Ty::StaticArray(_, n) => n.expect("a known size").to_string(),
            _ => self.array_len(p),
        }
    }

    /// The address of element `i` of the array at `p` (of type `aty`).
    fn index_ptr(&mut self, m: &Module, p: &str, aty: &Ty, i: &str) -> String {
        match aty {
            Ty::StaticArray(..) => self.static_elem_ptr(m, p, aty, i),
            Ty::Array(e) => self.elem_ptr(m, p, e, i),
            _ => unreachable!("indexing a non-array"),
        }
    }

    /// The address of element `i` of the `StaticArray` at `p`.
    fn static_elem_ptr(&mut self, m: &Module, p: &str, aty: &Ty, i: &str) -> String {
        let lty = m.ty(aty);
        let ep = self.fresh();
        self.line(format!(
            "{ep} = getelementptr inbounds {lty}, ptr {p}, i64 0, i64 {i}"
        ));
        ep
    }

    fn elem_ptr(&mut self, m: &Module, p: &str, elem: &Ty, i: &str) -> String {
        let elty = m.ty(elem);
        let bp = self.fresh();
        let buf = self.fresh();
        let ep = self.fresh();
        self.line(format!(
            "{bp} = getelementptr inbounds {STR}, ptr {p}, i32 0, i32 0"
        ));
        self.line(format!("{buf} = load ptr, ptr {bp}{HEADER}"));
        self.line(format!(
            "{ep} = getelementptr inbounds {elty}, ptr {buf}, i64 {i}"
        ));
        ep
    }

    /// The address of field `field` of the struct at `ep` (of type `elem`,
    /// not a class), or `ep` itself without one.
    fn elem_field(&mut self, m: &Module, elem: &Ty, ep: String, field: Option<u32>) -> String {
        let Some(f) = field else { return ep };
        debug_assert!(matches!(elem, Ty::Struct(s) if !m.p.structs[*s as usize].heap));
        let lty = m.ty(elem);
        let v = self.fresh();
        self.line(format!(
            "{v} = getelementptr inbounds {lty}, ptr {ep}, i32 0, i32 {f}"
        ));
        v
    }

    /// Stores the value at `src` (of type `elem`) into union `dest` of
    /// type `dlty` as the member of that type; a union value is re-tagged
    /// by its member types.
    fn wrap_into(&mut self, m: &mut Module, dest: &str, dty: &Ty, elem: &Ty, src: &str) {
        // `T?` with `T` a `Nil` is `Nil`, which has nothing to store.
        let Ty::Union(ms) = dty else { return };
        let dlty = m.ty(dty);
        let tp = self.fresh();
        self.line(format!(
            "{tp} = getelementptr inbounds {dlty}, ptr {dest}, i32 0, i32 0"
        ));
        let pp = self.fresh();
        self.line(format!(
            "{pp} = getelementptr inbounds {dlty}, ptr {dest}, i32 0, i32 1"
        ));
        // A whole member of the result (an enum inside `E?`) is stored as
        // it is; only a union element that isn't one is re-tagged.
        match elem {
            Ty::Union(ems) if !ms.contains(elem) => {
                let elty = m.ty(elem);
                let stp = self.fresh();
                let stag = self.fresh();
                self.line(format!(
                    "{stp} = getelementptr inbounds {elty}, ptr {src}, i32 0, i32 0"
                ));
                self.line(format!("{stag} = load i32, ptr {stp}"));
                let mut tag = "0".to_string();
                for (k, em) in ems.iter().enumerate() {
                    let j = ms.iter().position(|x| x == em).unwrap_or(0);
                    let is = self.fresh();
                    let sel = self.fresh();
                    self.line(format!("{is} = icmp eq i32 {stag}, {k}"));
                    self.line(format!("{sel} = select i1 {is}, i32 {j}, i32 {tag}"));
                    tag = sel;
                }
                self.line(format!("store i32 {tag}, ptr {tp}"));
                let words = m.payload_words(elem);
                let spp = self.fresh();
                let pv = self.fresh();
                self.line(format!(
                    "{spp} = getelementptr inbounds {elty}, ptr {src}, i32 0, i32 1"
                ));
                self.line(format!("{pv} = load [{words} x i64], ptr {spp}"));
                self.line(format!("store [{words} x i64] {pv}, ptr {pp}"));
            }
            _ => {
                let j = ms.iter().position(|x| x == elem).unwrap_or(0);
                self.line(format!("store i32 {j}, ptr {tp}"));
                let elty = m.ty(elem);
                if elty != "{}" {
                    let v = self.fresh();
                    self.line(format!("{v} = load {elty}, ptr {src}"));
                    self.line(format!("store {elty} {v}, ptr {pp}"));
                }
            }
        }
    }

    /// Stores nil into a nilable union (nothing, for a plain `Nil`).
    fn store_nil(&mut self, m: &mut Module, dest: &str, dty: &Ty) {
        let Ty::Union(ms) = dty else { return };
        let dlty = m.ty(dty);
        let j = ms
            .iter()
            .position(|x| *x == Ty::Prim(Prim::Nil))
            .unwrap_or(0);
        let tp = self.fresh();
        self.line(format!(
            "{tp} = getelementptr inbounds {dlty}, ptr {dest}, i32 0, i32 0"
        ));
        self.line(format!("store i32 {j}, ptr {tp}"));
    }

    fn array_op(&mut self, m: &mut Module, place: &Place, op: &str, args: &[Operand], span: Span) {
        let aty = self.operand_ty(m, &args[0]);
        let Ty::Array(elem) = aty else {
            unreachable!("array op on a non-array")
        };
        let elty = m.ty(&elem);
        let size = m.size_align(&elem).0;
        let p = self.pointer(m, &args[0]);
        let dty = self.place_ty(m, place);
        match op {
            "size" => {
                let len = self.array_len(&p);
                let d = self.addr(m, place);
                self.line(format!("store i64 {len}, ptr {d}"));
            }
            "push!" => {
                let (vty, v) = self.value(m, &args[1]);
                self.reserve_one(&p, size);
                let len = self.array_len(&p);
                let ep = self.elem_ptr(m, &p, &elem, &len);
                if vty != "{}" {
                    let tag = element_tag(&elem);
                    self.line(format!("store {vty} {v}, ptr {ep}{tag}"));
                }
                let n = self.fresh();
                let lp = self.fresh();
                self.line(format!("{n} = add i64 {len}, 1"));
                self.line(format!(
                    "{lp} = getelementptr inbounds {STR}, ptr {p}, i32 0, i32 1"
                ));
                self.line(format!("store i64 {n}, ptr {lp}{HEADER}"));
            }
            "[]=" => {
                self.set_site(m, span);
                let (_, i) = self.value(m, &args[1]);
                let (vty, v) = self.value(m, &args[2]);
                if !self.proven(proven::IN_BOUNDS) {
                    let len = self.array_len(&p);
                    let ok = self.in_range(&i, &len, false);
                    let bad = self.fresh();
                    self.line(format!("{bad} = xor i1 {ok}, true"));
                    self.fail_if(&bad, &format!("@rain_fail_index(i64 {i}, i64 {len})"));
                }
                let ep = self.elem_ptr(m, &p, &elem, &i);
                if m.p.needs_drop(&elem) {
                    let h = m.drop_helper(&elem);
                    self.publish_depth(m, &elem);
                    self.line(format!("call void {h}(ptr {ep})"));
                }
                if vty != "{}" {
                    let tag = element_tag(&elem);
                    self.line(format!("store {vty} {v}, ptr {ep}{tag}"));
                }
            }
            "insert!" => {
                self.set_site(m, span);
                let (_, i) = self.value(m, &args[1]);
                let (vty, v) = self.value(m, &args[2]);
                let len = self.array_len(&p);
                let ok = self.in_range(&i, &len, true);
                let bad = self.fresh();
                self.line(format!("{bad} = xor i1 {ok}, true"));
                self.fail_if(&bad, &format!("@rain_fail_index(i64 {i}, i64 {len})"));
                self.line(format!(
                    "call void @rain_array_reserve(ptr {p}, i64 {size}, i64 1)"
                ));
                self.line(format!(
                    "call void @rain_array_open_gap(ptr {p}, i64 {size}, i64 {i})"
                ));
                let ep = self.elem_ptr(m, &p, &elem, &i);
                if vty != "{}" {
                    self.line(format!("store {vty} {v}, ptr {ep}"));
                }
            }
            "swap!" => {
                self.set_site(m, span);
                let (_, i) = self.value(m, &args[1]);
                let (_, j) = self.value(m, &args[2]);
                let len = self.array_len(&p);
                for k in [&i, &j] {
                    let ok = self.in_range(k, &len, false);
                    let bad = self.fresh();
                    self.line(format!("{bad} = xor i1 {ok}, true"));
                    self.fail_if(&bad, &format!("@rain_fail_index(i64 {k}, i64 {len})"));
                }
                if elty != "{}" {
                    let ei = self.elem_ptr(m, &p, &elem, &i);
                    let ej = self.elem_ptr(m, &p, &elem, &j);
                    let (a, b) = (self.fresh(), self.fresh());
                    let tag = element_tag(&elem);
                    self.line(format!("{a} = load {elty}, ptr {ei}{tag}"));
                    self.line(format!("{b} = load {elty}, ptr {ej}{tag}"));
                    self.line(format!("store {elty} {b}, ptr {ei}{tag}"));
                    self.line(format!("store {elty} {a}, ptr {ej}{tag}"));
                }
                let d = self.addr(m, place);
                self.line(format!("store {{}} zeroinitializer, ptr {d}"));
            }
            "delete_at!" => {
                self.set_site(m, span);
                let (_, i) = self.value(m, &args[1]);
                let len = self.array_len(&p);
                let ok = self.in_range(&i, &len, false);
                let bad = self.fresh();
                self.line(format!("{bad} = xor i1 {ok}, true"));
                self.fail_if(&bad, &format!("@rain_fail_index(i64 {i}, i64 {len})"));
                let ep = self.elem_ptr(m, &p, &elem, &i);
                let d = self.addr(m, place);
                if elty != "{}" {
                    let v = self.fresh();
                    self.line(format!("{v} = load {elty}, ptr {ep}"));
                    self.line(format!("store {elty} {v}, ptr {d}"));
                }
                self.line(format!(
                    "call void @rain_array_close_gap(ptr {p}, i64 {size}, i64 {i})"
                ));
            }
            "pop!" => {
                let len = self.array_len(&p);
                let some = self.fresh();
                self.line(format!("{some} = icmp sgt i64 {len}, 0"));
                let d = self.addr(m, place);
                let yes = self.label("pop");
                let no = self.label("empty");
                let join = self.label("join");
                self.line(format!("br i1 {some}, label %{yes}, label %{no}"));
                self.start_block(&yes);
                let last = self.fresh();
                self.line(format!("{last} = sub i64 {len}, 1"));
                let ep = self.elem_ptr(m, &p, &elem, &last);
                self.wrap_into(m, &d, &dty, &elem, &ep);
                let lp = self.fresh();
                self.line(format!(
                    "{lp} = getelementptr inbounds {STR}, ptr {p}, i32 0, i32 1"
                ));
                self.line(format!("store i64 {last}, ptr {lp}"));
                self.line(format!("br label %{join}"));
                self.start_block(&no);
                self.store_nil(m, &d, &dty);
                self.line(format!("br label %{join}"));
                self.start_block(&join);
            }
            "clear!" => {
                self.set_site(m, span);
                if m.p.needs_drop(&elem) {
                    let h = m.drop_helper(&elem);
                    self.publish_depth(m, &elem);
                    let i = self.temp_slot("i64");
                    self.line(format!("store i64 0, ptr {i}"));
                    let head = self.label("head");
                    let body = self.label("body");
                    let done = self.label("done");
                    self.line(format!("br label %{head}"));
                    self.start_block(&head);
                    let iv = self.fresh();
                    self.line(format!("{iv} = load i64, ptr {i}"));
                    let len = self.array_len(&p);
                    let more = self.fresh();
                    self.line(format!("{more} = icmp slt i64 {iv}, {len}"));
                    self.line(format!("br i1 {more}, label %{body}, label %{done}"));
                    self.start_block(&body);
                    let ep = self.elem_ptr(m, &p, &elem, &iv);
                    self.line(format!("call void {h}(ptr {ep})"));
                    let nx = self.fresh();
                    self.line(format!("{nx} = add i64 {iv}, 1"));
                    self.line(format!("store i64 {nx}, ptr {i}"));
                    self.line(format!("br label %{head}"));
                    self.start_block(&done);
                }
                let lp = self.fresh();
                self.line(format!(
                    "{lp} = getelementptr inbounds {STR}, ptr {p}, i32 0, i32 1"
                ));
                self.line("store i64 0, ptr ".to_string() + &lp);
            }
            "resize!" => {
                // Copy elements only (E0314): new slots get the value's bytes.
                self.set_site(m, span);
                let (_, n) = self.value(m, &args[1]);
                let len = self.array_len(&p);
                let neg = self.fresh();
                self.line(format!("{neg} = icmp slt i64 {n}, 0"));
                self.fail_if(&neg, &format!("@rain_fail_index(i64 {n}, i64 {len})"));
                let (vty, v) = self.value(m, &args[2]);
                let slot = self.temp_slot(&elty);
                if vty != "{}" {
                    self.line(format!("store {vty} {v}, ptr {slot}"));
                }
                self.line(format!(
                    "call void @rain_array_resize(ptr {p}, i64 {size}, i64 {n}, ptr {slot})"
                ));
            }
            "concat!" => {
                let (vty, v) = self.value(m, &args[1]);
                let slot = self.temp_slot(&vty);
                self.line(format!("store {vty} {v}, ptr {slot}"));
                self.line(format!(
                    "call void @rain_array_concat(ptr {p}, i64 {size}, ptr {slot})"
                ));
            }
            "append_copies!" => {
                // Copy elements only, and a range the caller checked.
                let from = self.pointer(m, &args[1]);
                let (_, start) = self.value(m, &args[2]);
                let (_, n) = self.value(m, &args[3]);
                let ep = self.elem_ptr(m, &from, &elem, &start);
                self.line(format!(
                    "call void @rain_array_append(ptr {p}, i64 {size}, ptr {ep}, i64 {n})"
                ));
            }
            "wipe!" => {
                // Numbers, `Bool` or `Char` only (E0315). Volatile, so it
                // stays when the array is freed right after (a dead store
                // otherwise, which LLVM removes); the whole buffer, the
                // room past `len` included.
                let bp = self.fresh();
                let buf = self.fresh();
                let cp = self.fresh();
                let cap = self.fresh();
                let n = self.fresh();
                self.line(format!(
                    "{bp} = getelementptr inbounds {STR}, ptr {p}, i32 0, i32 0"
                ));
                self.line(format!("{buf} = load ptr, ptr {bp}{HEADER}"));
                self.line(format!(
                    "{cp} = getelementptr inbounds {STR}, ptr {p}, i32 0, i32 2"
                ));
                self.line(format!("{cap} = load i64, ptr {cp}{HEADER}"));
                self.line(format!("{n} = mul i64 {cap}, {size}"));
                self.line(format!(
                    "call void @llvm.memset.p0.i64(ptr {buf}, i8 0, i64 {n}, i1 true)"
                ));
            }
            other => unreachable!("unknown Array op {other}"),
        }
    }

    // ----- intrinsics -----

    fn intrinsic(
        &mut self,
        m: &mut Module,
        place: &Place,
        t: Prim,
        name: &str,
        args: &[Operand],
        span: Span,
    ) {
        match t {
            Prim::Float64 | Prim::Float32 => self.float_op(m, place, t, name, args, span),
            Prim::Int8
            | Prim::Int16
            | Prim::Int32
            | Prim::Int64
            | Prim::UInt8
            | Prim::UInt16
            | Prim::UInt32
            | Prim::UInt64 => self.int_op(m, place, t, name, args, span),
            Prim::Bool => {
                let (_, a) = self.value(m, &args[0]);
                let (_, b) = self.value(m, &args[1]);
                let pred = if name == "==" { "eq" } else { "ne" };
                let r = self.fresh();
                self.line(format!("{r} = icmp {pred} i1 {a}, {b}"));
                self.store(m, place, "i1", &r);
            }
            Prim::Char => {
                let (_, a) = self.value(m, &args[0]);
                match name {
                    "ord" => self.store(m, place, "i32", &a),
                    "upcase" | "downcase" => {
                        let up = i32::from(name == "upcase");
                        let r = self.fresh();
                        self.line(format!("{r} = call i32 @rain_char_case(i32 {a}, i32 {up})"));
                        self.store(m, place, "i32", &r);
                    }
                    "lowercase?" | "uppercase?" | "letter?" | "number?" => {
                        let which = match name {
                            "lowercase?" => 0,
                            "uppercase?" => 1,
                            "letter?" => 2,
                            _ => 3,
                        };
                        let (r, b) = (self.fresh(), self.fresh());
                        self.line(format!(
                            "{r} = call i32 @rain_char_prop(i32 {a}, i32 {which})"
                        ));
                        self.line(format!("{b} = icmp ne i32 {r}, 0"));
                        self.store(m, place, "i1", &b);
                    }
                    "to_s" => {
                        let d = self.addr(m, place);
                        self.line(format!("call void @rain_char_to_s(ptr {d}, i32 {a})"));
                    }
                    cmp => {
                        let (_, b) = self.value(m, &args[1]);
                        let pred = icmp_pred(cmp, true);
                        let r = self.fresh();
                        self.line(format!("{r} = icmp {pred} i32 {a}, {b}"));
                        self.store(m, place, "i1", &r);
                    }
                }
            }
            Prim::String => self.string_op(m, place, name, args, span),
            Prim::Nil => unreachable!("no Nil intrinsics"),
        }
    }

    fn store(&mut self, m: &Module, place: &Place, lty: &str, v: &str) {
        let a = self.addr(m, place);
        let tag = place_tag(place, &self.place_ty(m, place));
        self.line(format!("store {lty} {v}, ptr {a}{tag}"));
    }

    /// An integer of `bits` bits widened to `i64` (sign- or zero-extended).
    fn ext64(&mut self, bits: u32, signed: bool, v: &str) -> String {
        if bits == 64 {
            return v.to_string();
        }
        let r = self.fresh();
        let op = if signed { "sext" } else { "zext" };
        self.line(format!("{r} = {op} i{bits} {v} to i64"));
        r
    }

    /// An `i64` result of a runtime helper, narrowed to `bits` bits.
    fn store_narrow(&mut self, m: &mut Module, place: &Place, bits: u32, v: &str) {
        if bits == 64 {
            self.store(m, place, "i64", v);
        } else {
            let r = self.fresh();
            self.line(format!("{r} = trunc i64 {v} to i{bits}"));
            self.store(m, place, &format!("i{bits}"), &r);
        }
    }

    /// Stores integer `v` of type `t` into the `T?` at `place`, or nil
    /// there when `nil_if` (an `i1`) is true.
    fn store_or_nil(&mut self, m: &mut Module, place: &Place, t: Prim, v: &str, nil_if: &str) {
        let dty = self.place_ty(m, place);
        let Ty::Union(ms) = &dty else {
            unreachable!("a checked operation's result is nilable")
        };
        let at = |x: &Ty| ms.iter().position(|y| y == x).unwrap_or(0);
        let (ji, jn) = (at(&Ty::Prim(t)), at(&Ty::Prim(Prim::Nil)));
        let dlty = m.ty(&dty);
        let d = self.addr(m, place);
        let (tag, tp, pp) = (self.fresh(), self.fresh(), self.fresh());
        self.line(format!("{tag} = select i1 {nil_if}, i32 {jn}, i32 {ji}"));
        self.line(format!(
            "{tp} = getelementptr inbounds {dlty}, ptr {d}, i32 0, i32 0"
        ));
        self.line(format!("store i32 {tag}, ptr {tp}"));
        self.line(format!(
            "{pp} = getelementptr inbounds {dlty}, ptr {d}, i32 0, i32 1"
        ));
        let it = m.ty(&Ty::Prim(t));
        self.line(format!("store {it} {v}, ptr {pp}"));
    }

    /// `a // b` (`div`) or `a % b`, rounding down as Rain does, for a `b`
    /// that isn't 0 (and, for a signed `//`, not -1 with `a` the smallest
    /// value): no checks. The same instructions as `//` and `%` after
    /// their checks.
    fn floor_div_rem(&mut self, it: &str, signed: bool, div: bool, a: &str, b: &str) -> String {
        let r = self.fresh();
        if !signed {
            let op = if div { "udiv" } else { "urem" };
            self.line(format!("{r} = {op} {it} {a}, {b}"));
            return r;
        }
        // `srem` of the smallest value by -1 is undefined in LLVM: -1
        // divides by 1 instead, and `//` negates.
        let (neg1, safe_b, rem, rem_nz) = (self.fresh(), self.fresh(), self.fresh(), self.fresh());
        self.line(format!("{neg1} = icmp eq {it} {b}, -1"));
        self.line(format!("{safe_b} = select i1 {neg1}, {it} 1, {it} {b}"));
        self.line(format!("{rem} = srem {it} {a}, {safe_b}"));
        self.line(format!("{rem_nz} = icmp ne {it} {rem}, 0"));
        let (xn, bn, diff, adj) = (self.fresh(), self.fresh(), self.fresh(), self.fresh());
        self.line(format!("{bn} = icmp slt {it} {b}, 0"));
        if div {
            let (q0, negq, q, q1) = (self.fresh(), self.fresh(), self.fresh(), self.fresh());
            self.line(format!("{q0} = sdiv {it} {a}, {safe_b}"));
            self.line(format!("{negq} = sub {it} 0, {a}"));
            self.line(format!("{q} = select i1 {neg1}, {it} {negq}, {it} {q0}"));
            self.line(format!("{xn} = icmp slt {it} {a}, 0"));
            self.line(format!("{diff} = xor i1 {xn}, {bn}"));
            self.line(format!("{adj} = and i1 {rem_nz}, {diff}"));
            self.line(format!("{q1} = sub {it} {q}, 1"));
            self.line(format!("{r} = select i1 {adj}, {it} {q1}, {it} {q}"));
        } else {
            let r1 = self.fresh();
            self.line(format!("{xn} = icmp slt {it} {rem}, 0"));
            self.line(format!("{diff} = xor i1 {xn}, {bn}"));
            self.line(format!("{adj} = and i1 {rem_nz}, {diff}"));
            self.line(format!("{r1} = add {it} {rem}, {b}"));
            self.line(format!("{r} = select i1 {adj}, {it} {r1}, {it} {rem}"));
        }
        r
    }

    fn int_op(
        &mut self,
        m: &mut Module,
        place: &Place,
        t: Prim,
        name: &str,
        args: &[Operand],
        span: Span,
    ) {
        let (bits, signed) = t.int_bits().expect("an integer type");
        // The runtime's code for the type: its width, plus 256 if unsigned.
        let code = bits + if signed { 0 } else { 256 };
        let it = format!("i{bits}");
        let (min, _) = t.int_range().expect("an integer type");
        let (_, a) = self.value(m, &args[0]);
        let b = if args.len() > 1 {
            Some(self.value(m, &args[1]).1)
        } else {
            None
        };
        let na = self.operand_name(m, &args[0]);
        let nb = args
            .get(1)
            .map_or("null".to_string(), |o| self.operand_name(m, o));
        let fail_int = |g: &mut Self, m: &mut Module, kind: u32, op: &str, a: &str, b: &str| {
            let opc = m.cstr(op);
            let a64 = g.ext64(bits, signed, a);
            let b64 = g.ext64(bits, signed, b);
            format!(
                "@rain_fail_int(i32 {kind}, i32 {code}, ptr {opc}, i64 {a64}, i64 {b64}, ptr {na}, ptr {nb})"
            )
        };
        let su = if signed { 's' } else { 'u' };
        let r = self.fresh();
        match (name, &b) {
            // The MIR shows it fits ([`proven`]): no check.
            ("+" | "-" | "*", Some(b)) if self.proven(proven::FITS) => {
                let op = match name {
                    "+" => "add",
                    "-" => "sub",
                    _ => "mul",
                };
                let flag = if signed { "nsw" } else { "nuw" };
                self.line(format!("{r} = {op} {flag} {it} {a}, {b}"));
                self.store(m, place, &it, &r);
            }
            ("+" | "-" | "*", Some(b)) => {
                self.set_site(m, span);
                let op = match name {
                    "+" => "add",
                    "-" => "sub",
                    _ => "mul",
                };
                let pair = self.fresh();
                self.line(format!(
                    "{pair} = call {{ {it}, i1 }} @llvm.{su}{op}.with.overflow.{it}({it} {a}, {it} {b})"
                ));
                let ovf = self.fresh();
                self.line(format!("{ovf} = extractvalue {{ {it}, i1 }} {pair}, 1"));
                self.line(format!("{r} = extractvalue {{ {it}, i1 }} {pair}, 0"));
                let ok = self.fail_branch(&ovf);
                // For `+` and `-` the report's left operand is recomputed
                // from the wrapped result (exact: `(a + b) - b == a`), so
                // `a` needn't stay live past the operation and a loop's
                // `total += x` updates the total in place.
                let left = match op {
                    "add" | "sub" => {
                        let back = if op == "add" { "sub" } else { "add" };
                        let la = self.fresh();
                        self.line(format!("{la} = {back} {it} {r}, {b}"));
                        la
                    }
                    _ => a.clone(),
                };
                let call = fail_int(self, m, 0, name, &left, b);
                self.fail_end(&ok, &call);
                self.store(m, place, &it, &r);
            }
            // Arithmetic that can't panic (SPEC §4): nil when it doesn't
            // fit, or clamped to the type's range.
            (
                "checked_add" | "checked_sub" | "checked_mul" | "saturating_add" | "saturating_sub"
                | "saturating_mul",
                Some(b),
            ) => {
                let op = &name[name.len() - 3..];
                let pair = self.fresh();
                self.line(format!(
                    "{pair} = call {{ {it}, i1 }} @llvm.{su}{op}.with.overflow.{it}({it} {a}, {it} {b})"
                ));
                let ovf = self.fresh();
                self.line(format!("{ovf} = extractvalue {{ {it}, i1 }} {pair}, 1"));
                self.line(format!("{r} = extractvalue {{ {it}, i1 }} {pair}, 0"));
                if name.starts_with("checked_") {
                    self.store_or_nil(m, place, t, &r, &ovf);
                } else {
                    // Where it overflowed: unsigned, past the top unless it
                    // subtracted; signed, past the end of the true result's
                    // sign (`a`'s for + and -, the operands' for *).
                    let (_, max) = t.int_range().expect("an integer type");
                    let limit = if signed {
                        let neg = self.fresh();
                        if op == "mul" {
                            let x = self.fresh();
                            self.line(format!("{x} = xor {it} {a}, {b}"));
                            self.line(format!("{neg} = icmp slt {it} {x}, 0"));
                        } else {
                            self.line(format!("{neg} = icmp slt {it} {a}, 0"));
                        }
                        let l = self.fresh();
                        self.line(format!("{l} = select i1 {neg}, {it} {min}, {it} {max}"));
                        l
                    } else if op == "sub" {
                        "0".to_string()
                    } else {
                        "-1".to_string()
                    };
                    let s = self.fresh();
                    self.line(format!("{s} = select i1 {ovf}, {it} {limit}, {it} {r}"));
                    self.store(m, place, &it, &s);
                }
            }
            ("checked_div" | "checked_rem", Some(b)) => {
                let zero = self.fresh();
                self.line(format!("{zero} = icmp eq {it} {b}, 0"));
                let bad = if signed && name == "checked_div" {
                    let (is_min, neg1, both, bad) =
                        (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                    self.line(format!("{is_min} = icmp eq {it} {a}, {min}"));
                    self.line(format!("{neg1} = icmp eq {it} {b}, -1"));
                    self.line(format!("{both} = and i1 {is_min}, {neg1}"));
                    self.line(format!("{bad} = or i1 {zero}, {both}"));
                    bad
                } else {
                    zero
                };
                // A divisor that can't fail in place of a bad one, whose
                // result is then thrown away for nil.
                let sb = self.fresh();
                self.line(format!("{sb} = select i1 {bad}, {it} 1, {it} {b}"));
                let q = self.floor_div_rem(&it, signed, name == "checked_div", &a, &sb);
                self.store_or_nil(m, place, t, &q, &bad);
            }
            ("&+" | "&-" | "&*" | "wrapping_add" | "wrapping_sub" | "wrapping_mul", Some(b)) => {
                let op = match name {
                    "&+" | "wrapping_add" => "add",
                    "&-" | "wrapping_sub" => "sub",
                    _ => "mul",
                };
                self.line(format!("{r} = {op} {it} {a}, {b}"));
                self.store(m, place, &it, &r);
            }
            ("//" | "%", Some(b)) if !signed => {
                self.set_site(m, span);
                if !self.proven(proven::NONZERO) {
                    let zero = self.fresh();
                    self.line(format!("{zero} = icmp eq {it} {b}, 0"));
                    let call = fail_int(self, m, 1, name, &a, b);
                    self.fail_if(&zero, &call);
                }
                let op = if name == "//" { "udiv" } else { "urem" };
                self.line(format!("{r} = {op} {it} {a}, {b}"));
                self.store(m, place, &it, &r);
            }
            ("//" | "%", Some(b)) => {
                self.set_site(m, span);
                if !self.proven(proven::NONZERO) {
                    let zero = self.fresh();
                    self.line(format!("{zero} = icmp eq {it} {b}, 0"));
                    let call = fail_int(self, m, 1, name, &a, b);
                    self.fail_if(&zero, &call);
                }
                // b == -1 can't overflow `%` and only overflows `//` for MIN.
                let neg1 = self.fresh();
                self.line(format!("{neg1} = icmp eq {it} {b}, -1"));
                let safe_b = self.fresh();
                self.line(format!("{safe_b} = select i1 {neg1}, {it} 1, {it} {b}"));
                let rem = self.fresh();
                self.line(format!("{rem} = srem {it} {a}, {safe_b}"));
                let rem_nz = self.fresh();
                self.line(format!("{rem_nz} = icmp ne {it} {rem}, 0"));
                if name == "//" {
                    if !self.proven(proven::NO_MIN_BY_NEG1) {
                        let is_min = self.fresh();
                        self.line(format!("{is_min} = icmp eq {it} {a}, {min}"));
                        let ovf = self.fresh();
                        self.line(format!("{ovf} = and i1 {is_min}, {neg1}"));
                        let call = fail_int(self, m, 0, "//", &a, b);
                        self.fail_if(&ovf, &call);
                    }
                    let q0 = self.fresh();
                    self.line(format!("{q0} = sdiv {it} {a}, {safe_b}"));
                    let negq = self.fresh();
                    self.line(format!("{negq} = sub {it} 0, {a}"));
                    // With b == -1 the quotient is -a (a isn't MIN here).
                    let q = self.fresh();
                    self.line(format!("{q} = select i1 {neg1}, {it} {negq}, {it} {q0}"));
                    let an = self.fresh();
                    let bn = self.fresh();
                    let diff = self.fresh();
                    let adj = self.fresh();
                    self.line(format!("{an} = icmp slt {it} {a}, 0"));
                    self.line(format!("{bn} = icmp slt {it} {b}, 0"));
                    self.line(format!("{diff} = xor i1 {an}, {bn}"));
                    self.line(format!("{adj} = and i1 {rem_nz}, {diff}"));
                    let q1 = self.fresh();
                    self.line(format!("{q1} = sub {it} {q}, 1"));
                    self.line(format!("{r} = select i1 {adj}, {it} {q1}, {it} {q}"));
                } else {
                    let rn = self.fresh();
                    let bn = self.fresh();
                    let diff = self.fresh();
                    let adj = self.fresh();
                    self.line(format!("{rn} = icmp slt {it} {rem}, 0"));
                    self.line(format!("{bn} = icmp slt {it} {b}, 0"));
                    self.line(format!("{diff} = xor i1 {rn}, {bn}"));
                    self.line(format!("{adj} = and i1 {rem_nz}, {diff}"));
                    let r1 = self.fresh();
                    self.line(format!("{r1} = add {it} {rem}, {b}"));
                    self.line(format!("{r} = select i1 {adj}, {it} {r1}, {it} {rem}"));
                }
                self.store(m, place, &it, &r);
            }
            ("/", Some(b)) => {
                self.set_site(m, span);
                if !self.proven(proven::NONZERO) {
                    let zero = self.fresh();
                    self.line(format!("{zero} = icmp eq {it} {b}, 0"));
                    let call = fail_int(self, m, 1, "/", &a, b);
                    self.fail_if(&zero, &call);
                }
                let (fa, fb) = (self.fresh(), self.fresh());
                self.line(format!("{fa} = {su}itofp {it} {a} to double"));
                self.line(format!("{fb} = {su}itofp {it} {b} to double"));
                self.line(format!("{r} = fdiv double {fa}, {fb}"));
                self.store(m, place, "double", &r);
            }
            ("**", Some(b)) => {
                self.set_site(m, span);
                if signed {
                    let neg = self.fresh();
                    self.line(format!("{neg} = icmp slt {it} {b}, 0"));
                    let call = fail_int(self, m, 2, "**", &a, b);
                    self.fail_if(&neg, &call);
                }
                let ok = self.temp_slot("i32");
                let a64 = self.ext64(bits, signed, &a);
                let b64 = self.ext64(bits, signed, b);
                let p = self.fresh();
                self.line(format!(
                    "{p} = call i64 @rain_int_pow(i64 {a64}, i64 {b64}, i32 {code}, ptr {ok})"
                ));
                let (okv, bad) = (self.fresh(), self.fresh());
                self.line(format!("{okv} = load i32, ptr {ok}"));
                self.line(format!("{bad} = icmp eq i32 {okv}, 0"));
                let call = fail_int(self, m, 0, "**", &a, b);
                self.fail_if(&bad, &call);
                self.store_narrow(m, place, bits, &p);
            }
            ("&" | "|" | "^", Some(b)) => {
                let op = match name {
                    "&" => "and",
                    "|" => "or",
                    _ => "xor",
                };
                self.line(format!("{r} = {op} {it} {a}, {b}"));
                self.store(m, place, &it, &r);
            }
            // A constant amount within the width is one instruction (what
            // the runtime computes for it: `<<` wraps, `>>` keeps the sign
            // of a signed value).
            ("<<" | ">>", Some(b))
                if b.parse::<i64>()
                    .is_ok_and(|n| (0..i64::from(bits)).contains(&n)) =>
            {
                let op = match (name, signed) {
                    ("<<", _) => "shl",
                    (_, true) => "ashr",
                    _ => "lshr",
                };
                self.line(format!("{r} = {op} {it} {a}, {b}"));
                self.store(m, place, &it, &r);
            }
            // Any other amount: one instruction too when it's within the
            // width, checked first. The rest (an amount past the width, a
            // negative one, which shifts the other way) is the runtime's.
            ("<<" | ">>", Some(b)) => {
                let (op, fill) = match (name, signed) {
                    ("<<", _) => ("shl", false),
                    (_, true) => ("ashr", true),
                    _ => ("lshr", false),
                };
                let (fits, amount, x) = (self.fresh(), self.fresh(), self.fresh());
                self.line(format!("{fits} = icmp ult {it} {b}, {bits}"));
                self.line(format!("{amount} = and {it} {b}, {}", bits - 1));
                self.line(format!("{x} = {op} {it} {a}, {amount}"));
                if !signed {
                    // No negative amounts: past the width nothing is left.
                    debug_assert!(!fill);
                    self.line(format!("{r} = select i1 {fits}, {it} {x}, {it} 0"));
                    self.store(m, place, &it, &r);
                    return;
                }
                self.store(m, place, &it, &x);
                let (far, done) = (self.label("shift.far"), self.label("shift.done"));
                self.line(format!("br i1 {fits}, label %{done}, label %{far}"));
                self.start_block(&far);
                let a64 = self.ext64(bits, signed, &a);
                let b64 = self.ext64(bits, signed, b);
                let left = i32::from(name == "<<");
                let s = self.fresh();
                self.line(format!(
                    "{s} = call i64 @rain_int_shift(i64 {a64}, i64 {b64}, i32 {code}, i32 {left})"
                ));
                self.store_narrow(m, place, bits, &s);
                self.line(format!("br label %{done}"));
                self.start_block(&done);
            }
            ("==" | "!=" | "<" | "<=" | ">" | ">=", Some(b)) => {
                let pred = icmp_pred(name, signed);
                self.line(format!("{r} = icmp {pred} {it} {a}, {b}"));
                self.store(m, place, "i1", &r);
            }
            ("<=>", Some(b)) => {
                let (gt, lt, g32, l32) = (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                self.line(format!("{gt} = icmp {su}gt {it} {a}, {b}"));
                self.line(format!("{lt} = icmp {su}lt {it} {a}, {b}"));
                self.line(format!("{g32} = zext i1 {gt} to i32"));
                self.line(format!("{l32} = zext i1 {lt} to i32"));
                self.line(format!("{r} = sub i32 {g32}, {l32}"));
                self.store(m, place, "i32", &r);
            }
            ("-", None) if self.proven(proven::FITS) => {
                self.line(format!("{r} = sub {it} 0, {a}"));
                self.store(m, place, &it, &r);
            }
            ("-", None) => {
                self.set_site(m, span);
                // Only MIN overflows for a signed type; only 0 fits for an
                // unsigned one.
                let bad = self.fresh();
                if signed {
                    self.line(format!("{bad} = icmp eq {it} {a}, {min}"));
                } else {
                    self.line(format!("{bad} = icmp ne {it} {a}, 0"));
                }
                let a64 = self.ext64(bits, signed, &a);
                self.fail_if(
                    &bad,
                    &format!("@rain_fail_neg(i32 {code}, i64 {a64}, ptr {na})"),
                );
                self.line(format!("{r} = sub {it} 0, {a}"));
                self.store(m, place, &it, &r);
            }
            ("~", None) => {
                self.line(format!("{r} = xor {it} {a}, -1"));
                self.store(m, place, &it, &r);
            }
            ("bits", None) => self.store(m, place, "i64", &a),
            ("to_f64" | "to_f32", None) => {
                let ft = if name == "to_f64" { "double" } else { "float" };
                self.line(format!("{r} = {su}itofp {it} {a} to {ft}"));
                self.store(m, place, ft, &r);
            }
            ("to_s", None) => {
                let a64 = self.ext64(bits, signed, &a);
                let d = self.addr(m, place);
                self.line(format!(
                    "call void @rain_int_to_s(ptr {d}, i64 {a64}, i32 {code})"
                ));
            }
            (conv, None) if conv.starts_with("to_") => {
                let target = match conv {
                    "to_i8" => Prim::Int8,
                    "to_i16" => Prim::Int16,
                    "to_i32" => Prim::Int32,
                    "to_i64" => Prim::Int64,
                    "to_u8" => Prim::UInt8,
                    "to_u16" => Prim::UInt16,
                    "to_u32" => Prim::UInt32,
                    "to_u64" => Prim::UInt64,
                    other => unreachable!("unknown integer conversion {other}"),
                };
                let (tbits, _) = target.int_bits().expect("an integer type");
                let (tlo, thi) = target.int_range().expect("an integer type");
                let (slo, shi) = t.int_range().expect("an integer type");
                // Checked in 128 bits, where both ranges fit.
                if (tlo > slo || thi < shi) && !self.proven(proven::FITS) {
                    self.set_site(m, span);
                    let (w, lo, hi, bad) = (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                    let ext = if signed { "sext" } else { "zext" };
                    self.line(format!("{w} = {ext} {it} {a} to i128"));
                    self.line(format!("{lo} = icmp slt i128 {w}, {tlo}"));
                    self.line(format!("{hi} = icmp sgt i128 {w}, {thi}"));
                    self.line(format!("{bad} = or i1 {lo}, {hi}"));
                    let a64 = self.ext64(bits, signed, &a);
                    let tname = m.cstr(target.name());
                    self.fail_if(
                        &bad,
                        &format!(
                            "@rain_fail_convert(i64 {a64}, i32 {code}, ptr {tname}, ptr {na})"
                        ),
                    );
                }
                let v = match tbits.cmp(&bits) {
                    std::cmp::Ordering::Equal => a.clone(),
                    std::cmp::Ordering::Less => {
                        self.line(format!("{r} = trunc {it} {a} to i{tbits}"));
                        r.clone()
                    }
                    std::cmp::Ordering::Greater => {
                        let ext = if signed { "sext" } else { "zext" };
                        self.line(format!("{r} = {ext} {it} {a} to i{tbits}"));
                        r.clone()
                    }
                };
                self.store(m, place, &format!("i{tbits}"), &v);
            }
            (other, _) => unreachable!("unknown integer intrinsic {other}"),
        }
    }

    fn float_op(
        &mut self,
        m: &mut Module,
        place: &Place,
        t: Prim,
        name: &str,
        args: &[Operand],
        span: Span,
    ) {
        let (ft, sfx) = if t == Prim::Float32 {
            ("float", "f32")
        } else {
            ("double", "f64")
        };
        let (_, a) = self.value(m, &args[0]);
        let b = if args.len() > 1 {
            Some(self.value(m, &args[1]).1)
        } else {
            None
        };
        let r = self.fresh();
        match (name, &b) {
            ("+" | "-" | "*" | "/", Some(b)) => {
                let op = match name {
                    "+" => "fadd",
                    "-" => "fsub",
                    "*" => "fmul",
                    _ => "fdiv",
                };
                self.line(format!("{r} = {op} {ft} {a}, {b}"));
                self.store(m, place, ft, &r);
            }
            ("//", Some(b)) => {
                // The exact quotient rounded down, so that it fits `%`. The
                // division can round up to a whole number (1.0 / 0.1 to 10,
                // though ten of the Float64 0.1 are more than 1.0); then what's
                // left, `a - n * b`, has the wrong sign, and `n` is one too
                // many. `fma` gets that sign right; for `n` 0 it's `a`'s, also
                // when `b` is infinite.
                let (q, n, nn, fused) = (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                let (zero, left, neg, bneg) =
                    (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                let (apart, some, over, less) =
                    (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                self.line(format!("{q} = fdiv {ft} {a}, {b}"));
                self.line(format!("{n} = call {ft} @llvm.floor.{sfx}({ft} {q})"));
                self.line(format!("{nn} = fneg {ft} {n}"));
                self.line(format!(
                    "{fused} = call {ft} @llvm.fma.{sfx}({ft} {nn}, {ft} {b}, {ft} {a})"
                ));
                self.line(format!("{zero} = fcmp oeq {ft} {n}, 0.0"));
                self.line(format!("{left} = select i1 {zero}, {ft} {a}, {ft} {fused}"));
                self.line(format!("{neg} = fcmp olt {ft} {left}, 0.0"));
                self.line(format!("{bneg} = fcmp olt {ft} {b}, 0.0"));
                self.line(format!("{apart} = xor i1 {neg}, {bneg}"));
                self.line(format!("{some} = fcmp one {ft} {left}, 0.0"));
                self.line(format!("{over} = and i1 {apart}, {some}"));
                self.line(format!("{less} = fsub {ft} {n}, 1.0"));
                self.line(format!("{r} = select i1 {over}, {ft} {less}, {ft} {n}"));
                self.store(m, place, ft, &r);
            }
            ("%", Some(b)) => {
                // `frem` is C's `fmod`: exact, whatever the quotient's
                // size, with `a`'s sign. `b` is added when the signs
                // differ, and a remainder of zero is 0.0.
                let (m0, neg, bneg, apart) =
                    (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                let (some, add, sum) = (self.fresh(), self.fresh(), self.fresh());
                let (down, none) = (self.fresh(), self.fresh());
                self.line(format!("{m0} = frem {ft} {a}, {b}"));
                self.line(format!("{neg} = fcmp olt {ft} {m0}, 0.0"));
                self.line(format!("{bneg} = fcmp olt {ft} {b}, 0.0"));
                self.line(format!("{apart} = xor i1 {neg}, {bneg}"));
                self.line(format!("{some} = fcmp one {ft} {m0}, 0.0"));
                self.line(format!("{add} = and i1 {apart}, {some}"));
                self.line(format!("{sum} = fadd {ft} {m0}, {b}"));
                self.line(format!("{down} = select i1 {add}, {ft} {sum}, {ft} {m0}"));
                self.line(format!("{none} = fcmp oeq {ft} {m0}, 0.0"));
                self.line(format!("{r} = select i1 {none}, {ft} 0.0, {ft} {down}"));
                self.store(m, place, ft, &r);
            }
            ("**", Some(b)) => {
                self.line(format!(
                    "{r} = call {ft} @llvm.pow.{sfx}({ft} {a}, {ft} {b})"
                ));
                self.store(m, place, ft, &r);
            }
            ("==" | "!=" | "<" | "<=" | ">" | ">=", Some(b)) => {
                let pred = match name {
                    "==" => "oeq",
                    "!=" => "une",
                    "<" => "olt",
                    "<=" => "ole",
                    ">" => "ogt",
                    _ => "oge",
                };
                self.line(format!("{r} = fcmp {pred} {ft} {a}, {b}"));
                self.store(m, place, "i1", &r);
            }
            ("<=>", Some(b)) => {
                self.set_site(m, span);
                let uno = self.fresh();
                self.line(format!("{uno} = fcmp uno {ft} {a}, {b}"));
                let fail = if t == Prim::Float32 {
                    format!("@rain_fail_float32_cmp(float {a}, float {b})")
                } else {
                    format!("@rain_fail_float_cmp(double {a}, double {b})")
                };
                self.fail_if(&uno, &fail);
                let (gt, lt, g32, l32) = (self.fresh(), self.fresh(), self.fresh(), self.fresh());
                self.line(format!("{gt} = fcmp ogt {ft} {a}, {b}"));
                self.line(format!("{lt} = fcmp olt {ft} {a}, {b}"));
                self.line(format!("{g32} = zext i1 {gt} to i32"));
                self.line(format!("{l32} = zext i1 {lt} to i32"));
                self.line(format!("{r} = sub i32 {g32}, {l32}"));
                self.store(m, place, "i32", &r);
            }
            ("-", None) => {
                self.line(format!("{r} = fneg {ft} {a}"));
                self.store(m, place, ft, &r);
            }
            ("to_f64", None) => {
                self.line(format!("{r} = fpext float {a} to double"));
                self.store(m, place, "double", &r);
            }
            ("to_f32", None) => {
                self.line(format!("{r} = fptrunc double {a} to float"));
                self.store(m, place, "float", &r);
            }
            ("to_bits", None) => {
                let it = if t == Prim::Float32 { "i32" } else { "i64" };
                self.line(format!("{r} = bitcast {ft} {a} to {it}"));
                self.store(m, place, it, &r);
            }
            ("from_bits", None) => {
                let it = if t == Prim::Float32 { "i32" } else { "i64" };
                self.line(format!("{r} = bitcast {it} {a} to {ft}"));
                self.store(m, place, ft, &r);
            }
            ("to_i64" | "to_i32", None) => {
                self.set_site(m, span);
                let d = if t == Prim::Float32 {
                    let d = self.fresh();
                    self.line(format!("{d} = fpext float {a} to double"));
                    d
                } else {
                    a.clone()
                };
                let (bits, it, f) = if name == "to_i64" {
                    (64, "i64", "rain_float_to_i64")
                } else {
                    (32, "i32", "rain_float_to_i32")
                };
                let ok = self.temp_slot("i32");
                self.line(format!("{r} = call {it} @{f}(double {d}, ptr {ok})"));
                let (okv, bad) = (self.fresh(), self.fresh());
                self.line(format!("{okv} = load i32, ptr {ok}"));
                self.line(format!("{bad} = icmp eq i32 {okv}, 0"));
                let na = self.operand_name(m, &args[0]);
                self.fail_if(
                    &bad,
                    &format!("@rain_fail_float_to_int(double {d}, i32 {bits}, ptr {na})"),
                );
                self.store(m, place, it, &r);
            }
            ("to_s", None) => {
                let d = self.addr(m, place);
                if t == Prim::Float32 {
                    self.line(format!("call void @rain_float32_to_s(ptr {d}, float {a})"));
                } else {
                    self.line(format!("call void @rain_float_to_s(ptr {d}, double {a})"));
                }
            }
            (
                "floor" | "ceil" | "round" | "sqrt" | "trunc" | "sin" | "cos" | "tan" | "asin"
                | "acos" | "atan" | "sinh" | "cosh" | "tanh" | "exp" | "exp2" | "log" | "log2"
                | "log10",
                None,
            ) => {
                self.line(format!("{r} = call {ft} @llvm.{name}.{sfx}({ft} {a})"));
                self.store(m, place, ft, &r);
            }
            ("round_even", None) => {
                self.line(format!("{r} = call {ft} @llvm.roundeven.{sfx}({ft} {a})"));
                self.store(m, place, ft, &r);
            }
            ("abs", None) => {
                self.line(format!("{r} = call {ft} @llvm.fabs.{sfx}({ft} {a})"));
                self.store(m, place, ft, &r);
            }
            ("atan2" | "copysign", Some(b)) => {
                self.line(format!(
                    "{r} = call {ft} @llvm.{name}.{sfx}({ft} {a}, {ft} {b})"
                ));
                self.store(m, place, ft, &r);
            }
            ("fma", Some(b)) => {
                let (_, c) = self.value(m, &args[2]);
                self.line(format!(
                    "{r} = call {ft} @llvm.fma.{sfx}({ft} {a}, {ft} {b}, {ft} {c})"
                ));
                self.store(m, place, ft, &r);
            }
            ("ldexp_raw", Some(e)) => {
                self.line(format!(
                    "{r} = call {ft} @llvm.ldexp.{sfx}.i32({ft} {a}, i32 {e})"
                ));
                self.store(m, place, ft, &r);
            }
            // No LLVM intrinsic: the C math library (`LIBM`).
            (
                "asinh" | "acosh" | "atanh" | "expm1" | "log1p" | "cbrt" | "erf" | "erfc" | "gamma"
                | "bessel_j0" | "bessel_j1" | "bessel_y0" | "bessel_y1",
                None,
            ) => {
                let f = libm_name(name, t);
                m.decls
                    .entry(format!("c {f}"))
                    .or_insert_with(|| format!("declare {ft} @\"{f}\"({ft})"));
                self.line(format!("{r} = call {ft} @\"{f}\"({ft} {a})"));
                self.store(m, place, ft, &r);
            }
            ("hypot", Some(b)) => {
                let f = libm_name(name, t);
                m.decls
                    .entry(format!("c {f}"))
                    .or_insert_with(|| format!("declare {ft} @\"{f}\"({ft}, {ft})"));
                self.line(format!("{r} = call {ft} @\"{f}\"({ft} {a}, {ft} {b})"));
                self.store(m, place, ft, &r);
            }
            ("bessel_jn" | "bessel_yn", Some(n)) => {
                // C's `jn(int n, double x)`: the order first.
                let f = libm_name(name, t);
                m.decls
                    .entry(format!("c {f}"))
                    .or_insert_with(|| format!("declare {ft} @\"{f}\"(i32, {ft})"));
                self.line(format!("{r} = call {ft} @\"{f}\"(i32 {n}, {ft} {a})"));
                self.store(m, place, ft, &r);
            }
            ("lgamma", None) => {
                // The reentrant form: plain `lgamma` writes the global
                // `signgam`, which threads would share.
                let f = libm_name(name, t);
                m.decls
                    .entry(format!("c {f}"))
                    .or_insert_with(|| format!("declare {ft} @\"{f}\"({ft}, ptr)"));
                let sign = self.temp_slot("i32");
                self.line(format!("{r} = call {ft} @\"{f}\"({ft} {a}, ptr {sign})"));
                self.store(m, place, ft, &r);
            }
            (other, _) => unreachable!("unknown {} intrinsic {other}", t.name()),
        }
    }

    fn string_op(
        &mut self,
        m: &mut Module,
        place: &Place,
        name: &str,
        args: &[Operand],
        span: Span,
    ) {
        if name == "hash_key" {
            let r = self.fresh();
            self.line(format!("{r} = load i64, ptr @rain_hash_key"));
            self.store(m, place, "i64", &r);
            return;
        }
        let s = self.pointer(m, &args[0]);
        let r = self.fresh();
        match name {
            "size" => {
                self.line(format!("{r} = call i64 @rain_str_size(ptr {s})"));
                self.store(m, place, "i64", &r);
            }
            "bytes" | "from_bytes" => {
                let d = self.addr(m, place);
                let f = if name == "bytes" {
                    "rain_str_bytes"
                } else {
                    "rain_str_from_bytes"
                };
                self.line(format!("call void @{f}(ptr {d}, ptr {s})"));
            }
            "bytesize" => {
                let lp = self.fresh();
                self.line(format!(
                    "{lp} = getelementptr inbounds {STR}, ptr {s}, i32 0, i32 1"
                ));
                self.line(format!("{r} = load i64, ptr {lp}"));
                self.store(m, place, "i64", &r);
            }
            "clone" => {
                let d = self.addr(m, place);
                self.line(format!("call void @rain_str_clone(ptr {d}, ptr {s})"));
            }
            "+" => {
                let b = self.pointer(m, &args[1]);
                let d = self.addr(m, place);
                self.line(format!(
                    "call void @rain_str_add(ptr {d}, ptr {s}, ptr {b})"
                ));
            }
            "*" => {
                self.set_site(m, span);
                let (_, n) = self.value(m, &args[1]);
                let neg = self.fresh();
                self.line(format!("{neg} = icmp slt i64 {n}, 0"));
                let ns = self.operand_name(m, &args[0]);
                let nn = self.operand_name(m, &args[1]);
                self.fail_if(
                    &neg,
                    &format!("@rain_fail_str_repeat(ptr {s}, i64 {n}, ptr {ns}, ptr {nn})"),
                );
                let d = self.addr(m, place);
                self.line(format!(
                    "call void @rain_str_repeat(ptr {d}, ptr {s}, i64 {n})"
                ));
            }
            "==" | "!=" => {
                let b = self.pointer(m, &args[1]);
                let h = m.str_eq_helper();
                if name == "==" {
                    self.line(format!("{r} = call i1 {h}(ptr {s}, ptr {b})"));
                } else {
                    let e = self.fresh();
                    self.line(format!("{e} = call i1 {h}(ptr {s}, ptr {b})"));
                    self.line(format!("{r} = xor i1 {e}, true"));
                }
                self.store(m, place, "i1", &r);
            }
            "<=>" => {
                let b = self.pointer(m, &args[1]);
                self.line(format!("{r} = call i32 @rain_str_cmp(ptr {s}, ptr {b})"));
                self.store(m, place, "i32", &r);
            }
            "[]" => {
                self.set_site(m, span);
                let (_, start) = self.value(m, &args[1]);
                let (_, count) = self.value(m, &args[2]);
                let ns = self.operand_name(m, &args[0]);
                let n1 = self.operand_name(m, &args[1]);
                let n2 = self.operand_name(m, &args[2]);
                let d = self.addr(m, place);
                self.store_site();
                self.line("store i64 %depth1, ptr @rain_depth");
                self.line(format!(
                    "call void @rain_str_slice(ptr {d}, ptr {s}, i64 {start}, i64 {count}, ptr {ns}, ptr {n1}, ptr {n2})"
                ));
            }
            "split" if args.len() == 1 => {
                let d = self.addr(m, place);
                self.line(format!("call void @rain_str_split_ws(ptr {d}, ptr {s})"));
            }
            "split_str" | "includes_str?" | "starts_with_str?" | "ends_with?" => {
                let b = self.pointer(m, &args[1]);
                if name == "split_str" {
                    let d = self.addr(m, place);
                    self.line(format!(
                        "call void @rain_str_split(ptr {d}, ptr {s}, ptr {b})"
                    ));
                } else {
                    let f = match name {
                        "includes_str?" => "rain_str_includes",
                        "starts_with_str?" => "rain_str_starts_with",
                        _ => "rain_str_ends_with",
                    };
                    let e = self.fresh();
                    self.line(format!("{e} = call i32 @{f}(ptr {s}, ptr {b})"));
                    self.line(format!("{r} = icmp ne i32 {e}, 0"));
                    self.store(m, place, "i1", &r);
                }
            }
            "lines" | "chars" | "strip" => {
                let d = self.addr(m, place);
                let f = match name {
                    "lines" => "rain_str_lines",
                    "chars" => "rain_str_chars",
                    _ => "rain_str_strip",
                };
                self.line(format!("call void @{f}(ptr {d}, ptr {s})"));
            }
            "<<" => {
                let b = self.pointer(m, &args[1]);
                self.line(format!("call void @rain_str_append(ptr {s}, ptr {b})"));
                self.store(m, place, "{}", "zeroinitializer");
            }
            "clear!" => {
                self.line(format!("call void @rain_str_clear(ptr {s})"));
                self.store(m, place, "{}", "zeroinitializer");
            }
            "bytes_hash" => {
                self.line(format!("{r} = call i64 @rain_str_hash(ptr {s})"));
                self.store(m, place, "i64", &r);
            }
            "bytes_hash_seeded" => {
                let (_, seed) = self.value(m, &args[1]);
                self.line(format!(
                    "{r} = call i64 @rain_str_hash_seeded(ptr {s}, i64 {seed})"
                ));
                self.store(m, place, "i64", &r);
            }
            "index_of" => {
                let b = self.pointer(m, &args[1]);
                self.line(format!("{r} = call i64 @rain_str_index(ptr {s}, ptr {b})"));
                self.store(m, place, "i64", &r);
            }
            "downcase" | "upcase" => {
                let d = self.addr(m, place);
                let up = i32::from(name == "upcase");
                self.line(format!(
                    "call void @rain_str_case(ptr {d}, ptr {s}, i32 {up})"
                ));
            }
            other => unreachable!("unknown String intrinsic {other}"),
        }
    }

    // ----- terminators -----

    /// Waits here while `rain dev` has the program stopped
    /// (`rain_dev_pause`), with this statement as the frame's place.
    fn safe_point(&mut self, m: &mut Module, span: Span) {
        self.set_site(m, span);
        let (p, s) = (self.fresh(), self.fresh());
        self.line(format!(
            "{p} = load atomic i8, ptr @rain_dev_pause monotonic, align 1"
        ));
        self.line(format!("{s} = icmp ne i8 {p}, 0"));
        let (park, go) = (self.label("park"), self.label("go"));
        self.line(format!("br i1 {s}, label %{park}, label %{go}"));
        self.start_block(&park);
        self.store_site();
        self.line("call void @rain_dev_park(i64 %depth1, ptr %stack)");
        self.line(format!("br label %{go}"));
        self.start_block(&go);
    }

    fn terminator(&mut self, m: &mut Module, t: &Terminator) {
        match t {
            Terminator::Goto(b) => self.line(format!("br label %bb{}", b.0)),
            Terminator::If(c, a, b) => {
                let (_, v) = self.value(m, c);
                self.line(format!("br i1 {v}, label %bb{}, label %bb{}", a.0, b.0));
            }
            Terminator::Return(op) => {
                let rty = m.ty(&self.f.ret);
                if m.ty(&self.operand_ty(m, op)) != rty {
                    // Only after `return` or a value of type `Never`.
                    self.line("unreachable");
                    return;
                }
                if m.ret_out(self.f) {
                    // A big value goes where the caller said.
                    self.copy_into(m, op, "%out");
                    self.line("ret void");
                    return;
                }
                let (_, v) = self.value(m, op);
                self.line(format!("ret {rty} {v}"));
            }
            Terminator::Unreachable => self.line("unreachable"),
        }
    }
}

/// Whether a block's terminator can jump back to it or an earlier block
/// (the end of a loop, as lowering lays blocks out).
fn jumps_back(t: &Terminator, here: usize) -> bool {
    match t {
        Terminator::Goto(b) => b.0 as usize <= here,
        Terminator::If(_, a, b) => a.0 as usize <= here || b.0 as usize <= here,
        _ => false,
    }
}

fn icmp_pred(op: &str, signed: bool) -> &'static str {
    match (op, signed) {
        ("==", _) => "eq",
        ("!=", _) => "ne",
        ("<", true) => "slt",
        ("<=", true) => "sle",
        (">", true) => "sgt",
        (_, true) => "sge",
        ("<", false) => "ult",
        ("<=", false) => "ule",
        (">", false) => "ugt",
        _ => "uge",
    }
}
