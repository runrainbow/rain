//! LLVM release backend (`rain build`, `rain run --release`).
//!
//! Consumes the same checked MIR as the interpreter, so dev mode and release
//! behave identically. The program is split into codegen units, one per
//! source file; each unit becomes LLVM IR text ([`unit_ir`]) and then an
//! object file ([`compile`]). The IR text is deterministic, so its hash is
//! the key for caching objects: after an edit, only units whose IR changed
//! are compiled again.
//!
//! The runtime ([`RUNTIME_C`]) is C, compiled by the system C compiler and
//! linked into every program.

mod emit;
mod fold;
mod ir;
pub mod layout;

pub use emit::{
    DEV_PASSES, Options, Phases, RELEASE_PASSES, compile, compile_timed, target_triple,
};

/// The conventions generated code follows (calling convention, layouts,
/// runtime interface). Part of every cache key: bump it whenever generated
/// code stops being compatible with objects built before, so cached
/// libraries (the core library above all) are rebuilt.
///
/// 2: the call depth is a hidden first argument, not a global.
/// 3: each fiber has its own call stack, reached through `rain_stack_base`.
/// 4: the call stack is a hidden second argument; the runtime's per-thread
/// globals are thread-local.
/// 5: integer helpers take a type code (width, plus 256 if unsigned).
/// 6: C strings, byte conversions and `Array#resize!` in the runtime.
/// 7: native tests: `rain_run_test`, test choices, doc-example checks.
/// 8: a section per function and global (ELF), for dropping unused code.
/// 9: stack probes in every function (not on WASM).
pub const ABI_VERSION: u32 = 10;
use rain_diagnostics::SourceMap;
use rain_mir::{FnId, Program};

/// Whether `RAIN_KEEP_CHECKS=1` keeps every check the MIR proves can't
/// fail (for tests that compare both builds). Generated code differs, so
/// it's part of units' pre-keys (`unit_keys.rs`).
pub fn keep_checks() -> bool {
    std::env::var_os("RAIN_KEEP_CHECKS").is_some_and(|v| v == "1")
}

/// The build of the backend: a hash of its sources and the runtime's
/// (build.rs), and the version of the LLVM it links, which together decide
/// what object a unit's IR becomes. Part of every object-cache key, so a
/// rebuilt compiler never reuses another build's objects without bumping
/// [`ABI_VERSION`] (security review, finding 28).
pub fn build_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let (major, minor, patch) = inkwell::support::get_llvm_version();
        format!(
            "{} llvm {major}.{minor}.{patch}",
            env!("RAIN_CODEGEN_BUILD")
        )
    })
}

/// The runtime's source (runtime/rain_rt.c).
pub const RUNTIME_C: &str = include_str!("../../../runtime/rain_rt.c");

/// A codegen unit: the functions of one source file.
#[derive(Clone, Debug)]
pub struct Unit {
    /// The file's path as reports show it.
    pub name: String,
    /// The drop the file belongs to.
    pub drop: usize,
    /// Its functions.
    pub funcs: Vec<FnId>,
    /// For a test build's index unit: what `rain_run_test(i)` runs, the
    /// program's tests as listed in `Program::tests` and then the
    /// `describe` functions of `Program::test_describe`; `None` for those
    /// not built.
    pub tests: Vec<Option<FnId>>,
    /// The target's pointer size in bytes (8, or 4 for WASM).
    pub ptr_size: u64,
    /// The dev flavor ([`Options::dev`]): each function is a trampoline
    /// through a slot (`@"f.slot"`) to its body (`@"f.body"`), and no
    /// other unit's functions are copied in for inlining.
    pub dev: bool,
    /// Panic sites relative to their functions ([`crate::Options::relative_sites`]).
    pub relative_sites: bool,
    /// A panic ends the process ([`crate::Options::panic_abort`], and on
    /// WASM): no landing pads, and every function `nounwind`.
    pub panic_abort: bool,
    /// For a dev build's patch (`rain dev`), what it replaces.
    pub patch: Option<Patch>,
    /// A dev build `rain dev --api` can look into ([`Options::inspect`]).
    pub inspect: bool,
    /// For an eval's patch: the C entry `rain dev` calls ([`EvalEntry`]).
    pub eval_entry: Option<EvalEntry>,
    /// The unit defining the table of embedded files (`rain_embed_table`,
    /// SPEC §11): their contents, or in a dev build where they are.
    pub embeds: bool,
}

