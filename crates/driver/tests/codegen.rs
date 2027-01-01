//! What release builds' optimized code looks like: properties of the LLVM
//! IR after optimization (`RAIN_DUMP_OPT_IR`) that performance depends on.

mod tmp;

use std::path::PathBuf;
use std::process::Command;

/// Builds `prog.rn` and `lib.rn` (which `prog.rn` requires) with a cache
/// of their own, checks the program runs, and returns the optimized IR of
/// `lib.rn`'s unit and of `prog.rn`'s. Functions under test go in
/// `lib.rn`: the program calls them from another unit, so LLVM can't
/// inline them away.
fn optimized_ir(name: &str, lib: &str, prog: &str) -> (String, String) {
    let dir = tmp::fresh(format!("codegen/{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.rn"), lib).unwrap();
    std::fs::write(dir.join("prog.rn"), format!("require \"./lib\"\n\n{prog}")).unwrap();
    let dump: PathBuf = dir.join("ir");
    let out = Command::new(rain_bin())
        .args(["build", "prog.rn", "-o", "prog"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join("cache"))
        .env("RAIN_DUMP_OPT_IR", &dump)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(dir.join("prog")).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let read = |f: &str| std::fs::read_to_string(dump.join(f)).unwrap();
    (read("lib_rn.ll"), read("prog_rn.ll"))
}

/// The blocks of an optimized function's body that run when nothing
/// panics: those reached from its entry without an `invoke`'s unwind edge
/// (landing pads drop what a panic leaves, SPEC §7).
fn normal_path(body: &str) -> String {
    let mut blocks: Vec<(String, String)> = vec![("entry".into(), String::new())];
    for line in body.lines().skip(1) {
        if !line.starts_with(' ') && line.contains(':') && !line.starts_with('}') {
            let name = line[..line.find(':').unwrap()]
                .trim_matches('"')
                .to_string();
            blocks.push((name, String::new()));
        } else if let Some(b) = blocks.last_mut() {
            b.1.push_str(line);
            b.1.push('\n');
        }
    }
    let targets = |text: &str| -> Vec<String> {
        let mut out = Vec::new();
        let mut rest = text;
        while let Some(i) = rest.find("label %") {
            let unwind = rest[..i].ends_with("unwind ");
            let after = &rest[i + 7..];
            let name: String = if let Some(q) = after.strip_prefix('"') {
                q[..q.find('"').unwrap()].to_string()
            } else {
                after
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || "._$-".contains(*c))
                    .collect()
            };
            if !unwind {
                out.push(name);
            }
            rest = after;
        }
        out
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut todo = vec!["entry".to_string()];
    let mut out = String::new();
    while let Some(b) = todo.pop() {
        if !seen.insert(b.clone()) {
            continue;
        }
        if let Some((_, text)) = blocks.iter().find(|(n, _)| *n == b) {
            out.push_str(text);
            todo.extend(targets(text));
        }
    }
    out
}

/// The body of the function whose symbol contains `.NAME.`.
fn function<'a>(ir: &'a str, name: &str) -> &'a str {
    let pat = format!(".{name}.");
    let start = ir
        .match_indices("\ndefine ")
        .map(|(i, _)| i + 1)
        .find(|&i| ir[i..].lines().next().unwrap().contains(&pat))
        .unwrap_or_else(|| panic!("no function {name} in\n{ir}"));
    let end = ir[start..].find("\n}\n").unwrap() + start + 3;
    &ir[start..end]
}

/// A small function with overflow checks, called in nested loops from
/// two places, is inlined into both: each check's panic path makes it too
/// big for `-O2`'s inliner, not for `-O3`'s at a hot call site.
#[test]
fn small_checked_functions_inline_into_loops() {
    let (ir, _) = optimized_ir(
        "inline_loops",
        "def weight(i : Int64, j : Int64) : Float64 = 1.0 / ((i + j) * (i + j + 1) // 2 + i + 1).to_f64

def rows(n : Int64) : Float64
  s = 0.0
  i = 0
  while i < n
    j = 0
    while j < n
      s += weight(i, j)
      j += 1
    end
    i += 1
  end
  s
end

def cols(n : Int64) : Float64
  s = 0.0
  i = 0
  while i < n
    j = 0
    while j < n
      s += weight(j, i)
      j += 1
    end
    i += 1
  end
  s
end
",
        "puts rows(100)\nputs cols(100)\n",
    );
    for f in ["rows", "cols"] {
        let body = function(&ir, f);
        // (LLVM names the block after an inlined call `rn.prog.weight.2.exit`.)
        assert!(
            !body.contains("@rn.prog.weight"),
            "weight not inlined:\n{body}"
        );
    }
}

