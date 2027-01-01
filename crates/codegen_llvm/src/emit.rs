//! LLVM IR text to object code, through LLVM's C API (inkwell).

use inkwell::OptimizationLevel;
use inkwell::context::Context;
use inkwell::memory_buffer::MemoryBuffer;
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{
    CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine,
};

/// How to compile.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Options {
    /// Instrument with AddressSanitizer (link with `-fsanitize=address`).
    pub sanitize_address: bool,
    /// Target triple; `None` for LLVM's default for the host. The driver
    /// passes the C compiler's, so objects match what the linker expects
    /// (on macOS the OS version in LLVM's default can differ).
    pub triple: Option<String>,
    /// The dev flavor (`rain dev`, `--fast`): lightly optimized (`-O1`),
    /// and every function reached through a slot that a patch can change
    /// (docs/dev.md).
    pub dev: bool,
    /// With `dev`: frame tables, safe points and vtable indexes, so `rain
    /// dev --api` can stop the program and read its locals (docs/dev.md).
    pub inspect: bool,
    /// With `dev`, for the programs `rain dev` runs and patches: each panic
    /// site records its span relative to its function's start, and the
    /// function's symbol, instead of the rendered location and source, so
    /// a function that only moved in its file keeps its code; `rain dev`
    /// renders the report (docs/dev.md, "Panic positions").
    pub relative_sites: bool,
    /// `panic: abort` (rain.yml) or `--panic=abort`: a panic ends the
    /// process at once, as Rust's `panic = "abort"` does, so functions get
    /// no landing pads or unwind tables, and the runtime is compiled with
    /// `RAIN_PANIC_ABORT` (SPEC §7).
    pub panic_abort: bool,
}

/// The dev flavor's passes, with codegen at `-O1` too: measured
/// as quick to build as `-O0` for a whole
/// program, and close to `-O2`'s speed. Inlining can't stop a swap: bodies
/// are only reached through their slots. Part of the cache key.
pub const DEV_PASSES: &str = "default<O1>";

/// Release builds' passes: `-O3`, as `rustc -C opt-level=3` and `clang
/// -O3` run. Over `-O2` it inlines more into hot loops (a call site in a
/// loop may cost up to 525 instead of 225), which small functions with
/// overflow checks need: each check's panic path is a call with several
/// arguments. Part of the cache key.
pub const RELEASE_PASSES: &str = "default<O3>";

/// The CPU objects are compiled for: the one `clang` and `rustc` pick for
/// the triple. Apple's arm64 Macs all have at least an M1, so code there
/// is scheduled for it; elsewhere LLVM's default for the triple (an empty
/// name). Fixed per triple, so builds stay the same on any machine.
fn target_cpu(triple: &str) -> &'static str {
    if (triple.starts_with("arm64-apple") || triple.starts_with("aarch64-apple"))
        && (triple.contains("macos") || triple.contains("darwin"))
    {
        "apple-m1"
    } else {
        ""
    }
}

/// LLVM's default target triple for the host.
pub fn target_triple() -> String {
    TargetMachine::get_default_triple()
        .as_str()
        .to_string_lossy()
        .into_owned()
}

/// Parses IR text into a module of `ctx`.
///
/// LLVM reads the text where it is, from a buffer over `ir`, rather than
/// from a copy: inkwell 0.11 forgets the buffer it hands to
/// `LLVMParseIRInContext2`, which with LLVM 22 no longer takes it over, so
/// a copied buffer (`create_from_memory_range_copy`) was never freed. That
/// leaked every unit's IR once per compile, which `rain dev` does for each
/// patch, for days. Now only the buffer's small header is
/// forgotten, and the text is freed here with `ir`.
///
/// LLVM's lexer reads the byte just past the text and expects a NUL there,
/// so one is pushed onto `ir` first and left out of the buffer's range: it
/// sits in `ir`'s own memory, which outlives the parse.
fn parse_ir<'ctx>(
    ctx: &'ctx Context,
    mut ir: String,
    name: &str,
) -> Result<inkwell::module::Module<'ctx>, String> {
    let len = ir.len();
    ir.push('\0');
    let buf = MemoryBuffer::create_from_memory_range(&ir.as_bytes()[..len], name);
    ctx.create_module_from_ir(buf).map_err(|e| e.to_string())
}