/// The entry of an eval snippet (`rain dev --api`, docs/dev.md): a C
/// function `name(ptr table)` that calls `func` with each parameter read
/// from a stopped frame's table (`slots`: its entry for each parameter;
/// the table holds addresses), on the calling thread's own call stack.
#[derive(Clone, Debug)]
pub struct EvalEntry {
    /// The C function's symbol.
    pub name: String,
    /// The snippet's function.
    pub func: FnId,
    /// For each parameter, its entry in the frame's table.
    pub slots: Vec<u64>,
}

/// Where a dev build's frame table goes (with [`Options::inspect`]): this
/// many entries past the frame's slot in its call stack, whose second
/// half the runtime keeps for them. The runtime's `RAIN_STACK_FRAMES`.
pub const FRAME_TABLES: u64 = 10_257;

/// The locals a frame table lists (with [`Options::inspect`]): each named
/// one, in order. Entry 0 of the table is the function's id ([`FnId`]),
/// entry `k + 1` the address of local `inspect_locals(f)[k]`.
pub fn inspect_locals(f: &rain_mir::Function) -> Vec<usize> {
    f.locals
        .iter()
        .enumerate()
        .filter(|(_, l)| l.name.as_deref().is_some_and(|n| !n.starts_with('%')))
        .map(|(i, _)| i)
        .collect()
}

/// A dev build's vtables end with their index in [`Program::vtables`]
/// (with [`Options::inspect`]), so `rain dev` can tell what an interface
/// value holds: at this byte offset past the thunks.
pub fn vtable_index_offset(p: &Program, d: u32) -> u64 {
    8 * (3 + p.dyns[d as usize].slots.len() as u64)
}

/// A patch for a running dev build (docs/dev.md): a unit of the functions
/// an edit changed, loaded into the program with `dlopen`. A function that
/// replaces one the program has is compiled as `@"SYM.devN"`, and the
/// patch's constructor points `@"SYM.slot"` at it; a function new to the
/// program gets its own trampoline, slot and body. Constants, other
/// functions and the runtime are the program's.
#[derive(Clone, Debug, Default)]
pub struct Patch {
    /// Its number, unique in the running program.
    pub number: u32,
    /// The functions here that replace one the program has (by
    /// [`FnId`] number), each with the symbol whose slot it takes over.
    pub replaces: std::collections::BTreeMap<u32, String>,
}

/// Splits a program into units, one per source file that has code, in file
/// order, plus one for the instances of generic code, which belongs to the
/// drop being built (drop 0): a library's objects never depend on how its
/// users instantiate it. `test` functions and check-only copies are left
/// out.
pub fn units(p: &Program, map: &SourceMap) -> Vec<Unit> {
    test_units(p, map, &[], &[])
}

/// Like [`units`], but the tests of `test_drops` are built too, with an
/// extra unit defining `rain_run_test(i)`, which runs `p.tests[i]`: a
/// native test binary (`rain test`). A test binary never runs `main`, so
/// `main` and the procs and blocks it makes are left out (the runtime's
/// weak `rain_main` does nothing): an edit to the program's top-level
/// statements doesn't change the test binary. With no `test_drops`, the
/// same as [`units`]. The units of `fine` drops are cut into parts of
/// about 8 functions (`FINE_EVERY`), for dev builds with relative panic
/// sites, where an edit to one function compiles just its part again.
pub fn test_units(p: &Program, map: &SourceMap, test_drops: &[usize], fine: &[usize]) -> Vec<Unit> {
    // Tests not built here, and in a test binary `main` and what it makes.
    let mut left_out: std::collections::BTreeSet<u32> = p
        .tests
        .iter()
        .filter(|t| !test_drops.contains(&t.2))
        .map(|t| t.1.0)
        .collect();
    if let Some(main) = p.main.filter(|_| !test_drops.is_empty()) {
        let made_by_main = |mut f: FnId| loop {
            if f == main {
                return true;
            }
            match p.funcs[f.0 as usize].parent {
                Some((parent, _)) => f = parent,
                None => return false,
            }
        };
        left_out.extend((0..p.funcs.len() as u32).filter(|&i| made_by_main(FnId(i))));
    }
    let mut by_file: std::collections::BTreeMap<u32, Vec<FnId>> = Default::default();
    let mut instances = Vec::new();
    // Each symbol goes in one unit: the same generic instance can be
    // reached as two functions, and two parts defining it wouldn't link.
    let mut symbols = std::collections::BTreeSet::new();
    for (i, f) in p.funcs.iter().enumerate() {
        if left_out.contains(&(i as u32)) || f.check_only || !symbols.insert(f.symbol.as_str()) {
            continue;
        }
        if f.instance {
            instances.push(FnId(i as u32));
        } else {
            by_file
                .entry(f.span.file.0)
                .or_default()
                .push(FnId(i as u32));
        }
    }
    let mut out: Vec<Unit> = Vec::new();
    for (file, funcs) in by_file {
        let name = map.file(rain_diagnostics::FileId(file)).name.clone();
        let drop = p.funcs[funcs[0].0 as usize].drop;
        split_unit(p, &name, drop, funcs, fine.contains(&drop), &mut out);
    }
    if !instances.is_empty() {
        split_unit(
            p,
            "<generic instances>",
            0,
            instances,
            fine.contains(&0),
            &mut out,
        );
    }
    if !test_drops.is_empty() {
        out.push(Unit {
            name: "<tests>".into(),
            drop: 0,
            funcs: Vec::new(),
            // Then each property's `describe` function, which prints a
            // failing case's inputs.
            tests: p
                .tests
                .iter()
                .map(|t| test_drops.contains(&t.2).then_some(t.1))
                .chain(p.test_describe.iter().map(|(t, d)| {
                    p.tests
                        .iter()
                        .any(|x| x.1 == *t && test_drops.contains(&x.2))
                        .then_some(*d)
                }))
                .collect(),
            ptr_size: 8,
            dev: false,
            relative_sites: false,
            panic_abort: false,
            patch: None,
            inspect: false,
            eval_entry: None,
            embeds: false,
        });
    }
    if !p.embeds.is_empty() {
        out.push(Unit {
            name: "<embedded files>".into(),
            drop: 0,
            funcs: Vec::new(),
            tests: Vec::new(),
            ptr_size: 8,
            dev: false,
            relative_sites: false,
            panic_abort: false,
            patch: None,
            inspect: false,
            eval_entry: None,
            embeds: true,
        });
    }
    out
}