/// The header of the function whose symbol contains `.NAME.`.
fn header<'a>(ir: &'a str, name: &str) -> &'a str {
    function(ir, name).lines().next().unwrap()
}

/// A constant computed from literals is known when compiling, so reading
/// it checks no flag and takes no lock: the loop bound is a number LLVM
/// sees, and the loop is unrolled away.
#[test]
fn constants_of_literals_are_folded() {
    let (ir, _) = optimized_ir(
        "fold_constants",
        "N = 4
SCALE = 2.0 * 1.5

def sum(a : Array(Float64)) : Float64
  s = 0.0
  i = 0
  while i < N
    s += a[i] * SCALE
    i += 1
  end
  s
end
",
        "puts sum([1.0, 2.0, 3.0, 4.0])\n",
    );
    let body = function(&ir, "sum");
    assert!(!body.contains("rain_const_lock"), "{body}");
    assert!(!body.contains(".init"), "{body}");
    assert!(!body.contains("br label %bb"), "loop not unrolled:\n{body}");
    assert!(body.contains("3.000000e+00"), "{body}");
}

/// Pointer parameters are `noalias` (SPEC §1.5): a `mut` one is borrowed
/// exclusively and a read-only one changes nowhere during the call, so
/// writing elements can't change either array's length or buffer, and
/// both are read once, before the loop. Not for values changed through a
/// read-only borrow.
#[test]
fn pointer_parameters_are_noalias() {
    let (ir, _) = optimized_ir(
        "noalias_params",
        "def scale(mut out : Array(Float64), v : Array(Float64), k : Float64)
  i = 0
  while i < v.size
    out[i] = v[i] * k
    i += 1
  end
end

def bump(c : Atomic(Int64)) : Int64 = c.add(1)
",
        "out = [0.0, 0.0, 0.0]
scale(mut out, [1.0, 2.0, 3.0], 2.0)
puts out[2]
count = Atomic.new(1)
puts bump(count)
",
    );
    let h = header(&ir, "scale");
    assert_eq!(h.matches("ptr noalias nonnull").count(), 2, "{h}");
    assert!(h.contains("dereferenceable(24)"), "{h}");
    let h = header(&ir, "bump");
    assert!(!h.contains("noalias"), "{h}");
    // Lengths and buffers are loaded once, outside the loop: in the entry
    // block or a loop's preheader (`bb2.lr.ph`, once the loop is
    // vectorized: its index checks are left out, proven.rs).
    let body = function(&ir, "scale");
    let mut label = "entry";
    for line in body.lines().skip(1) {
        if !line.starts_with(' ') && line.contains(':') {
            label = line.split(':').next().unwrap();
            continue;
        }
        if label == "entry" || label.ends_with(".lr.ph") || label.ends_with(".ph") {
            continue;
        }
        assert!(
            !line.contains("load i64") && !line.contains("load ptr"),
            "{label}: {line}\n{body}"
        );
    }
}

/// An array literal's buffer is allocated inline, so LLVM sees a new
/// block of memory and the array's length as a constant: indexing it
/// checks nothing at run time, and dropping it frees the block without
/// passing the array's address anywhere.
#[test]
fn array_literals_have_known_lengths() {
    let (lib, _) = optimized_ir(
        "array_literal",
        "def third(k : Float64) : Float64
  a = [1.0, 2.0, k]
  a[0] + a[2]
end
",
        "puts third(4.0)\n",
    );
    let body = function(&lib, "third");
    assert!(!body.contains("rain_array_reserve"), "{body}");
    assert!(!body.contains("rain_array_free"), "{body}");
    assert!(!body.contains("rain_fail_index"), "{body}");
}

/// A function only its own file calls has internal linkage, so one called
/// once is inlined into its caller and its definition goes, and the rest
/// are internal; one another file calls keeps its symbol. An array
/// literal's buffer is allocated inline, so its length is a constant and
/// indexing it checks nothing at run time.
#[test]
fn unit_local_functions_are_internal() {
    let (lib, prog) = optimized_ir(
        "internal",
        "def area(n : Int64) : Float64 = n.to_f64 * n.to_f64
",
        "def step(mut a : Array(Float64), k : Float64)
  i = 0
  while i < a.size
    a[i] = a[i] * k + area(i)
    i += 1
  end
end

def fib(n : Int64) : Int64 = n < 2 ? n : fib(n - 1) + fib(n - 2)

a = [1.0, 2.0, 3.0]
step(mut a, 0.5)
puts a[2]
puts fib(20)
puts fib(21)
",
    );
    assert!(!prog.contains(".step."), "step not inlined:\n{prog}");
    let fib = header(&prog, "fib");
    assert!(fib.starts_with("define internal"), "{fib}");
    assert!(!prog.contains("rain_array_reserve"), "{prog}");
    assert!(!prog.contains("rain_fail_index"), "{prog}");
    assert!(header(&lib, "area").starts_with("define double"), "{lib}");
}