fn machine(opts: &Options) -> Result<TargetMachine, String> {
    // Units compile on several threads; LLVM's targets are registered
    // once, before any of them starts.
    static INIT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        let config = InitializationConfig::default();
        Target::initialize_native(&config)?;
        Target::initialize_webassembly(&config);
        Target::initialize_x86(&config);
        Target::initialize_aarch64(&config);
        Ok(())
    })
    .clone()?;
    let triple = match &opts.triple {
        Some(t) => inkwell::targets::TargetTriple::create(t),
        None => TargetMachine::get_default_triple(),
    };
    let target = Target::from_triple(&triple).map_err(|e| e.to_string())?;
    // The default CPU for the triple rather than the host's exact model,
    // so the same input gives the same object on any machine.
    let cpu = target_cpu(&triple.as_str().to_string_lossy());
    target
        .create_target_machine(
            &triple,
            cpu,
            "",
            if opts.dev {
                OptimizationLevel::Less
            } else {
                OptimizationLevel::Default
            },
            RelocMode::PIC,
            CodeModel::Default,
        )
        .ok_or_else(|| "LLVM couldn't create a target machine for this host".to_string())
}

/// Whether `triple` makes ELF objects (Linux, the BSDs).
fn is_elf(triple: &str) -> bool {
    !["apple", "darwin", "windows", "wasm"]
        .iter()
        .any(|t| triple.contains(t))
}

/// Whether `triple` makes COFF objects (Windows).
fn is_coff(triple: &str) -> bool {
    triple.contains("windows") || triple.contains("mingw") || triple.contains("win32")
}

/// Gives every definition that may be repeated in other objects
/// (`linkonce_odr`, `weak_odr`: vtables shared by every unit) a COMDAT of
/// its own, as clang does on Windows. ELF and Mach-O linkers merge such
/// symbols by name; without a COMDAT LLVM writes a COFF weak external,
/// which `lld-link` and MSVC's `link.exe` report as a duplicate once two
/// objects define it.
fn coff_comdats(module: &inkwell::module::Module) {
    use inkwell::comdat::ComdatSelectionKind;
    use inkwell::module::Linkage;
    let shared = |l: Linkage| {
        matches!(
            l,
            Linkage::LinkOnceODR | Linkage::LinkOnceAny | Linkage::WeakODR | Linkage::WeakAny
        )
    };
    let mut values: Vec<inkwell::values::GlobalValue> = Vec::new();
    values.extend(
        module
            .get_functions()
            .filter(|f| f.count_basic_blocks() > 0)
            .map(|f| f.as_global_value()),
    );
    values.extend(module.get_globals().filter(|g| !g.is_declaration()));
    for v in values {
        if !shared(v.get_linkage()) || v.get_comdat().is_some() {
            continue;
        }
        let name = v.get_name().to_string_lossy().into_owned();
        let c = module.get_or_insert_comdat(&name);
        c.set_selection_kind(ComdatSelectionKind::Any);
        v.set_comdat(c);
    }
}

/// Puts each function and global in a section of its own, named as
/// `-ffunction-sections -fdata-sections` would (`.text.f`, `.rodata.x`),
/// so the linker's `--gc-sections` can drop what nothing uses.
/// Mach-O needs none of this: its linker strips per symbol.
fn sections_per_symbol(module: &inkwell::module::Module) {
    use inkwell::values::AnyValue;
    for f in module.get_functions() {
        if f.count_basic_blocks() > 0 && f.get_section().is_none() {
            let name = f.get_name().to_string_lossy();
            f.set_section(Some(&format!(".text.{name}")));
        }
    }
    for g in module.get_globals() {
        if g.is_declaration() || g.get_section().is_some() {
            continue;
        }
        let name = g.get_name().to_string_lossy().into_owned();
        let zero = g.get_initializer().is_none_or(|v| {
            let text = v.print_to_string().to_string();
            text == "zeroinitializer"
                || text.ends_with(" zeroinitializer")
                || text.ends_with(" 0")
                || text.ends_with(" null")
                || text.ends_with(" false")
        });
        // A constant holding addresses needs relocating when loaded, so it
        // goes where those are (`.data.rel.ro`), as C compilers put it.
        let pointers = g
            .get_value_type()
            .print_to_string()
            .to_string()
            .contains("ptr");
        let prefix = match (g.is_thread_local(), g.is_constant()) {
            (true, _) if zero => ".tbss",
            (true, _) => ".tdata",
            (false, true) if pointers => ".data.rel.ro",
            (false, true) => ".rodata",
            (false, false) if zero => ".bss",
            (false, false) => ".data",
        };
        g.set_section(Some(&format!("{prefix}.{name}")));
    }
}