/// A function's size in MIR statements (and block ends).
fn func_weight(p: &Program, f: FnId) -> usize {
    let func = &p.funcs[f.0 as usize];
    func.blocks.iter().map(|b| b.stmts.len() + 1).sum::<usize>()
}

/// About how much work a unit is to compile: its functions' MIR statements.
/// Builds start the heaviest units first, so a big one (a file's long
/// `main`, say) doesn't start last and finish alone.
pub fn unit_weight(p: &Program, unit: &Unit) -> usize {
    unit.funcs.iter().map(|&f| func_weight(p, f)).sum::<usize>() + unit.tests.len()
}

/// A unit's size, in MIR statements, past which it may be split; and the
/// size at which it always is.
const SPLIT_MIN: usize = 600;
const SPLIT_MAX: usize = 2500;

/// With `fine` ([`test_units`]), a part ends after each function whose
/// symbol's hash says so (one in `FINE_EVERY`), and after one that brings
/// it to `FINE_MAX` statements. No smallest size: whether a function ends
/// a part depends only on that function, so an edit that changes a
/// function's size moves no cut (a cut that waited for a part to grow
/// would, and every cut after it with it).
const FINE_EVERY: u64 = 8;
const FINE_MAX: usize = 800;

/// Adds the units for `funcs` (one file's, or the generic instances), split
/// into parts so big files compile on several threads. A part may end after
/// a function once it holds `SPLIT_MIN` statements, when a hash of that
/// function's symbol says so (one in four), and must end at `SPLIT_MAX`;
/// the cuts depend on the functions, not their positions, so adding or
/// growing a function changes the part it's in and, until a cut falls
/// where it fell before, the parts after it. With `fine`, smaller parts
/// cut so that a change stays in its part (`FINE_EVERY`). Parts after the
/// first are named `FILE (part N)`.
fn split_unit(
    p: &Program,
    name: &str,
    drop: usize,
    funcs: Vec<FnId>,
    fine: bool,
    out: &mut Vec<Unit>,
) {
    let weight = |f: FnId| func_weight(p, f);
    let marked = |f: FnId, every: u64| -> bool {
        // FNV-1a: stable across Rust versions and machines.
        let mut h: u64 = 0xcbf29ce484222325;
        for b in p.funcs[f.0 as usize].symbol.bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
        }
        h.is_multiple_of(every)
    };
    let cut_after = |f: FnId, size: usize| -> bool {
        if fine {
            size >= FINE_MAX || marked(f, FINE_EVERY)
        } else {
            size >= SPLIT_MAX || (size >= SPLIT_MIN && marked(f, 4))
        }
    };
    let mut part: Vec<FnId> = Vec::new();
    let mut size = 0;
    let mut n = 1;
    let push = |part: Vec<FnId>, n: &mut usize, out: &mut Vec<Unit>| {
        let name = if *n == 1 {
            name.to_string()
        } else {
            format!("{name} (part {n})")
        };
        out.push(Unit {
            name,
            drop,
            funcs: part,
            tests: Vec::new(),
            ptr_size: 8,
            dev: false,
            relative_sites: false,
            panic_abort: false,
            patch: None,
            inspect: false,
            eval_entry: None,
            embeds: false,
        });
        *n += 1;
    };
    for f in funcs {
        size += weight(f);
        part.push(f);
        if cut_after(f, size) {
            push(std::mem::take(&mut part), &mut n, out);
            size = 0;
        }
    }
    if !part.is_empty() || n == 1 {
        push(part, &mut n, out);
    }
}