/// Dropping a class value checks for an object inline and does the work
/// out of line, so LLVM drops the calls for places it knows are empty:
/// building a tree from values that are moved calls no drop at all.
#[test]
fn moved_class_values_need_no_drop_calls() {
    let (lib, _) = optimized_ir(
        "class_drops",
        "class Node
  @left : Node?
  @right : Node?

  def count : Int64
    total = 1
    if l = @left
      total += l.count
    end
    if r = @right
      total += r.count
    end
    total
  end
end

def make(depth : Int64) : Node
  return Node.new(left: nil, right: nil) if depth == 0
  Node.new(left: make(depth - 1), right: make(depth - 1))
end
",
        "puts make(4).count\n",
    );
    // Only a panic between the two calls has a value to drop.
    let body = function(&lib, "make");
    assert!(
        !normal_path(body)
            .lines()
            .any(|l| l.contains("call") && l.contains("drop.")),
        "{body}"
    );
}

/// `checked_*`, `saturating_*` and `wrapping_*` arithmetic (SPEC §4,
/// 2026-11-06) has no panic path: nothing in them can call the runtime's
/// `rain_fail_*`, whatever the operands.
#[test]
fn checked_arithmetic_cannot_panic() {
    let mut lib = String::new();
    for t in [
        "Int8", "Int16", "Int32", "Int64", "UInt8", "UInt16", "UInt32", "UInt64",
    ] {
        let l = t.to_lowercase();
        lib.push_str(&format!(
            "def total_{l}(a : {t}, b : {t}) : Int64
  n = 0
  n += 1 if a.checked_add(b).nil?
  n += 1 if a.checked_sub(b).nil?
  n += 1 if a.checked_mul(b).nil?
  n += 1 if a.checked_div(b).nil?
  n += 1 if a.checked_rem(b).nil?
  n += 1 if a.saturating_add(b) == a.saturating_sub(b)
  n += 1 if a.saturating_mul(b) == a.wrapping_mul(b)
  n += 1 if a.wrapping_add(b) == a.wrapping_sub(b)
  n
end

"
        ));
    }
    let prog = "puts total_int8(1_i8, 0_i8)\nputs total_int16(1_i16, 0_i16)\nputs total_int32(1_i32, 0_i32)\nputs total_int64(1, 0)\nputs total_uint8(1_u8, 0_u8)\nputs total_uint16(1_u16, 0_u16)\nputs total_uint32(1_u32, 0_u32)\nputs total_uint64(1_u64, 0_u64)\n";
    let (ir, _) = optimized_ir("checked_ops", &lib, prog);
    for t in [
        "int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64",
    ] {
        let body = function(&ir, &format!("total_{t}"));
        // `n += 1` stays checked: at most 8 additions, which LLVM sees.
        assert!(
            !body.contains("rain_fail"),
            "a panic path in total_{t}:\n{body}"
        );
    }
}

/// Fields are laid out in the order they're declared (SPEC §3), with the
/// "alive" byte of a value type with `finalize` after the last one: the
/// compiler never reorders them.
#[test]
fn struct_fields_keep_declared_order() {
    let dir = tmp::fresh("codegen/field_order");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("prog.rn"),
        "struct Mixed\n  getter flag : Bool\n  getter count : Int64\n  getter small : Int8\n  getter name : String\n  getter ratio : Float32\nend\n\n\
         struct Owned\n  getter id : Int32\n  getter big : Int64\n\n  def finalize\n  end\nend\n\n\
         m = Mixed.new(flag: true, count: 7, small: 3_i8, name: \"x\", ratio: 1.5_f32)\n\
         o = Owned.new(id: 1, big: 2)\n\
         puts \"#{m.flag} #{m.count} #{m.small} #{m.name} #{m.ratio} #{o.id} #{o.big}\"\n",
    )
    .unwrap();
    let dump = dir.join("ir");
    let out = Command::new(rain_bin())
        .args(["run", "prog.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join("cache"))
        .env("RAIN_DUMP_IR", &dump)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "true 7 3 x 1.5 1 2\n");
    let ir = std::fs::read_to_string(dump.join("prog_rn.ll")).unwrap();
    assert!(
        ir.contains("{ i1, i64, i8, { ptr, i64, i64 }, float }"),
        "Mixed's fields aren't in declared order:\n{ir}"
    );
    assert!(
        ir.contains("{ i32, i64, i8 }"),
        "Owned's fields, then its alive byte, aren't in that order:\n{ir}"
    );
}