/// How long each step of [`compile_timed`] took, for `RAIN_TIMINGS`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Phases {
    /// Parsing and verifying the IR text (and the target machine).
    pub parse: std::time::Duration,
    /// The optimization passes.
    pub passes: std::time::Duration,
    /// Giving ELF symbols their own sections.
    pub sections: std::time::Duration,
    /// Code generation into the object file.
    pub emit: std::time::Duration,
}

/// Optimizes one unit's IR and returns the object file's bytes. An error
/// here is a compiler bug (the IR didn't parse or verify).
pub fn compile(ir: &str, name: &str, opts: &Options) -> Result<Vec<u8>, String> {
    compile_timed(ir, name, opts).map(|(obj, _)| obj)
}

/// Like [`compile`], and how long each step took.
pub fn compile_timed(ir: &str, name: &str, opts: &Options) -> Result<(Vec<u8>, Phases), String> {
    let mut phases = Phases::default();
    let mut clock = std::time::Instant::now();
    let mut lap = |d: &mut std::time::Duration| {
        let now = std::time::Instant::now();
        *d = now - clock;
        clock = now;
    };
    let tm = machine(opts)?;
    let ctx = Context::create();
    // The target's data layout before parsing, not after: loads, stores
    // and allocas without an explicit alignment get their type's alignment
    // from the layout in force when they are parsed, and LLVM's default
    // aligns `i64` to 4 bytes, not 8.
    let layout = tm.get_target_data().get_data_layout();
    let ir = format!(
        "target datalayout = \"{}\"\n{ir}",
        layout.as_str().to_string_lossy()
    );
    let module = parse_ir(&ctx, ir, name).map_err(|e| format!("invalid IR for {name}: {e}"))?;
    module.set_triple(&tm.get_triple());
    module.set_data_layout(&tm.get_target_data().get_data_layout());
    module
        .verify()
        .map_err(|e| format!("invalid IR for {name}: {e}"))?;
    if is_coff(&tm.get_triple().as_str().to_string_lossy()) {
        coff_comdats(&module);
    }
    // Stack probes: a function whose frame is bigger than a page touches
    // each page as it grows the stack, so it can't step over a fiber's
    // guard page into memory below it (security review 2026-10-30). WASM
    // has no guard pages to probe. Windows probes every function's frame
    // over a page already (`__chkstk`), and there LLVM reads the attribute
    // as the name of the function to call, so it isn't set.
    let target = tm.get_triple().as_str().to_string_lossy().into_owned();
    if !target.contains("wasm") && !is_coff(&target) {
        for f in module.get_functions() {
            if f.count_basic_blocks() > 0 {
                f.add_attribute(
                    inkwell::attributes::AttributeLoc::Function,
                    ctx.create_string_attribute("probe-stack", "inline-asm"),
                );
            }
        }
    }
    let passes = if opts.sanitize_address {
        for f in module.get_functions() {
            if f.count_basic_blocks() > 0 {
                let kind =
                    inkwell::attributes::Attribute::get_named_enum_kind_id("sanitize_address");
                f.add_attribute(
                    inkwell::attributes::AttributeLoc::Function,
                    ctx.create_enum_attribute(kind, 0),
                );
            }
        }
        "default<O1>,asan"
    } else if opts.dev {
        DEV_PASSES
    } else {
        RELEASE_PASSES
    };
    lap(&mut phases.parse);
    module
        .run_passes(passes, &tm, PassBuilderOptions::create())
        .map_err(|e| format!("LLVM passes failed for {name}: {e}"))?;
    // For debugging the compiler and for codegen tests: the optimized IR
    // of each unit compiled (cached objects aren't compiled again).
    if let Some(dir) = std::env::var_os("RAIN_DUMP_OPT_IR") {
        let file: String = name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(
            std::path::Path::new(&dir).join(format!("{file}.ll")),
            module.print_to_string().to_string(),
        );
    }
    lap(&mut phases.passes);
    let triple = tm.get_triple().as_str().to_string_lossy().into_owned();
    // Dev builds keep everything: a patch may call what nothing did.
    if is_elf(&triple) && !opts.dev {
        sections_per_symbol(&module);
    }
    lap(&mut phases.sections);
    let out = tm
        .write_to_memory_buffer(&module, FileType::Object)
        .map_err(|e| format!("LLVM couldn't emit {name}: {e}"))?;
    let obj = out.as_slice().to_vec();
    lap(&mut phases.emit);
    Ok((obj, phases))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Windows targets make COFF objects for their machine, and a
    /// definition other objects may repeat (a shared vtable) gets a COMDAT,
    /// so the linker keeps one copy instead of reporting a duplicate.
    #[test]
    fn windows_objects_are_coff_with_comdats() {
        let ir = "@vt = linkonce_odr constant [1 x ptr] [ptr @f]
@depth = thread_local global i64 0
define linkonce_odr i64 @f() noinline {
  %d = load i64, ptr @depth
  ret i64 %d
}
define ptr @g() {
  %r = call i64 @f()
  store i64 %r, ptr @depth
  ret ptr @vt
}
";
        for (triple, machine) in [
            ("x86_64-pc-windows-msvc", [0x64, 0x86]),
            ("aarch64-pc-windows-msvc", [0x64, 0xaa]),
            ("x86_64-w64-windows-gnu", [0x64, 0x86]),
            ("aarch64-w64-windows-gnu", [0x64, 0xaa]),
        ] {
            let opts = Options {
                triple: Some(triple.into()),
                ..Options::default()
            };
            let obj = compile(ir, "coff", &opts).unwrap();
            // A COFF object starts with its machine type.
            assert_eq!(obj[..2], machine, "{triple}");
            // `f` and `vt` each in a COMDAT section
            // (`IMAGE_SCN_LNK_COMDAT`); without one they'd be weak externals.
            let u16_at = |o: usize| u16::from_le_bytes([obj[o], obj[o + 1]]) as usize;
            let sections = u16_at(2);
            let table = 20 + u16_at(16);
            let comdats = (0..sections)
                .filter(|k| {
                    let o = table + 40 * k + 36;
                    u32::from_le_bytes([obj[o], obj[o + 1], obj[o + 2], obj[o + 3]]) & 0x1000 != 0
                })
                .count();
            assert_eq!(comdats, 2, "{triple}");
            let ctx = Context::create();
            let module = parse_ir(&ctx, ir.to_string(), "coff").unwrap();
            coff_comdats(&module);
            let text = module.print_to_string().to_string();
            assert!(text.contains("$f = comdat any"), "{text}");
            assert!(text.contains("$vt = comdat any"), "{text}");
            assert!(!text.contains("$g = comdat"), "{text}");
        }
        // Frames over a page are probed with Windows' own `__chkstk`, not
        // a call to a function named after the ELF/Mach-O attribute.
        let big = "declare void @use(ptr)
define void @big() {
  %a = alloca [20000 x i8]
  call void @use(ptr %a)
  ret void
}
";
        for triple in ["x86_64-pc-windows-msvc", "aarch64-w64-windows-gnu"] {
            let opts = Options {
                triple: Some(triple.into()),
                ..Options::default()
            };
            let obj = compile(big, "probe", &opts).unwrap();
            let has = |s: &[u8]| obj.windows(s.len()).any(|w| w == s);
            assert!(has(b"__chkstk"), "{triple}");
            assert!(!has(b"inline-asm"), "{triple}");
        }
        // Other targets keep their objects as they were.
        assert!(!is_coff("arm64-apple-macosx14.0.0"));
        assert!(!is_coff("x86_64-unknown-linux-gnu"));
        assert!(!is_coff("wasm32-wasip1"));
    }

    /// ELF objects get a section per function and global, named as C
    /// compilers name them, so `--gc-sections` can drop unused ones.
    #[test]
    fn elf_objects_have_a_section_per_symbol() {
        let ir = "@msg = private unnamed_addr constant [3 x i8] c\"hi\\00\"
@table = constant [1 x ptr] [ptr @f]
@count = global i64 0
@seen = global i64 7
@depth = thread_local global i64 0
define i64 @f() {
  %v = load i64, ptr @count
  %d = load i64, ptr @depth
  %s = add i64 %v, %d
  ret i64 %s
}
define ptr @g() {
  ret ptr @msg
}
";
        let opts = Options {
            triple: Some("x86_64-unknown-linux-gnu".into()),
            ..Options::default()
        };
        let obj = compile(ir, "sections", &opts).unwrap();
        let has = |s: &str| obj.windows(s.len()).any(|w| w == s.as_bytes());
        for s in [
            ".text.f\0",
            ".text.g\0",
            ".data.rel.ro.table",
            ".bss.count",
            ".data.seen",
            ".tbss.depth",
        ] {
            assert!(has(s), "no section {s}");
        }
        // Mach-O objects keep the usual sections; its linker strips per symbol.
        let mac = Options {
            triple: Some("arm64-apple-macosx14.0.0".into()),
            ..Options::default()
        };
        let obj = compile(ir, "sections", &mac).unwrap();
        assert!(!obj.windows(7).any(|w| w == b".text.f"));
    }
}