/// The LLVM IR of one unit. `all` is every unit of the program.
pub fn unit_ir(p: &Program, map: &SourceMap, unit: &Unit, all: &[Unit]) -> String {
    ir::unit_ir(p, map, unit, all)
}

/// Gives internal linkage to the functions of the program's own drop that
/// no other of its units refers to, as a Rust binary crate's are: LLVM
/// then knows every call to them, so it inlines a function called once
/// (nbody's `advance` into `main`) and drops what it inlined. `units` are
/// drop 0's units of a release build, with their IR in `irs`, in the same
/// order, and in a test build the test drop's (`test/`), whose calls count
/// but whose functions keep their linkage. Generic instances keep theirs,
/// since the objects of other drops' libraries call them; no other drop
/// calls a drop 0 function. A unit's IR now depends on which of its
/// functions the drop's other units call, so a change to that rebuilds the
/// unit too.
pub fn internalize(p: &Program, units: &[&Unit], irs: &mut [String]) {
    let mentions: Vec<std::collections::BTreeSet<String>> =
        irs.iter().map(|ir| mentions(ir)).collect();
    let internal = internal_sets(p, units, &mentions);
    for (ir, syms) in irs.iter_mut().zip(internal) {
        apply_internal(ir, &syms);
    }
}

/// The symbols a unit's IR mentions (`@"SYMBOL"`): what [`internalize`]
/// counts as calls from that unit.
pub fn mentions(ir: &str) -> std::collections::BTreeSet<String> {
    let mut set = std::collections::BTreeSet::new();
    let mut rest = ir;
    while let Some(i) = rest.find("@\"") {
        rest = &rest[i + 2..];
        let Some(j) = rest.find('"') else { break };
        set.insert(rest[..j].to_string());
        rest = &rest[j + 1..];
    }
    set
}

/// For each of `units` (as [`internalize`] takes them), the symbols of its
/// functions that get internal linkage: those no other unit's IR mentions
/// (`mentions`, in the same order).
pub fn internal_sets(
    p: &Program,
    units: &[&Unit],
    mentions: &[std::collections::BTreeSet<String>],
) -> Vec<Vec<String>> {
    let mut internal: Vec<Vec<String>> = vec![Vec::new(); units.len()];
    for (k, u) in units.iter().enumerate() {
        if u.drop != 0 {
            continue;
        }
        for id in &u.funcs {
            let f = &p.funcs[id.0 as usize];
            if f.instance || u.patch.is_some() || u.dev {
                continue;
            }
            let sym = f.symbol.as_str();
            if !mentions
                .iter()
                .enumerate()
                .any(|(j, m)| j != k && m.contains(sym))
            {
                internal[k].push(sym.to_string());
            }
        }
    }
    internal
}

/// Gives the functions `syms` of a unit's IR internal linkage.
pub fn apply_internal(ir: &mut String, syms: &[String]) {
    if syms.is_empty() {
        return;
    }
    let mut out = String::with_capacity(ir.len() + syms.len() * 9);
    let syms: std::collections::BTreeSet<String> =
        syms.iter().map(|s| format!(" @\"{s}\"(")).collect();
    for line in ir.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("define ")
            && !rest.starts_with("internal ")
            && !rest.starts_with("available_externally ")
            && line
                .find(" @\"")
                .and_then(|i| line[i..].find("\"(").map(|j| &line[i..i + j + 2]))
                .is_some_and(|name| syms.contains(name))
        {
            out.push_str("define internal ");
            out.push_str(rest);
        } else {
            out.push_str(line);
        }
    }
    *ir = out;
}

#[cfg(test)]
mod build_id_tests {
    /// The object-cache keys' build id names the backend's sources and the
    /// LLVM linked (security review, finding 28).
    #[test]
    fn build_id_names_sources_and_llvm() {
        let id = super::build_id();
        let (hash, llvm) = id.split_once(' ').expect("hash and version");
        assert_eq!(hash.len(), 16, "{id}");
        assert!(llvm.starts_with("llvm 22."), "{id}");
    }
}