/// `Array#wipe!` is a volatile `memset` that release builds' optimizer
/// keeps, before the buffer is freed. The
/// same bytes zeroed in a loop, as a Rain program would write it, become
/// an ordinary `memset`: LLVM keeps it today only because the runtime's
/// free is opaque to it (another object), and may remove it as a dead
/// store whenever it can see the free. Both run in `finalize`, inlined
/// into the function that drops the key.
#[test]
fn wipe_survives_the_optimizer() {
    let (ir, _) = optimized_ir(
        "wipe",
        "struct Wiped
  @bytes : Array(UInt8)

  def self.of(n : Int64) : Wiped
    b = [] of UInt8
    b.resize!(n, 7_u8)
    Wiped.new(b)
  end

  def first : UInt8 = @bytes[0]

  def finalize
    @bytes.wipe!
  end
end

struct Zeroed
  @bytes : Array(UInt8)

  def self.of(n : Int64) : Zeroed
    b = [] of UInt8
    b.resize!(n, 7_u8)
    Zeroed.new(b)
  end

  def first : UInt8 = @bytes[0]

  def finalize
    i = 0
    while i < @bytes.size
      @bytes[i] = 0_u8
      i += 1
    end
  end
end

def drop_wiped(own k : Wiped) : UInt8 = k.first

def drop_zeroed(own k : Zeroed) : UInt8 = k.first
",
        "puts drop_wiped(Wiped.of(32))\nputs drop_zeroed(Zeroed.of(32))\n",
    );
    let volatile = |body: &str| {
        body.lines()
            .any(|l| l.contains("@llvm.memset.") && l.contains("i1 true)"))
    };
    let wiped = function(&ir, "drop_wiped");
    assert!(
        volatile(wiped),
        "no volatile memset in drop_wiped:\n{wiped}"
    );
    let at = |body: &str, s: &str| body.find(s).unwrap_or(usize::MAX);
    assert!(
        at(wiped, "i1 true)") < at(wiped, "@rain_box_free("),
        "the wipe isn't before the free:\n{wiped}"
    );
    let zeroed = function(&ir, "drop_zeroed");
    assert!(
        !volatile(zeroed),
        "a loop's zeroing is volatile too (then wipe! isn't needed):\n{zeroed}"
    );
}

/// The IR `rain build` makes for `lib.rn` (before LLVM optimizes it), with
/// `prog.rn` requiring it, as [`optimized_ir`] builds them.
fn generated_ir(name: &str, lib: &str, prog: &str) -> String {
    let dir = tmp::fresh(format!("codegen/{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.rn"), lib).unwrap();
    std::fs::write(dir.join("prog.rn"), format!("require \"./lib\"\n\n{prog}")).unwrap();
    let dump: PathBuf = dir.join("ir");
    let out = Command::new(rain_bin())
        .args(["build", "prog.rn", "-o", "prog"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join("cache"))
        .env("RAIN_DUMP_IR", &dump)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(dir.join("prog")).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "21\n");
    std::fs::read_to_string(dump.join("lib_rn.ll")).unwrap()
}

/// A function's early returns share their drops:
/// each value is dropped by one call for all of them, not
/// one per return, and a statement's temporaries, which its end drops,
/// aren't dropped again. 20 returns, each after up to 10 strings were
/// made: 610 drop calls when each return dropped every local made before
/// it (2026-11-17); now one per string for the returns and the statements'
/// own drops of their temporaries (50).
#[test]
fn early_returns_share_their_drops() {
    let mut lib = String::from("def many(k : Int64) : Int64\n");
    for i in 0..10 {
        lib.push_str(&format!("  s{i} = \"value {i} #{{k}}\"\n"));
        lib.push_str(&format!("  return {} if k == {}\n", 2 * i, 2 * i));
        lib.push_str(&format!("  return s{i}.size if k == {}\n", 2 * i + 1));
    }
    lib.push_str("  21\nend\n");
    let ir = generated_ir("exit_drops", &lib, "puts many(99)\n");
    let body = function(&ir, "many");
    let drops = body
        .lines()
        .filter(|l| l.contains("call") && l.contains("@\"drop."))
        .count();
    assert!(drops <= 60, "{drops} drop calls in\n{body}");
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}
