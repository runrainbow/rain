//! The `rain` command-line tool.
//!
//! Exit codes: 0 success, 1 the input has errors, 2 usage error or a command
//! that isn't implemented yet.

mod audit;
mod audit_copies;
mod audit_panics;
mod build_record;
mod cache;
mod cache_cmd;
mod caps;
mod check_cache;
mod clone_lint;
mod context;
mod core;
mod dev;
mod dev_api;
mod doc;
mod doc_comments;
mod doclint;
mod drop;
mod dump;
mod edit;
mod embed;
mod export;
mod fix;
mod float;
mod iface;
mod index;
mod index_query;
mod interface;
mod lock;
mod macho;
mod manifest;
mod mcp;
mod merge;
mod native;
mod native_dev;
mod native_inspect;
mod native_tests;
mod new;
mod panic;
mod property;
mod query;
mod refactor;
mod requirements;
mod ripple;
mod store;
mod sys;
mod target_check;
mod test_cache;
mod testing;
mod touches;
mod unit_keys;
mod yaml;

use clap::{Parser, Subcommand, ValueEnum};
use rain_diagnostics::codes::{self, E0001, E0003};
use rain_diagnostics::{Diagnostic, Severity, SourceMap, Span, render};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// `rain --version`: the version, then the commit the compiler was built
/// from and that commit's date (`0.1.33 (e7ad1e2 2026-11-23)`; the hash ends
/// in `-dirty` when tracked files had changed), from build.rs.
const VERSION: &str = if RAIN_BUILD_FACTS.is_empty() {
    env!("CARGO_PKG_VERSION")
} else {
    concat!(
        env!("CARGO_PKG_VERSION"),
        " (",
        env!("RAIN_BUILD_FACTS"),
        ")"
    )
};
const RAIN_BUILD_FACTS: &str = env!("RAIN_BUILD_FACTS");

/// Rain: Readable, AI-Native.
#[derive(Parser)]
#[command(name = "rain", version = VERSION, about, max_term_width = 100)]
struct Cli {
    #[command(subcommand)]
    command: Command,
    /// Use only what rain.lock and the cache already have: never fetch a
    /// git dependency (one that isn't cached is an error). The same as
    /// RAIN_OFFLINE=1 in the environment.
    #[arg(long, global = true)]
    offline: bool,
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum Format {
    /// For people.
    #[default]
    Human,
    /// One JSON object on stdout (format in docs/diagnostics.md).
    Json,
}

/// A target other than the host (SPEC §13).
#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Target {
    /// WebAssembly for WASI (preview 1): one thread, no fibers, sockets or
    /// C calls; runs in Wasmtime, or in a browser with a WASI shim.
    #[value(name = "wasm32-wasi")]
    Wasm32Wasi,
    /// 64-bit Windows on x86_64 with Microsoft's C runtime and linker
    /// conventions (MSVC). Compiles to COFF objects; nothing links yet.
    ///
    #[value(name = "x86_64-pc-windows-msvc")]
    X86_64WindowsMsvc,
    /// 64-bit Windows on Arm (MSVC conventions). Objects only, as above.
    #[value(name = "aarch64-pc-windows-msvc")]
    Aarch64WindowsMsvc,
    /// 64-bit Windows on x86_64 with MinGW-w64's conventions (LLVM's
    /// `x86_64-w64-windows-gnu`): makes `NAME.exe` with llvm-mingw
    /// (docs/native.md); one thread for now (E0910).
    #[value(name = "x86_64-pc-windows-gnu")]
    X86_64WindowsGnu,
    /// 64-bit Windows on Arm with MinGW-w64's conventions (LLVM's
    /// `aarch64-w64-windows-gnu`), as above.
    #[value(name = "aarch64-pc-windows-gnu")]
    Aarch64WindowsGnu,
}

impl Target {
    /// The LLVM triple objects are compiled for, for a Windows target.
    fn windows_triple(self) -> Option<&'static str> {
        match self {
            Target::Wasm32Wasi => None,
            Target::X86_64WindowsMsvc => Some("x86_64-pc-windows-msvc"),
            Target::Aarch64WindowsMsvc => Some("aarch64-pc-windows-msvc"),
            Target::X86_64WindowsGnu => Some("x86_64-w64-windows-gnu"),
            Target::Aarch64WindowsGnu => Some("aarch64-w64-windows-gnu"),
        }
    }
}

/// Records `--target` for this command; a Windows target also gives the
/// core library its LLP64 C names (`LibC::Long` is `Int32`).
fn set_target(t: Target) {
    if t.windows_triple().is_some() {
        core::set_llp64();
    }
    let _ = TARGET.set(t);
}

/// The target of this command (`--target`), if not the host.
static TARGET: std::sync::OnceLock<Target> = std::sync::OnceLock::new();

/// Whether this command builds the dev flavor (`--fast`).
static FAST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `--panic`.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum PanicMode {
    /// A panic ends its fiber, which unwinds (the default).
    Unwind,
    /// A panic ends the program.
    Abort,
}

/// Sets what a panic does for this command: `--panic`, else the main
/// drop's rain.yml (`drop::MAIN_PANIC_ABORT`, read when it's loaded).
fn set_panic(mode: Option<PanicMode>) {
    if let Some(m) = mode {
        let _ = PANIC_FLAG.set(m == PanicMode::Abort);
    }
}

/// `--panic`, if given.
static PANIC_FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Whether this command's builds have `panic: abort`: `--panic`, else the
/// main drop's rain.yml.
pub fn panic_abort() -> bool {
    PANIC_FLAG
        .get()
        .copied()
        .unwrap_or_else(|| drop::MAIN_PANIC_ABORT.load(std::sync::atomic::Ordering::Relaxed))
}

fn wasm() -> bool {
    TARGET.get() == Some(&Target::Wasm32Wasi)
}

/// The LLVM triple of this command's Windows target, if it has one.
fn windows() -> Option<&'static str> {
    TARGET.get().and_then(|t| t.windows_triple())
}

/// Whether this command's target is Windows with MinGW-w64's conventions,
/// which links; the MSVC ones compile objects only (E0911).
fn mingw() -> bool {
    windows().is_some_and(|t| t.ends_with("-windows-gnu"))
}

/// E0911: what a Windows target can't do yet. For the
/// MSVC targets `rain build` compiles the program's objects first
/// (`compiled`) and `rain run` stops after checking: there's no link step
/// for them.
fn windows_unavailable(what: &str, compiled: bool) -> rain_diagnostics::Diagnostic {
    let name = TARGET
        .get()
        .and_then(|t| t.to_possible_value())
        .map_or_else(|| "Windows".to_string(), |v| v.get_name().to_string());
    rain_diagnostics::Diagnostic::new(
        &rain_diagnostics::codes::E0911,
        format!(
            "{what} for {name} isn't available yet: the program {}, and that's as far as Rain goes for now",
            if compiled {
                "compiled to COFF objects"
            } else {
                "checked"
            }
        ),
    )
    .help("`x86_64-pc-windows-gnu` and `aarch64-pc-windows-gnu` build programs that run on Windows")
}

#[derive(Clone, Copy, ValueEnum)]
enum Sanitizer {
    /// AddressSanitizer: out-of-bounds and use-after-free checks, and leak
    /// checks where the platform supports them.
    Address,
}

#[derive(Subcommand)]
enum Command {
    /// Check a drop (a directory with rain.yml) or a single .rn file: syntax,
    /// names and requires so far.
    Check {
        /// Drop directory, rain.yml or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Output format for diagnostics.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Print what one layer of the compiler made of a program (for
    /// comparing the compiler with its port in Rain; formats may change).
    #[command(hide = true)]
    Dump {
        /// The layer: ast, hir, mir, ir, obj, diagnostics, syntax, input or codec.
        #[arg(value_enum)]
        layer: dump::Layer,
        /// Drop directory or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Every drop (dependencies, standard drops, the core library), not
        /// only the one at PATH.
        #[arg(long)]
        all_drops: bool,
        /// With `ir` and `obj`: the release flavor instead of the dev one.
        #[arg(long)]
        release: bool,
        /// With `hir`: check every signature but no function body (each
        /// body is left out, as a check cache that found it clean would).
        #[arg(long)]
        no_bodies: bool,
    },
    /// Explain an error code, or list every code.
    Explain {
        /// An error code such as E0801.
        code: Option<String>,
        /// Output format.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Run a program: a native dev build (the flavor `rain dev` runs), kept
    /// in the cache and reused while nothing changes.
    Run {
        /// Drop directory or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Format for compile errors and panic reports (both go to stderr).
        #[arg(long, value_enum, default_value_t)]
        format: Format,
        /// Print the MIR instead of running it (for debugging the compiler).
        #[arg(long, hide = true)]
        dump_mir: bool,
        /// Build an optimized binary (as `rain build` does) and run that
        /// instead. Output and panics are the same.
        #[arg(long)]
        release: bool,
        /// The dev flavor, which `rain run` builds anyway (kept so scripts
        /// that pass it still work).
        #[arg(long, conflicts_with = "release")]
        fast: bool,
        /// With --release: instrument the binary.
        #[arg(long, value_enum, requires = "release")]
        sanitize: Option<Sanitizer>,
        /// With --release: build for this target and run it there
        /// (`wasm32-wasi` runs in `wasmtime`, given the current directory
        /// only if it uses `fs.read` or `fs.write`, and the environment
        /// only with `env`).
        #[arg(long, value_enum, requires = "release")]
        target: Option<Target>,
        /// What a panic does: `unwind` (the default) ends only its fiber;
        /// `abort` ends the program, with no landing pads or unwind tables
        /// (SPEC §7). Overrides rain.yml's `panic:`.
        #[arg(long, value_enum)]
        panic: Option<PanicMode>,
        /// Arguments for the program (`Os.args`, `ARGV`), after `--`.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Build a native binary with the LLVM backend.
    Build {
        /// Drop directory or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Where to write the binary. Defaults to `bin/NAME` in a drop, or
        /// `./NAME` for a single file.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Output format: JSON lists the codegen units and whether each
        /// was compiled or reused from the cache.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
        /// Instrument the binary.
        #[arg(long, value_enum)]
        sanitize: Option<Sanitizer>,
        /// Build a shared library of the drop's `@[Export]` functions
        /// (`lib/libNAME.dylib` or `.so`) and its C header (`NAME.h` next
        /// to it), instead of a program.
        #[arg(long)]
        lib: bool,
        /// Build for this target: `wasm32-wasi` makes `NAME.wasm`; the
        /// Windows targets compile COFF objects and stop before linking
        /// (E0911).
        #[arg(long, value_enum, conflicts_with = "lib")]
        target: Option<Target>,
        /// Build lightly optimized (the dev flavor `rain dev` runs): quicker
        /// to build, a little slower to run.
        #[arg(long, conflicts_with_all = ["lib", "target", "sanitize"])]
        fast: bool,
        /// What a panic does: `unwind` (the default) ends only its fiber;
        /// `abort` ends the program, with no landing pads or unwind tables
        /// (SPEC §7). Overrides rain.yml's `panic:`.
        #[arg(long, value_enum)]
        panic: Option<PanicMode>,
    },
    /// Run a program as a native dev build, and keep it running as files
    /// change: edited function bodies swap in without a restart (SPEC §16).
    Dev {
        /// Drop directory or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Also serve the agent API (inspect, eval, snapshot, rollback) on
        /// 127.0.0.1; the port and token go to .rain/dev-api.json.
        #[arg(long)]
        api: bool,
        /// Threads for the program's fibers (`RAIN_THREADS`). One unless
        /// given, whatever the environment says, so snapshots work
        /// (docs/dev.md).
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=64))]
        threads: Option<u32>,
        /// What a panic does: `unwind` (the default) ends only its fiber;
        /// `abort` ends the program, with no landing pads or unwind tables
        /// (SPEC §7). Overrides rain.yml's `panic:`.
        #[arg(long, value_enum)]
        panic: Option<PanicMode>,
    },
    /// Create a new drop in a new folder: a program (`src/main.rn`), or a
    /// library (`src/NAME.rn`) with `--lib`. The folder's name is the
    /// drop's name.
    New {
        /// The folder to create, such as `greeter`; its name must be snake_case.
        path: PathBuf,
        /// A library other drops require, instead of a program.
        #[arg(long)]
        lib: bool,
    },
    /// Compile the standard library and the runtime into the cache now, so
    /// no program's first build waits for them (run once after installing).
    Setup {
        /// Also for builds with this sanitizer (`--sanitize address`).
        #[arg(long, value_enum)]
        sanitize: Option<Sanitizer>,
    },
    /// Show what's in the cache, or trim it (docs/cache.md).
    Cache {
        #[command(subcommand)]
        what: Option<CacheCommand>,
        /// Output format.
        #[arg(long, value_enum, default_value_t, global = true)]
        format: Format,
    },
    /// Fetch git dependencies again and rewrite rain.lock with the commits
    /// their pins name now (all of them, or those named).
    Update {
        /// Dependencies to update; all git dependencies when none are given.
        names: Vec<String>,
        /// Drop directory. Defaults to the drop containing the current directory.
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Run the drop's `test` blocks.
    Test {
        /// Drop directory, .rn file or folder of test files. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Only run tests whose name contains this.
        #[arg(long)]
        filter: Option<String>,
        /// Only run tests that are new, failed last time, or reach code that
        /// changed since the last `rain test`.
        #[arg(long)]
        affected: bool,
        /// Skip tests whose inputs (what they reach, by hash) haven't
        /// changed since they last passed with this compiler and these
        /// flags, and report them as cached (docs/testing.md, "Cached
        /// tests"). rain.yml's `test: cached: true` makes it the default.
        #[arg(long, conflicts_with = "no_cache")]
        cached: bool,
        /// Run every test even if rain.yml says `test: cached: true`.
        #[arg(long)]
        no_cache: bool,
        /// Output format: one JSON object on stdout with every result.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
        /// Run the standard library's doc examples instead: `core` (the
        /// prelude) or a standard drop's name.
        #[arg(long, hide = true)]
        std_docs: Option<String>,
        /// The seed `property` blocks draw their 100 cases from (default 0).
        #[arg(long)]
        seed: Option<u64>,
        /// Also run each `fuzz` block on mutated inputs for this many
        /// seconds (default 10); panicking inputs go to test/corpus/NAME/.
        #[arg(long, num_args = 0..=1, default_missing_value = "10")]
        fuzz: Option<u64>,
        /// Build the tests optimized, as `rain build` does, instead of as a
        /// dev build: same cases, shrinking and reports.
        #[arg(long)]
        release: bool,
        /// With --release: instrument the test binary.
        #[arg(long, value_enum, requires = "release")]
        sanitize: Option<Sanitizer>,
        /// Run up to this many tests at once, each in a process of its own
        /// (default: rain.yml's `test: jobs`, else one per core; 1 runs
        /// them one at a time). Results are reported in the same order
        /// either way.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
        jobs: Option<u64>,
        /// What a panic does: `unwind` (the default) ends only its fiber;
        /// `abort` ends the program, with no landing pads or unwind tables
        /// (SPEC §7). Overrides rain.yml's `panic:`.
        #[arg(long, value_enum)]
        panic: Option<PanicMode>,
    },
    /// Format .rn files in place (the one style; no options).
    Fmt {
        /// Files or directories. Defaults to the current drop's src/, or the
        /// current directory outside a drop.
        paths: Vec<PathBuf>,
        /// Don't write; exit 1 if any file isn't formatted.
        #[arg(long)]
        check: bool,
        /// Print the formatted file to stdout instead of writing it.
        #[arg(long)]
        stdout: bool,
        /// Output format for diagnostics and the file list.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Apply every fix marked "rain fix applies this", checking again until
    /// none are left.
    Fix {
        /// Drop directory or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Show the changes as a diff without writing them.
        #[arg(long)]
        dry_run: bool,
        /// Also keep copies: apply the `.clone` fixes of E0305 and E0306
        /// ("use a copy", "keep a copy"), which need a decision otherwise.
        #[arg(long)]
        copies: bool,
        /// Output format.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Answer questions about the code: signatures, types, references,
    /// what a change affects, derive expansion.
    Query {
        #[command(subcommand)]
        what: QueryCommand,
    },
    /// After a change, list every definition that depends on what changed
    /// (callers of callers too), innermost first, each with why (a
    /// signature it uses changed, or a body: it still checks but may mean
    /// something else) and the tests that reach it; check items off as you
    /// review them (docs/ripple.md). The list is kept for later sessions
    /// and other agents in the same folder; an item comes back when
    /// something under it, or the item itself, changes again.
    Ripple {
        /// Drop directory or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Check an item off: its name as `rain query definitions` gives
        /// it (`Cart#total`, `tax_for`) or its key (`shop|tax_for/1`).
        /// Repeat for several.
        #[arg(long, value_name = "NAME")]
        done: Vec<String>,
        /// Check off every item on the list.
        #[arg(long)]
        done_all: bool,
        /// Start the list from a snapshot (`rain query snapshot FILE`, or a
        /// `rain query definitions --format=json` listing) instead of from
        /// where it started; marks already made are kept. Given an export
        /// (`--export`), the list starts where the exported one did, put
        /// onto the code as it is now (how a list is carried across a
        /// sync).
        #[arg(long, value_name = "SNAPSHOT")]
        since: Option<PathBuf>,
        /// Exit 1 while items are left to review (0 when none are), for
        /// CI; the output is the same.
        #[arg(long)]
        check: bool,
        /// Print the list's export instead of the list: one JSON object
        /// with where it starts and its review marks, for another folder
        /// (docs/ripple.md).
        #[arg(long)]
        export: bool,
        /// Merge the review marks of an export (`-` reads standard input);
        /// a folder without a list yet starts where the exported one did.
        #[arg(long, value_name = "FILE")]
        import: Option<PathBuf>,
        /// Output format: one JSON object on stdout.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Serve Rain's agent tools (context, check, fix, test, query, ripple,
    /// doc, explain, audit) over the Model Context Protocol on stdin and
    /// stdout, for agent harnesses such as Claude Code (docs/mcp.md). Each
    /// tool returns what `rain COMMAND --format=json` prints; paths outside
    /// the drop are refused.
    Mcp {
        /// Where to start: the drop is the nearest folder at or above it
        /// with a rain.yml. Defaults to the current directory.
        path: Option<PathBuf>,
        /// Also offer the tools that change files or run the drop's code:
        /// `test`, `ripple_done`, `snapshot`, and `fix` without a dry run.
        #[arg(long)]
        allow_writes: bool,
        /// Stop a tool call that runs longer than this many seconds (0:
        /// never).
        #[arg(long, value_name = "SECS", default_value_t = 600)]
        timeout: u64,
    },
    /// Print a drop's documentation. `--brief` lists every public
    /// signature without bodies.
    Doc {
        /// Drop directory or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Signatures only (the only form so far).
        #[arg(long)]
        brief: bool,
        /// Output format: JSON gives the same declarations as strings.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// The surface one file relies on, for agents: for each of its
    /// requires, where it comes from, its capabilities, and the signatures
    /// and doc comments the file can use, without bodies. Works while the
    /// file doesn't compile (docs/context.md).
    Context {
        /// A .rn file. Defaults to the current drop's entry file; a drop
        /// folder means its entry file.
        file: Option<PathBuf>,
        /// Output format: one JSON object on stdout.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
        /// Cut to about this many tokens (estimated as bytes / 4): docs
        /// first, then whole requires to one line, from the last require
        /// back. Every require is still named.
        #[arg(long)]
        budget: Option<usize>,
        /// Also list the core prelude (String, Array, Hash, ...), which
        /// every file sees without a require.
        #[arg(long)]
        prelude: bool,
    },
    /// Print a drop's interface file as text: what it offers dependents,
    /// its hashes and dependencies (docs/interfaces.md). Names a drop of the
    /// current project (a dependency, a standard drop or `core`) or an
    /// interface file; without one, lists the project's drops and whether
    /// each has an up-to-date interface file.
    Interface {
        /// A drop's name, or the path of an interface file (`.json` or `.bin`).
        drop: Option<String>,
        /// Output format: the JSON file itself.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
        /// The project to look in. Defaults to the current directory's.
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// List each drop's capabilities (listed, used, granted), unsafe blocks and C imports.
    Audit {
        /// Drop directory or .rn file. Defaults to the drop containing the current directory.
        path: Option<PathBuf>,
        /// Instead, every place a request handler (or, with none, `main`)
        /// can still panic, with the calls that reach it.
        #[arg(long)]
        panics: bool,
        /// Instead, every place a `String` that's only lent (or a constant)
        /// is copied because the code keeps it.
        #[arg(long, conflicts_with = "panics")]
        copies: bool,
        /// Output format: JSON for tools.
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Rename a type, function, method or constant, and every use of it the
    /// checker finds (docs/edit.md): `rain rename Cart Basket`,
    /// `rain rename Cart#total/0 sum`. Not a text search: another thing of
    /// the same name stays, and comments and strings that say the old name
    /// are listed, not changed. All or nothing; then checks the drop. The
    /// same as `rain edit`'s rename op, without a hash. Exits 1 when
    /// nothing was written or the check has errors.
    Rename {
        /// What to rename: its key, as `rain query show` takes it (`Cart`,
        /// `Geo::Point`, `Cart#total/0`, `tax_for`, `Geo::LIMIT`).
        old: String,
        /// The new name.
        new: String,
        /// Drop directory or the .rn file it's in. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Don't check the drop afterwards.
        #[arg(long)]
        no_check: bool,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Edit definitions by key, only if they're still what was read
    /// (docs/edit.md): `--def KEY --old TEXT --new TEXT` changes a few
    /// words or lines of one; `--def KEY --expect HASH` replaces it with the text
    /// on standard input (the hash from `rain query show`); `--edits JSON`
    /// or `--batch FILE` applies a list (replace, replace_in, remove,
    /// add_after, add_in, add_to_file, ...) as one: a stale hash or a syntax error writes
    /// nothing. Then checks the drop. Exits 1 when nothing was written or
    /// the check has errors.
    Edit {
        /// The definition to replace (or remove, with --remove).
        #[arg(long = "def", value_name = "KEY")]
        key: Option<String>,
        /// The hash `rain query show` gave for it.
        #[arg(long, alias = "hash")]
        expect: Option<String>,
        /// A small edit: text in the definition to replace with --new,
        /// exactly as it is there. It must be there once (or give --all);
        /// --expect isn't needed. Repeat --old and --new for several.
        #[arg(
            long,
            value_name = "TEXT",
            allow_hyphen_values = true,
            requires = "key",
            conflicts_with_all = ["remove", "edits", "batch"]
        )]
        old: Vec<String>,
        /// What replaces --old.
        #[arg(
            long,
            value_name = "TEXT",
            allow_hyphen_values = true,
            requires = "old"
        )]
        new: Vec<String>,
        /// Replace --old everywhere in the definition.
        #[arg(long, requires = "old")]
        all: bool,
        /// Remove the definition instead of replacing it.
        #[arg(long)]
        remove: bool,
        /// The edits as JSON: `[{"op", "key", "expect", "text", "file"}]`.
        #[arg(long, conflicts_with_all = ["key", "batch"])]
        edits: Option<String>,
        /// The edits as JSON in a file (`-` for standard input).
        #[arg(long, conflicts_with = "key")]
        batch: Option<PathBuf>,
        /// Drop directory or the .rn file the keys are in. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Don't check the drop afterwards.
        #[arg(long)]
        no_check: bool,
        /// Then apply the fixes `rain fix` applies, checking again until
        /// none are left (at most ten rounds).
        #[arg(long, conflicts_with = "no_check")]
        fix: bool,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Merge three versions of one .rn file by definition: each function,
    /// method, type or constant both sides changed is a conflict of its
    /// own; two sides adding definitions at one place keep both. Usable as
    /// a Git merge driver (`rain merge %O %A %B --path %P`): writes into
    /// OURS unless -o is given; exits 0 when clean, 1 with conflicts, 2 on
    /// errors (docs/merge.md).
    Merge {
        /// The common ancestor.
        base: PathBuf,
        /// Our version (written with the result unless -o).
        ours: PathBuf,
        /// Their version.
        theirs: PathBuf,
        /// Write the result here instead (`-` for stdout).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Labels for the conflict markers: ours, base, theirs (as `git
        /// merge-file -L`).
        #[arg(short = 'L', value_name = "LABEL")]
        labels: Vec<String>,
        /// The file's name, for messages (Git's %P).
        #[arg(long)]
        path: Option<String>,
        /// Conflict marker length (Git's %L).
        #[arg(long, default_value_t = 7)]
        marker_size: usize,
        /// When a version doesn't parse, split it by indentation (a
        /// definition ends at the `end` at its own indentation) instead of
        /// merging the file line by line.
        #[arg(long)]
        layout: bool,
        /// Say nothing on stderr.
        #[arg(short, long)]
        quiet: bool,
    },
    /// Name the half-typed definitions of one .rn file (those that don't
    /// parse alone when it's split by indentation, as `rain merge --layout`
    /// splits it), and with -o write the file without them: each as
    /// --from's version has it, or left out (docs/merge.md, "Drafts").
    /// Exits 0, or 2 when the file can't be split.
    Drafts {
        /// The file.
        file: PathBuf,
        /// Where drafts come back from (a version that parses).
        #[arg(long)]
        from: Option<PathBuf>,
        /// Write the file without its drafts here (`-` for stdout).
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// The file's name, for messages.
        #[arg(long)]
        path: Option<String>,
        /// Say nothing on stderr.
        #[arg(short, long)]
        quiet: bool,
    },
}

#[derive(Subcommand)]
enum CacheCommand {
    /// Each folder's size and entries, what an automatic trim would free
    /// now, and when the last trim ran (the default). Only reads.
    Status,
    /// Remove entries no build needs: unused for some days, written by
    /// compiler builds that no longer run, or left by processes that ended.
    /// Nothing changed in the last two hours is removed.
    Trim {
        /// Say what would go, and remove nothing (only reads).
        #[arg(long)]
        dry_run: bool,
        /// Remove entries unused for this many days (default 5).
        #[arg(long, value_name = "DAYS")]
        older_than: Option<f64>,
        /// Then remove the least recently used until the cache's entries
        /// total at most this (`10G`, `500M`; powers of 1024).
        #[arg(long, value_name = "SIZE", value_parser = cache_cmd::parse_size)]
        max_size: Option<u64>,
        /// Also git dependencies' clones and checkouts (never trimmed
        /// automatically: losing them means fetching them again).
        #[arg(long)]
        git: bool,
        /// The automatic trim (started in the background once a day).
        #[arg(long, hide = true)]
        auto: bool,
    },
}

#[derive(Subcommand)]
enum QueryCommand {
    /// The public declarations of a drop, or of one file in it.
    Signatures {
        /// A drop directory or one of its .rn files. Defaults to the current drop.
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// The type of the expression at FILE:LINE:COL.
    Type {
        /// The position, e.g. `src/app.rn:12:5`.
        at: String,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Where a function (`name`), method (`Type#method`, `Type.method`),
    /// type or constant is used in the project's code.
    Refs {
        name: String,
        /// Drop directory or .rn file. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// What a function (`name`) or method (`Type#method`, `Type.method`)
    /// touches: each capability (fs.read, fs.write, net, env, exec, ffi)
    /// and the calls that lead to the code using it. Checks first, as
    /// `rain check` does.
    Touches {
        name: String,
        /// Drop directory or .rn file. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// What changed since the last `rain check`: the changed functions,
    /// their callers and the tests that reach them.
    Affected {
        /// Drop directory or .rn file. Defaults to the current drop.
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Each `embed` and `embed_text` call and the files it matched.
    Embeds {
        /// Drop directory or .rn file. Defaults to the current drop.
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Every top-level and type-level definition, from the definition
    /// index: name, kind, file, span, hashes and what it names
    /// (docs/index.md). Checks first, as `rain check` does, so the index is
    /// up to date.
    Definitions {
        /// A drop directory or one of its .rn files (only that file's
        /// definitions). Defaults to the current drop.
        path: Option<PathBuf>,
        /// Answer from the index as the last clean check left it, without
        /// checking (instant; may be out of date).
        #[arg(long)]
        from_index: bool,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// The definitions that name NAME (a function, `Type#method`,
    /// `Type.method`, a type or a constant; also one of another drop, such
    /// as `String#size`), from the definition index.
    Dependents {
        name: String,
        /// Also what depends on those, and so on.
        #[arg(long)]
        all: bool,
        /// Drop directory or .rn file. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Answer from the index without checking first.
        #[arg(long)]
        from_index: bool,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// The functions, methods and tests that call NAME (a function or
    /// method), from the definition index.
    Callers {
        name: String,
        /// Also their callers, and so on.
        #[arg(long)]
        all: bool,
        /// Drop directory or .rn file. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Answer from the index without checking first.
        #[arg(long)]
        from_index: bool,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Definitions added, removed, renamed (same body) and changed (in
    /// body, signature, or only in what they depend on) between OLD and
    /// NEW: listings (`rain query definitions --format=json`) or index
    /// snapshots (`rain query snapshot`). Without NEW, the drop as it is
    /// now.
    Changed {
        old: PathBuf,
        new: Option<PathBuf>,
        /// Drop directory or .rn file, when NEW isn't given. Defaults to
        /// the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Writes a copy of the definition index to FILE (after checking), for
    /// `rain query changed` later.
    Snapshot {
        file: PathBuf,
        /// Drop directory or .rn file. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Definitions' text, from the doc comment to the `end`, and the hash
    /// `rain edit --expect` compares (docs/edit.md). Found by key
    /// (`Cart#total/0`, `shop|tax_for/1`, `Cart#total` when only one
    /// answers) without checking, so it works while the code doesn't
    /// check or parse. Several keys, or `--callers`, answer with a list.
    Show {
        /// One or more keys.
        #[arg(required = true, num_args = 1..)]
        keys: Vec<String>,
        /// Also each function's callers (from the definition index as the
        /// last check left it), with their text and hash.
        #[arg(long)]
        callers: bool,
        /// Drop directory or the .rn file it's in. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// Which requirements (tests, properties, fuzz blocks, doc examples)
    /// a change removed or weakened, between two copies of a drop (OLD and
    /// NEW folders; NEW defaults to the current drop), read without
    /// checking (docs/requirements.md). `--check` exits 1 when any was.
    Requirements {
        old: PathBuf,
        new: Option<PathBuf>,
        /// Exit 1 when a requirement was removed or weakened.
        #[arg(long)]
        check: bool,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
    /// The methods a type's `@[Derive(...)]` writes, as source.
    Expand {
        /// The type's name.
        name: String,
        /// Drop directory or .rn file. Defaults to the current drop.
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t)]
        format: Format,
    },
}

/// Prints a query's answer, or its error (exit 1).
fn query_out(r: Result<String, String>) -> ExitCode {
    match r {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            if e.ends_with('\n') {
                eprint!("{e}");
            } else {
                eprintln!("error: {e}");
            }
            ExitCode::from(1)
        }
    }
}

/// `rain ripple`: its output, and with `--check`, exit 1 while items are
/// left (docs/ripple.md).
fn ripple_cmd(path: &Path, opts: &ripple::Options, check: bool) -> ExitCode {
    match ripple::run(path, opts) {
        Ok(out) => {
            print!("{}", out.text);
            if check && out.open > 0 {
                ExitCode::from(1)
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(e) => query_out(Err(e)),
    }
}

fn query_cmd(what: QueryCommand) -> ExitCode {
    let dot = || PathBuf::from(".");
    if let QueryCommand::Requirements {
        old,
        new,
        check,
        format,
    } = &what
    {
        let new = new.clone().unwrap_or_else(|| drop::project_root(&dot()));
        return match requirements::run(old, &new, matches!(format, Format::Json)) {
            Ok((text, held)) => {
                print!("{text}");
                if *check && held {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(e) => query_out(Err(e)),
        };
    }
    let j = |f: Format| matches!(f, Format::Json);
    query_out(match what {
        QueryCommand::Signatures { path, format } => {
            query::signatures(&path.unwrap_or_else(dot), j(format))
        }
        QueryCommand::Type { at, format } => query::type_at(&at, j(format)),
        QueryCommand::Refs { name, path, format } => {
            query::refs(&path.unwrap_or_else(dot), &name, j(format))
        }
        QueryCommand::Touches { name, path, format } => {
            touches::query(&path.unwrap_or_else(dot), &name, j(format))
        }
        QueryCommand::Affected { path, format } => {
            query::affected(&path.unwrap_or_else(dot), j(format))
        }
        QueryCommand::Expand { name, path, format } => {
            query::expand(&path.unwrap_or_else(dot), &name, j(format))
        }
        QueryCommand::Embeds { path, format } => {
            Ok(query::embeds(&path.unwrap_or_else(dot), j(format)))
        }
        QueryCommand::Definitions {
            path,
            from_index,
            format,
        } => index_query::definitions(&path.unwrap_or_else(dot), from_index, j(format)),
        QueryCommand::Dependents {
            name,
            all,
            path,
            from_index,
            format,
        } => index_query::dependents(
            &path.unwrap_or_else(dot),
            &name,
            index_query::Edges::All,
            all,
            from_index,
            j(format),
        ),
        QueryCommand::Callers {
            name,
            all,
            path,
            from_index,
            format,
        } => index_query::dependents(
            &path.unwrap_or_else(dot),
            &name,
            index_query::Edges::Calls,
            all,
            from_index,
            j(format),
        ),
        QueryCommand::Changed {
            old,
            new,
            path,
            format,
        } => index_query::changed(&old, new.as_deref(), &path.unwrap_or_else(dot), j(format)),
        QueryCommand::Snapshot { file, path, format } => {
            index_query::snapshot(&path.unwrap_or_else(dot), &file, j(format))
        }
        QueryCommand::Requirements { .. } => unreachable!("answered above"),
        QueryCommand::Show {
            keys,
            callers,
            path,
            format,
        } => edit::show(&path.unwrap_or_else(dot), &keys, callers, j(format)),
    })
}

/// `rain edit --def KEY --old A --new B ...`: each pair as an edit.
fn small_edits(
    key: &Option<String>,
    expect: &Option<String>,
    old: Vec<String>,
    new: Vec<String>,
    all: bool,
) -> Result<Vec<edit::Op>, String> {
    if old.len() != new.len() {
        return Err(format!(
            "each --old needs its --new ({} --old, {} --new)",
            old.len(),
            new.len()
        ));
    }
    Ok(old
        .into_iter()
        .zip(new)
        .map(|(old, new)| edit::Op::ReplaceIn {
            key: key.clone().unwrap_or_default(),
            expect: expect.clone(),
            old,
            new,
            all,
        })
        .collect())
}

/// `rain edit` (docs/edit.md).
#[allow(clippy::too_many_arguments)]
fn edit_cmd(
    small: Option<Result<Vec<edit::Op>, String>>,
    key: Option<String>,
    expect: Option<String>,
    remove: bool,
    edits: Option<String>,
    batch: Option<PathBuf>,
    path: Option<PathBuf>,
    no_check: bool,
    fix: bool,
    format: Format,
) -> ExitCode {
    let read_stdin = || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)
            .map(|_| s)
            .map_err(|e| format!("can't read standard input: {e}"))
    };
    let ops: Result<Vec<edit::Op>, String> = if let Some(small) = small {
        small
    } else if let Some(e) = edits {
        edit::ops_from_json(&e)
    } else if let Some(b) = batch {
        let text = if b.as_os_str() == "-" {
            read_stdin()
        } else {
            std::fs::read_to_string(&b).map_err(|e| format!("can't read {}: {e}", b.display()))
        };
        text.and_then(|t| edit::ops_from_json(&t))
    } else {
        match (key, expect) {
            (Some(key), Some(expect)) if remove => Ok(vec![edit::Op::Remove { key, expect }]),
            (Some(key), Some(expect)) => read_stdin().map(|text| {
                vec![edit::Op::Replace { key, expect, text }]
            }),
            (Some(_), None) => Err("--def needs --old TEXT --new TEXT (a small edit), or --expect HASH (from `rain query show KEY`) and the new text on standard input".into()),
            _ => Err("give --def KEY with --old TEXT --new TEXT, --def KEY --expect HASH (new text on standard input), --edits JSON or --batch FILE".into()),
        }
    };
    let ops = match ops {
        Ok(o) => o,
        Err(e) => return query_out(Err(e)),
    };
    let answer = edit::run(
        &ops,
        &edit::Options {
            path: path.unwrap_or_else(|| PathBuf::from(".")),
            check: !no_check,
            fix,
        },
    );
    match format {
        Format::Json => println!("{}", answer.json),
        Format::Human => {
            let text = edit::human(&answer.json);
            if answer.json["written"].is_array() {
                print!("{text}");
            } else {
                eprint!("{text}");
            }
        }
    }
    if answer.failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// The program's arguments for `rain run` (after `--`).
static PROGRAM_ARGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// `rain dev --threads N`: the native program's `RAIN_THREADS` (1 unless
/// given).
static DEV_THREADS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

/// Runs the command on a thread with a 1 GiB stack, reserved, not
/// committed. It was for the interpreter, which recursed in Rust to drop
/// and copy nested values (a value nested about 600 deep aborted it on the
/// main thread's 8 MiB; security review 2026-10-30); it stays as room for
/// the compiler's own passes, which recurse over nested code.
fn main() -> ExitCode {
    std::thread::Builder::new()
        .name("rain".into())
        .stack_size(1 << 30)
        .spawn(cli_main)
        .expect("a thread for the compiler")
        .join()
        .unwrap_or(ExitCode::from(101))
}

fn cli_main() -> ExitCode {
    let cli = Cli::parse();
    if cli.offline {
        lock::set_offline();
    }
    match cli.command {
        Command::Check { path, format } => check(path, format),
        Command::Explain { code, format } => explain(code.as_deref(), format),
        Command::Dump {
            layer,
            path,
            all_drops,
            release,
            no_bodies,
        } => dump::run(
            layer,
            &path.unwrap_or_else(|| PathBuf::from(".")),
            all_drops,
            release,
            no_bodies,
        ),
        Command::Run {
            path,
            format,
            dump_mir,
            release,
            fast,
            sanitize,
            target,
            panic,
            args,
        } => {
            set_panic(panic);
            if let Some(t) = target {
                set_target(t);
            }
            FAST.store(fast || !release, std::sync::atomic::Ordering::Relaxed);
            if let Format::Human = format
                && std::io::IsTerminal::is_terminal(&std::io::stderr())
            {
                native::announce_std("rain run");
            }
            let _ = PROGRAM_ARGS.set(args);
            run(path, format, dump_mir, sanitize)
        }
        Command::Build {
            path,
            output,
            format,
            sanitize,
            lib,
            target,
            fast,
            panic,
        } => {
            set_panic(panic);
            if let Some(t) = target {
                set_target(t);
            }
            FAST.store(fast, std::sync::atomic::Ordering::Relaxed);
            if let Format::Human = format
                && std::io::IsTerminal::is_terminal(&std::io::stderr())
            {
                native::announce_std("rain build");
            }
            build(path, output, format, sanitize, lib)
        }
        Command::Update { names, path } => update(path, names),
        Command::Setup { sanitize } => setup(sanitize),
        Command::New { path, lib } => new::new(&path, lib),
        Command::Cache { what, format } => {
            let json = matches!(format, Format::Json);
            match what.unwrap_or(CacheCommand::Status) {
                CacheCommand::Status => cache_cmd::status(json),
                CacheCommand::Trim {
                    dry_run,
                    older_than,
                    max_size,
                    git,
                    auto,
                } => {
                    let mut rules = cache::Rules {
                        max_size,
                        git,
                        ..Default::default()
                    };
                    if let Some(d) = older_than {
                        if !(d >= 0.0 && d.is_finite()) {
                            eprintln!("error: --older-than takes a number of days, 0 or more");
                            return ExitCode::from(2);
                        }
                        rules.max_age = cache::days(d);
                    }
                    cache_cmd::trim(rules, dry_run, auto, json)
                }
            }
        }
        Command::Dev {
            path,
            api,
            threads,
            panic,
        } => {
            set_panic(panic);
            native::announce_std("rain dev");
            let _ = DEV_THREADS.set(threads.unwrap_or(1));
            dev::dev(&path.unwrap_or_else(|| PathBuf::from(".")), api)
        }
        Command::Test {
            path,
            filter,
            affected,
            cached,
            no_cache,
            format,
            std_docs,
            seed,
            fuzz,
            release,
            sanitize,
            jobs,
            panic,
        } => {
            set_panic(panic);
            // The dev flavor unless `--release`.
            FAST.store(!release, std::sync::atomic::Ordering::Relaxed);
            if let Format::Human = format
                && std_docs.is_none()
                && std::io::IsTerminal::is_terminal(&std::io::stderr())
            {
                native::announce_std("rain test");
            }
            test(
                path,
                TestOptions {
                    filter,
                    affected,
                    cached: if cached {
                        Some(true)
                    } else if no_cache {
                        Some(false)
                    } else {
                        None
                    },
                    format,
                    std_docs,
                    seed,
                    fuzz,
                    sanitize,
                    jobs: jobs.map(|n| n as usize),
                },
            )
        }
        Command::Fmt {
            paths,
            check,
            stdout,
            format,
        } => fmt(paths, check, stdout, format),
        Command::Fix {
            path,
            dry_run,
            copies,
            format,
        } => fix::fix(
            &path.unwrap_or_else(|| PathBuf::from(".")),
            dry_run,
            matches!(format, Format::Json),
            copies,
        ),
        Command::Query { what } => query_cmd(what),
        Command::Ripple {
            path,
            done,
            done_all,
            since,
            check,
            export,
            import,
            format,
        } => ripple_cmd(
            &path.unwrap_or_else(|| PathBuf::from(".")),
            &ripple::Options {
                done,
                done_all,
                since,
                json: matches!(format, Format::Json),
                export,
                import,
            },
            check,
        ),
        Command::Mcp {
            path,
            allow_writes,
            timeout,
        } => mcp::serve(mcp::Options {
            path: path.unwrap_or_else(|| PathBuf::from(".")),
            allow_writes,
            timeout: (timeout > 0).then(|| std::time::Duration::from_secs(timeout)),
        }),
        Command::Rename {
            old,
            new,
            path,
            no_check,
            format,
        } => {
            let path = path.unwrap_or_else(|| PathBuf::from("."));
            let op = edit::rename_op(&path, &old, &new).map(|op| vec![op]);
            edit_cmd(
                Some(op),
                None,
                None,
                false,
                None,
                None,
                Some(path),
                no_check,
                false,
                format,
            )
        }
        Command::Edit {
            key,
            expect,
            old,
            new,
            all,
            remove,
            edits,
            batch,
            path,
            no_check,
            fix,
            format,
        } => {
            let small = (!old.is_empty()).then(|| small_edits(&key, &expect, old, new, all));
            edit_cmd(
                small, key, expect, remove, edits, batch, path, no_check, fix, format,
            )
        }
        Command::Merge {
            base,
            ours,
            theirs,
            output,
            labels,
            path,
            marker_size,
            layout,
            quiet,
        } => merge::command(merge::Args {
            base,
            ours,
            theirs,
            output,
            labels,
            path,
            marker_size,
            layout,
            quiet,
        }),
        Command::Drafts {
            file,
            from,
            output,
            path,
            quiet,
        } => merge::drafts_command(merge::DraftArgs {
            file,
            from,
            output,
            path,
            quiet,
        }),
        Command::Doc {
            path,
            brief,
            format,
        } => doc_cmd(path, brief, format),
        Command::Context {
            file,
            format,
            budget,
            prelude,
        } => context_cmd(
            file,
            &context::Options {
                budget,
                json: matches!(format, Format::Json),
                prelude,
            },
        ),
        Command::Interface { drop, format, path } => iface::command(
            drop.as_deref(),
            path.as_deref(),
            matches!(format, Format::Json),
        ),
        Command::Audit {
            path,
            format,
            panics,
            copies,
        } => audit_cmd(path, format, panics, copies),
    }
}

fn doc_cmd(path: Option<PathBuf>, brief: bool, format: Format) -> ExitCode {
    if !brief {
        eprintln!(
            "rain doc without --brief isn't implemented yet; full docs land in M11 (try `rain doc --brief`)"
        );
        return ExitCode::from(2);
    }
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let c = match query::checked_with_touches(&path, None) {
        Ok(c) => c,
        Err(project) => return report(&project.map, &project.diagnostics, format),
    };
    let touches = |f: rain_hir::FuncId| c.graph.touches.get(f.0 as usize).copied();
    match format {
        Format::Human => print!("{}", doc::text(&c.program, 0, None, Some(&touches))),
        Format::Json => println!("{}", doc::json(&c.program, 0, None, Some(&touches))),
    }
    ExitCode::SUCCESS
}

/// `rain context`: exits 0 when it printed context, even if the file has
/// errors; 1 when the file can't be read or nothing could be collected.
fn context_cmd(file: Option<PathBuf>, o: &context::Options) -> ExitCode {
    match context::context(file.as_deref(), o) {
        Ok((text, collected)) => {
            print!("{text}");
            if collected {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(e) => {
            if e.ends_with('\n') {
                eprint!("{e}");
            } else {
                eprintln!("error: {e}");
            }
            ExitCode::from(1)
        }
    }
}

fn audit_cmd(path: Option<PathBuf>, format: Format, panics: bool, copies: bool) -> ExitCode {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    // With its tests (`test/` and doc examples), so the audit can list
    // those that ask for the real world;
    // without them if they don't check, as before.
    let mut project = drop::load_tests(&path);
    testing::add_doc_tests(&mut project);
    let mut program = type_check(&mut project, None);
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        project = drop::load(&path);
        program = type_check(&mut project, None);
    }
    mark_root_causes(&mut project.diagnostics);
    let program = match program {
        Some(p) if render::count(&project.diagnostics, Severity::Error) == 0 => p,
        _ => return report(&project.map, &project.diagnostics, format),
    };
    // Capability errors are what the audit shows, so only the others stop it.
    let mir = rain_mir::lower::lower(&program);
    let mut diags = rain_mir::borrowck::check(&mir);
    diags.extend(mir.diags.iter().cloned());
    if !diags.is_empty() {
        project.diagnostics.extend(diags);
        return report(&project.map, &project.diagnostics, format);
    }
    if copies {
        match format {
            Format::Human => print!("{}", audit_copies::text(&project, &mir)),
            Format::Json => println!("{}", audit_copies::json(&project, &mir)),
        }
        return ExitCode::SUCCESS;
    }
    match (format, panics) {
        (Format::Human, false) => print!("{}", audit::text(&project, &program, &mir)),
        (Format::Json, false) => println!("{}", audit::json(&project, &program, &mir)),
        (Format::Human, true) => print!("{}", audit_panics::text(&project, &mir)),
        (Format::Json, true) => println!("{}", audit_panics::json(&project, &mir)),
    }
    ExitCode::SUCCESS
}

/// Prints diagnostics and returns the exit code for them.
fn report(map: &SourceMap, diagnostics: &[Diagnostic], format: Format) -> ExitCode {
    let errors = render::count(diagnostics, Severity::Error);
    match format {
        Format::Json => print!("{}", render::json(map, diagnostics)),
        Format::Human => {
            eprint!("{}", render::human(map, diagnostics));
            if errors > 0 {
                let s = if errors == 1 { "" } else { "s" };
                eprintln!("error: {errors} error{s}; run `rain explain <code>` for details");
            }
        }
    }
    if errors > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Path for messages: as given, so output never depends on where the repo lives.
/// Replaces a source file's contents atomically: written to a temporary
/// file beside it, with the file's permissions, then renamed over it, so
/// a crash or a full disk leaves the old text or the new, never a
/// truncated file (`rain fmt`, `rain fix`; security review
/// finding 29, 2026-11-02). A symlink is written through: its target is
/// what's replaced.
pub(crate) fn write_source(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let tmp = target.with_file_name(format!(".{name}.rain-{}.tmp", std::process::id()));
    let mode = std::fs::metadata(&target).ok().map(|m| m.permissions());
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        if let Some(m) = mode {
            std::fs::set_permissions(&tmp, m)?;
        }
        std::fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn display(path: &Path) -> String {
    let parts: Vec<_> = path
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// `rain setup`: builds a program requiring every standard drop, as a dev
/// build (what `rain run`, `rain test` and `rain dev` make) and as a
/// release build, which puts the core library's, each standard drop's and
/// the runtime's objects in the cache for every later build to reuse. With
/// a sanitizer, only the release build (sanitizers are for `--release`).
fn setup(sanitize: Option<Sanitizer>) -> ExitCode {
    let start = std::time::Instant::now();
    let dir = native::cache_dir().join(format!("setup-{}", std::process::id()));
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("error: can't create {}: {e}", dir.display());
        return ExitCode::from(1);
    }
    let mut src: String = core::std_drop_names()
        .iter()
        .map(|n| format!("require \"{n}\"\n"))
        .collect();
    src.push_str("puts \"ready\"\n");
    let file = dir.join("setup.rn");
    if let Err(e) = std::fs::write(&file, src) {
        eprintln!("error: can't write {}: {e}", file.display());
        return ExitCode::from(1);
    }
    let mut code = ExitCode::SUCCESS;
    let flavors: &[bool] = if sanitize.is_some() {
        &[false]
    } else {
        &[true, false]
    };
    for &dev in flavors {
        FAST.store(dev, std::sync::atomic::Ordering::Relaxed);
        code = build(
            Some(file.clone()),
            Some(dir.join(if dev { "setup-dev" } else { "setup" })),
            Format::Human,
            sanitize,
            false,
        );
        if code != ExitCode::SUCCESS {
            break;
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    if code == ExitCode::SUCCESS {
        eprintln!(
            "rain setup: the standard library and runtime are compiled ({:.1} s)",
            start.elapsed().as_secs_f64()
        );
    }
    code
}

fn check(path: Option<PathBuf>, format: Format) -> ExitCode {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let mut project = timed("load", || drop::load_with_interfaces(&path));
    check_with_cache(&mut project, &path);
    // The doc-example lint, for a library drop that doesn't turn it off.
    if let Some(main) = project.drops.first()
        && doclint::wanted(main)
    {
        let missing = doclint::missing_examples(&project.map, &main.files);
        project.diagnostics.extend(missing);
    }
    mark_root_causes(&mut project.diagnostics);
    if let Format::Human = format
        && render::count(&project.diagnostics, Severity::Error) == 0
    {
        let files = project.drops.first().map_or(0, |d| d.files.len());
        let name = project.drops.first().map_or("?", |d| d.name.as_str());
        let s = if files == 1 { "" } else { "s" };
        let deps = project.drops.len().saturating_sub(1);
        let dep_text = match deps {
            0 => String::new(),
            1 => ", 1 dependency".to_string(),
            n => format!(", {n} dependencies"),
        };
        eprintln!("checked drop `{name}`: {files} file{s}{dep_text}");
    }
    report(&project.map, &project.diagnostics, format)
}

/// `rain check` without printing: the check (with its cache) that updates
/// the definition index, for the queries that read it. The errors as text
/// if the program doesn't check.
pub(crate) fn check_quietly(path: &Path) -> Result<(), String> {
    let path = &drop::project_root(path);
    let mut project = timed("load", || drop::load_with_interfaces(path));
    check_with_cache(&mut project, path);
    mark_root_causes(&mut project.diagnostics);
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        Err(render::human(&project.map, &project.diagnostics))
    } else {
        Ok(())
    }
}

/// Exit code for a runtime panic, as in Rust.
const PANIC_EXIT: u8 = 101;

/// The C functions a failed native link couldn't find, as E0906 at their
/// declarations, from the linker's message: empty when it names none of
/// the program's C functions. (Dev mode looked them up itself before
/// running anything, until the interpreter was removed.)
pub(crate) fn missing_c_functions(
    externs: &[rain_mir::ExternFn],
    links: &[String],
    err: &str,
) -> Vec<Diagnostic> {
    let undefined = |name: &str| {
        err.lines().any(|l| {
            let l = l.trim();
            // ld64: `"_name", referenced from:`; GNU ld: "undefined
            // reference to `name'"; lld: "undefined symbol: name".
            l.starts_with(&format!("\"_{name}\", referenced from"))
                || l.contains(&format!("undefined reference to `{name}'"))
                || l.ends_with(&format!("undefined symbol: {name}"))
        })
    };
    let libs = if links.is_empty() {
        "no libraries are linked".to_string()
    } else {
        format!(
            "linked: {}",
            links
                .iter()
                .map(|l| format!("`{l}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    let mut seen = std::collections::BTreeSet::new();
    let mut out: Vec<Diagnostic> = externs
        .iter()
        .filter(|f| undefined(&f.c_name) && seen.insert((f.c_name.clone(), f.span.start)))
        .map(|f| {
            Diagnostic::new(
                &codes::E0906,
                format!("C function `{}` wasn't found ({libs})", f.c_name),
            )
            .at(f.span)
            .help("check the C name, and link its library with `@[Link(\"name\")]` on the `lib` block")
        })
        .collect();
    out.sort_by_key(|d| d.span.map(|s| (s.file, s.start)));
    out
}

/// Reports a failed native build: as E0906 diagnostics when the link
/// couldn't find C functions ([`missing_c_functions`]), else the error.
fn report_build_error(
    project: &mut drop::Project,
    mir: &rain_mir::Program,
    err: &str,
    format: Format,
) {
    let missing = missing_c_functions(&mir.externs, &mir.links, err);
    if missing.is_empty() {
        eprintln!("error: {err}");
    } else {
        project.diagnostics.extend(missing);
        report_compile_errors(project, format);
    }
}

/// Prints compile errors for `run` and `build` (to stderr: stdout belongs
/// to the program).
fn report_compile_errors(project: &drop::Project, format: Format) {
    match format {
        Format::Json => eprint!("{}", render::json(&project.map, &project.diagnostics)),
        Format::Human => {
            eprint!("{}", render::human(&project.map, &project.diagnostics));
            let n = render::count(&project.diagnostics, Severity::Error);
            if n > 0 {
                eprintln!(
                    "error: {n} error{}; run `rain explain <code>` for details",
                    if n == 1 { "" } else { "s" }
                );
            }
        }
    }
}

fn codegen_options(sanitize: Option<Sanitizer>) -> rain_codegen_llvm::Options {
    rain_codegen_llvm::Options {
        sanitize_address: matches!(sanitize, Some(Sanitizer::Address)),
        triple: if wasm() {
            Some(native::WASM_TRIPLE.to_string())
        } else if let Some(t) = windows() {
            Some(t.to_string())
        } else {
            native::cc_triple()
        },
        dev: FAST.load(std::sync::atomic::Ordering::Relaxed),
        inspect: false,
        // `--fast` binaries render their own reports; only `rain dev`'s
        // programs leave it to `rain dev`.
        relative_sites: false,
        panic_abort: panic_abort(),
    }
}

/// For WASM and the Windows targets that link, the program's uses of what
/// they can't run (E0910); reported as compile errors.
fn target_errors(project: &mut drop::Project, mir: &rain_mir::Program) {
    let platform = if wasm() {
        target_check::Platform::Wasm
    } else if mingw() {
        target_check::Platform::Windows
    } else {
        return;
    };
    project
        .diagnostics
        .extend(target_check::unsupported(mir, platform));
}

fn build(
    path: Option<PathBuf>,
    output: Option<PathBuf>,
    format: Format,
    sanitize: Option<Sanitizer>,
    lib: bool,
) -> ExitCode {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let mut project = timed("load", || drop::load_with_interfaces(&path));
    let output = output.unwrap_or_else(|| {
        let p = default_output(&path, &project);
        if wasm() {
            return p.with_extension("wasm");
        }
        if windows().is_some() && !lib {
            return p.with_extension("exe");
        }
        if !lib {
            return p;
        }
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = if cfg!(target_os = "macos") {
            "dylib"
        } else {
            "so"
        };
        let dir = match p.parent() {
            Some(d) if d.file_name().is_some_and(|n| n == "bin") => d.with_file_name("lib"),
            Some(d) => d.to_path_buf(),
            None => PathBuf::new(),
        };
        dir.join(format!("lib{name}.{ext}"))
    });
    // Nothing changed since the last build of this output: keep it. A
    // library's header is written separately, so `--lib` always builds.
    let record = (!lib && (windows().is_none() || mingw()))
        .then(|| {
            let kind = if wasm() { "wasm" } else { "program" };
            build_record::BuildRecord::new(&project, &output, kind, &codegen_options(sanitize))
        })
        .flatten();
    if let Some(units) = record.as_ref().and_then(|r| r.unchanged(&output)) {
        timing_note("nothing changed since the last build");
        if let Format::Json = format {
            print_build_report(&output, &units, &[]);
        }
        return ExitCode::SUCCESS;
    }
    let program = analyze_cached(&mut project, &path);
    mark_root_causes(&mut project.diagnostics);
    let Some((hir, mir)) =
        program.filter(|_| render::count(&project.diagnostics, Severity::Error) == 0)
    else {
        report_compile_errors(&project, format);
        return ExitCode::from(1);
    };
    target_errors(&mut project, &mir);
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        report_compile_errors(&project, format);
        return ExitCode::from(1);
    }
    if lib && hir.exports.is_empty() {
        eprintln!(
            "error: the drop exports nothing: mark the functions C calls `@[Export]` (SPEC §12)"
        );
        return ExitCode::from(1);
    }
    if windows().is_some() && (lib || sanitize.is_some()) {
        let what = if lib {
            "a shared library"
        } else {
            "a sanitizer"
        };
        project.diagnostics.push(windows_unavailable(what, false));
        report_compile_errors(&project, format);
        return ExitCode::from(1);
    }
    let built = if lib {
        native::build_library(
            &hir,
            &mir,
            &project.map,
            &output,
            &codegen_options(sanitize),
        )
    } else if wasm() {
        native::build_wasm(
            &hir,
            &mir,
            &project.map,
            &output,
            &codegen_options(sanitize),
        )
    } else if mingw() {
        native::build_windows(
            &hir,
            &mir,
            &project.map,
            &output,
            &codegen_options(sanitize),
        )
    } else if windows().is_some() {
        // Every unit becomes a COFF object (kept in the cache), and the
        // build stops before the runtime and the link.
        return match native::build_windows_objects(
            &hir,
            &mir,
            &project.map,
            &output,
            &codegen_options(sanitize),
        ) {
            Ok(_) => {
                project
                    .diagnostics
                    .push(windows_unavailable("linking", true));
                report_compile_errors(&project, format);
                ExitCode::from(1)
            }
            Err(e) => {
                report_build_error(&mut project, &mir, &e, format);
                ExitCode::from(1)
            }
        };
    } else {
        native::build(
            &hir,
            &mir,
            &project.map,
            &output,
            &codegen_options(sanitize),
        )
    };
    if lib && built.is_ok() {
        let name = project
            .drops
            .first()
            .map_or("main".to_string(), |d| d.name.clone());
        let h = output.with_file_name(format!("{name}.h"));
        if let Err(e) = std::fs::write(&h, export::header(&hir, &name)) {
            eprintln!("error: can't write {}: {e}", h.display());
            return ExitCode::from(1);
        }
    }
    match built {
        Ok(report) => {
            let units = record_units(&report);
            let compiled: Vec<bool> = report.units.iter().map(|u| u.compiled).collect();
            if let Some(r) = &record {
                if project.diagnostics.is_empty() {
                    r.save(report.output_hash.as_deref(), &units);
                } else {
                    r.forget();
                }
            }
            if let Format::Json = format {
                print_build_report(&output, &units, &compiled);
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            report_build_error(&mut project, &mir, &e, format);
            ExitCode::from(1)
        }
    }
}

/// The units a build report lists, as the build record keeps them.
fn record_units(report: &native::Report) -> Vec<build_record::Unit> {
    report
        .units
        .iter()
        .map(|u| build_record::Unit {
            name: u.name.clone(),
            drop: u.drop.clone(),
            from_library: u.from_library,
        })
        .collect()
}

/// `rain build --format=json`'s report. `compiled` says which units this
/// build compiled; it's empty when the build kept its output, which
/// compiled nothing.
fn print_build_report(output: &Path, units: &[build_record::Unit], compiled: &[bool]) {
    let units: Vec<serde_json::Value> = units
        .iter()
        .enumerate()
        .map(|(i, u)| {
            serde_json::json!({
                "name": u.name,
                "drop": u.drop,
                "compiled": compiled.get(i).copied().unwrap_or(false),
                "from_library": u.from_library,
            })
        })
        .collect();
    let size = std::fs::metadata(output).map(|m| m.len()).ok();
    println!(
        "{}",
        serde_json::json!({"version": 1, "output": output.display().to_string(), "size": size, "units": units, "diagnostics": []})
    );
}

/// `bin/NAME` in a drop, `./NAME` for a single file.
fn default_output(path: &Path, project: &drop::Project) -> PathBuf {
    let name = project
        .drops
        .first()
        .map_or("main".to_string(), |d| d.name.clone());
    if path.extension().is_some_and(|e| e == "rn") {
        return PathBuf::from(name);
    }
    match drop::find_manifest(path).and_then(|m| m.parent().map(Path::to_path_buf)) {
        Some(root) => root.join("bin").join(name),
        None => PathBuf::from(name),
    }
}

/// `rain test`'s own link to the test binary it built (`NAME.PID.pin`
/// beside it), removed when the run ends; pins of runs that ended
/// without removing theirs are removed by the next one.
struct Pin(PathBuf);

impl Pin {
    fn new(slot: &Path, name: &str) -> Pin {
        if let Ok(rd) = std::fs::read_dir(slot) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                let pid = n
                    .strip_suffix(".pin")
                    .and_then(|r| r.rsplit_once('.'))
                    .and_then(|(_, p)| p.parse::<i32>().ok());
                if pid.is_some_and(|p| !sys::process_exists(p)) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Pin(slot.join(format!("{name}.{}.pin", std::process::id())))
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Builds the program into the cache and runs it. `format` is how a panic
/// is reported: human reports come from the binary itself; for JSON the
/// binary reports in a raw form that is rendered here.
/// Where `rain run` builds the program at `path`: in the cache, one place
/// per program and flavor (`native::slot`), which a rebuild replaces.
/// The place is marked used (docs/cache.md).
fn run_binary(project: &drop::Project, path: &Path, opts: &rain_codegen_llvm::Options) -> PathBuf {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let slot =
        native::cache_dir()
            .join("run")
            .join(native::slot("run", &abs.to_string_lossy(), opts));
    cache::used(&slot);
    let name = project
        .drops
        .first()
        .map_or("main".to_string(), |d| d.name.clone());
    let mut bin = slot.join(name);
    if wasm() {
        bin.set_extension("wasm");
    } else if windows().is_some() {
        bin.set_extension("exe");
    }
    bin
}

/// The build record for `rain run --release`'s binary.
fn run_record(
    project: &drop::Project,
    bin: &Path,
    opts: &rain_codegen_llvm::Options,
) -> Option<build_record::BuildRecord> {
    build_record::BuildRecord::new(project, bin, if wasm() { "run-wasm" } else { "run" }, opts)
}

fn run_native(
    project: &mut drop::Project,
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    path: &Path,
    format: Format,
    sanitize: Option<Sanitizer>,
    record: Option<build_record::BuildRecord>,
) -> ExitCode {
    let opts = codegen_options(sanitize);
    let bin = run_binary(project, path, &opts);
    // What a WASM module may reach in Wasmtime: what its code uses
    // (`exec_native`).
    let grants: Option<String> = wasm().then(|| {
        let used: std::collections::BTreeSet<&str> = caps::infer(project, mir)
            .iter()
            .flat_map(|d| d.keys().map(|c| c.name()))
            .collect();
        used.into_iter().collect::<Vec<&str>>().join(" ")
    });
    // Twice at most: a trim may remove the binary before it starts.
    for _ in 0..2 {
        // Written before the module, so a module that's there has the
        // right list beside it.
        if let Some(list) = &grants {
            if let Some(dir) = bin.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(wasm_grants(&bin), list);
        }
        let built = if wasm() {
            native::build_wasm(hir, mir, &project.map, &bin, &opts)
        } else if mingw() {
            native::build_windows(hir, mir, &project.map, &bin, &opts)
        } else {
            native::build(hir, mir, &project.map, &bin, &opts)
        };
        let report = match built {
            Ok(r) => r,
            Err(e) => {
                report_build_error(project, mir, &e, format);
                return ExitCode::from(1);
            }
        };
        // `rain run` doesn't show warnings, so a run that has some is recorded too.
        if let Some(r) = &record {
            r.save(report.output_hash.as_deref(), &record_units(&report));
        }
        if let Some(code) = exec_native(project, &bin, format) {
            return code;
        }
        timing_note("the binary was removed before it started; building again");
    }
    eprintln!(
        "error: can't run {}: it was removed as soon as it was built",
        bin.display()
    );
    ExitCode::from(1)
}

/// The file beside a WASM module `rain run` built listing the capabilities
/// its code uses, which decide what Wasmtime gives it.
fn wasm_grants(bin: &Path) -> PathBuf {
    bin.with_extension("grants")
}

/// Runs a native binary `rain run` built, passing the program's
/// arguments. With human reports `rain run` becomes the program (`exec`),
/// so its process id, signals and exit status are the program's: killing
/// `rain run` stops the program, as it did when the interpreter ran it in
/// process. With JSON reports the program is a child whose raw panic
/// reports are turned into diagnostics. `None` when the binary is gone (a
/// trim removed it): the caller builds it again.
fn exec_native(project: &drop::Project, bin: &Path, format: Format) -> Option<ExitCode> {
    if cache::vanish("run") {
        let _ = std::fs::remove_file(bin);
    }
    // A WASM module runs in Wasmtime, given only what its code uses
    // (security review, finding 29; 2026-11-02): the current directory if
    // it reads or writes files, the environment if it uses `env`. (Wasmtime
    // can't preopen a folder read-only, so a module that only reads gets it
    // writable; its code still can't write without `fs.write`, which the
    // checker enforces.)
    let mut cmd = if wasm() {
        let grants = std::fs::read_to_string(wasm_grants(bin)).unwrap_or_default();
        let has = |c: &str| grants.split_whitespace().any(|g| g == c);
        let mut c = std::process::Command::new("wasmtime");
        c.arg("run");
        if has("fs.read") || has("fs.write") {
            c.arg("--dir=.");
        }
        if has("env") {
            c.args(["-S", "inherit-env"]);
        }
        c.arg(bin);
        c
    } else if let Some(runner) = windows().and_then(|_| std::env::var_os("RAIN_WINDOWS_RUNNER")) {
        // Such as `wine`, or `tools/windows/run-in-lima`; without one, the
        // program is started as it is (`rain` on Windows, some day).
        let mut c = std::process::Command::new(runner);
        c.arg(bin);
        c
    } else {
        std::process::Command::new(bin)
    };
    cmd.args(PROGRAM_ARGS.get().into_iter().flatten());
    if let Format::Human = format {
        use std::io::Write;
        use std::os::unix::process::CommandExt;
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        let e = cmd.exec();
        if !bin.exists() {
            return None;
        }
        eprintln!("error: can't run {}: {e}", bin.display());
        return Some(ExitCode::from(1));
    }
    cmd.env("RAIN_PANIC_RAW", "1");
    cmd.stderr(std::process::Stdio::piped());
    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) if !bin.exists() => return None,
        Err(e) => {
            eprintln!("error: can't run {}: {e}", bin.display());
            return Some(ExitCode::from(1));
        }
    };
    let out = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}");
            return Some(ExitCode::from(1));
        }
    };
    let stderr = String::from_utf8_lossy(&out.stderr);
    for line in stderr.split_inclusive('\n') {
        match line.strip_prefix("\u{1e}rain-panic ") {
            Some(raw) => match parse_raw_panic(&project.map, raw.trim_end_matches('\n')) {
                Some(p) => {
                    let d = panic_diagnostic(&project.map, &p);
                    eprint!("{}", render::json(&project.map, &[d]));
                }
                None => eprint!("{line}"),
            },
            None => eprint!("{line}"),
        }
    }
    Some(match out.status.code() {
        Some(c) => ExitCode::from(c as u8),
        None => ExitCode::from(1),
    })
}

/// Parses a panic a native binary reported with `RAIN_PANIC_RAW` set
/// (runtime/rain_rt.c, `panic_exit`).
fn parse_raw_panic(map: &SourceMap, raw: &str) -> Option<crate::panic::Panic> {
    parse_raw_panic_at(map, raw, &|_| None)
}

/// [`parse_raw_panic`] for a program `rain dev` runs, whose positions may
/// be relative to their functions: a frame with a key (its function's
/// symbol) has `start` and `end` counted from that function's start, which
/// `start_of` gives as the function's span now (docs/dev.md, "Panic
/// positions"), and so does the second location when it's in that file.
fn parse_raw_panic_at(
    map: &SourceMap,
    raw: &str,
    start_of: &dyn Fn(&str) -> Option<Span>,
) -> Option<crate::panic::Panic> {
    fn field<'a>(s: &mut &'a str) -> Option<&'a str> {
        let (n, rest) = s.split_once(':')?;
        let n: usize = n.parse().ok()?;
        let (f, rest) = (rest.get(..n)?, rest.get(n..)?);
        *s = rest;
        Some(f)
    }
    fn number(s: &mut &str) -> Option<usize> {
        let (n, rest) = s.split_once(' ')?;
        *s = rest;
        n.parse().ok()
    }
    // The second location may be before its function (relative < 0).
    fn signed(s: &mut &str) -> Option<i64> {
        let (n, rest) = s.split_once(' ')?;
        *s = rest;
        n.parse().ok()
    }
    let mut s = raw;
    let code = codes::lookup(field(&mut s)?)?;
    let message = field(&mut s)?.to_string();
    let values = field(&mut s)?.to_string();
    let label = field(&mut s)?.to_string();
    let sec_file = field(&mut s)?.to_string();
    let sec_start = signed(&mut s)?;
    let sec_end = signed(&mut s)?;
    let sec_label = field(&mut s)?.to_string();
    let secondary = if sec_file.is_empty() {
        None
    } else {
        Some((map.find(&sec_file)?, sec_start, sec_end, sec_label))
    };
    let n = number(&mut s)?;
    let mut stack = Vec::new();
    let mut top_base: Option<Span> = None;
    for i in 0..n {
        let name = field(&mut s)?.to_string();
        let file = map.find(field(&mut s)?)?;
        let start = number(&mut s)?;
        let end = number(&mut s)?;
        let key = field(&mut s)?;
        let base = if key.is_empty() {
            None
        } else {
            start_of(key).filter(|f| f.file == file)
        };
        let shift = base.map_or(0, |f| f.start as usize);
        if i == 0 {
            top_base = base;
        }
        stack.push((name, Span::new(file, shift + start, shift + end)));
    }
    let secondary = secondary.map(|(file, a, b, msg)| {
        let shift = match top_base {
            Some(f) if f.file == file => i64::from(f.start),
            _ => 0,
        };
        let at = |x: i64| (x + shift).max(0) as usize;
        (Span::new(file, at(a), at(b)), msg)
    });
    Some(crate::panic::Panic {
        code,
        message,
        span: stack.first()?.1,
        values: if values.is_empty() {
            vec![]
        } else {
            vec![values]
        },
        stack,
        label: (!label.is_empty()).then_some(label),
        secondary,
    })
}

/// `rain run`: builds the program natively (the dev flavor, or with
/// `--release` an optimized build) into the cache and runs it; a build
/// that nothing changed since is run as it is.
fn run(
    path: Option<PathBuf>,
    format: Format,
    dump_mir: bool,
    sanitize: Option<Sanitizer>,
) -> ExitCode {
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let mut project = drop::load_with_interfaces(&path);
    // Nothing changed since the last build of this program: run it. The
    // record is made now, before checking adds the core library's files to
    // the source map.
    let mut record = None;
    if !dump_mir && (windows().is_none() || mingw()) {
        let opts = codegen_options(sanitize);
        let bin = run_binary(&project, &path, &opts);
        record = run_record(&project, &bin, &opts);
        if record.as_ref().is_some_and(|r| r.unchanged(&bin).is_some()) {
            timing_note("nothing changed since the last build");
            if let Some(code) = exec_native(&project, &bin, format) {
                return code;
            }
            // Removed since (a trim): build it again.
        }
    }
    let program = analyze_cached(&mut project, &path);
    if let Some((_, p)) = &program {
        target_errors(&mut project, p);
    }
    mark_root_causes(&mut project.diagnostics);
    if render::count(&project.diagnostics, Severity::Error) > 0 || program.is_none() {
        // Compile errors go to stderr in both formats, since stdout belongs to the program.
        report_compile_errors(&project, format);
        return ExitCode::from(if program.is_none() && project.diagnostics.is_empty() {
            0
        } else {
            1
        });
    }
    let (hir, mir) = program.expect("checked above");
    if dump_mir {
        for f in &mir.funcs {
            println!("{}", rain_mir::print_fn(&mir, f));
        }
        return ExitCode::SUCCESS;
    }
    if windows().is_some() && (!mingw() || sanitize.is_some()) {
        project
            .diagnostics
            .push(windows_unavailable("running a program", false));
        report_compile_errors(&project, format);
        return ExitCode::from(1);
    }
    run_native(&mut project, &hir, &mir, &path, format, sanitize, record)
}

/// `rain update`: resolves git dependencies again and reports how
/// `rain.lock` changed.
fn update(path: Option<PathBuf>, names: Vec<String>) -> ExitCode {
    if lock::offline() {
        eprintln!(
            "error: `rain update` fetches git dependencies, and {} is set (or --offline was given); run it without",
            lock::OFFLINE_VAR
        );
        return ExitCode::from(1);
    }
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let Some(manifest) = drop::find_manifest(&path) else {
        eprintln!("error: no rain.yml here or above; `rain update` works on a drop");
        return ExitCode::from(1);
    };
    let root = manifest
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let wanted = (!names.is_empty()).then(|| names.iter().cloned().collect());
    let (project, old) = drop::load_updating(&root, wanted);
    let errors: Vec<_> = project
        .diagnostics
        .iter()
        .filter(|d| d.severity() == Severity::Error)
        .cloned()
        .collect();
    if !errors.is_empty() {
        eprint!("{}", render::human(&project.map, &errors));
        return ExitCode::from(1);
    }
    let new = lock::Lock::read(&root)
        .map(|l| l.entries)
        .unwrap_or_default();
    for n in &names {
        if !new.contains_key(n) {
            eprintln!("error: `{n}` isn't a dependency that this drop requires");
            return ExitCode::from(1);
        }
    }
    let mut changed = 0;
    for (name, e) in &new {
        let Some(commit) = &e.commit else { continue };
        let short = |c: &str| c[..c.len().min(12)].to_string();
        match old.get(name).and_then(|o| o.commit.clone()) {
            Some(before) if &before == commit => {}
            Some(before) => {
                println!("updated {name}: {} -> {}", short(&before), short(commit));
                changed += 1;
            }
            None => {
                println!("locked {name} at {}", short(commit));
                changed += 1;
            }
        }
    }
    for name in old.keys() {
        if !new.contains_key(name) {
            println!("removed {name}");
            changed += 1;
        }
    }
    if changed == 0 {
        println!("rain.lock is up to date");
    }
    ExitCode::SUCCESS
}

/// `rain test`'s options.
struct TestOptions {
    filter: Option<String>,
    affected: bool,
    /// `--cached` (`Some(true)`), `--no-cache` (`Some(false)`), else
    /// rain.yml's `test: cached`.
    cached: Option<bool>,
    format: Format,
    std_docs: Option<String>,
    seed: Option<u64>,
    fuzz: Option<u64>,
    /// With `--release`, its sanitizer.
    sanitize: Option<Sanitizer>,
    /// How many tests run at once (`--jobs`), if given.
    jobs: Option<usize>,
}

/// `rain test`'s [`property::Runner`]: cases run in a native test binary's server.
struct NativeRunner<'a> {
    server: native_tests::Server,
    map: &'a SourceMap,
    /// What the binary's `rain_run_test(i)` runs (tests, then `describe`
    /// functions), with each test's span.
    index: Vec<(rain_mir::FnId, Span)>,
}

impl NativeRunner<'_> {
    fn crash(at: Span, message: String) -> crate::panic::Panic {
        crate::panic::Panic {
            code: &codes::R0113,
            message,
            span: at,
            values: vec![],
            stack: vec![],
            label: None,
            secondary: None,
        }
    }
}

impl property::Runner for NativeRunner<'_> {
    fn fails(&mut self, func: rain_mir::FnId, choices: &[i64]) -> bool {
        let Some(i) = self.index.iter().position(|(f, _)| *f == func) else {
            return false;
        };
        self.server.fails(self.map, i, choices).unwrap_or(true)
    }

    fn run_batch(&mut self, func: rain_mir::FnId, inputs: &[Vec<i64>]) -> Option<usize> {
        let i = self.index.iter().position(|(f, _)| *f == func)?;
        let at = self.index[i].1;
        match self.server.run_batch(self.map, i, inputs, at) {
            Ok(r) => r.map(|(k, _)| k),
            // The binary is gone: blame the first input; running it alone
            // reports what happened.
            Err(_) => Some(0),
        }
    }

    fn run(
        &mut self,
        func: rain_mir::FnId,
        choices: &[i64],
    ) -> (String, Option<crate::panic::Panic>) {
        let Some(i) = self.index.iter().position(|(f, _)| *f == func) else {
            return (String::new(), None);
        };
        let at = self.index[i].1;
        match self.server.run(self.map, i, choices, at) {
            Ok(c) => (c.output, c.panic),
            Err(e) => (String::new(), Some(Self::crash(at, e))),
        }
    }
}

/// How many tests `rain test` runs at once: `--jobs`, else the main
/// drop's `test: jobs` in rain.yml, else one per core.
fn test_jobs(flag: Option<usize>, project: &drop::Project) -> usize {
    flag.or_else(|| {
        project
            .drops
            .first()
            .and_then(|d| d.manifest.as_ref())
            .and_then(|m| m.test_jobs)
    })
    .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// For a `.rn` file in a drop's `test/` folder: the drop's folder and the
/// file's canonical path.
fn test_file_root(path: &Path) -> Option<(PathBuf, PathBuf)> {
    if path.extension().is_none_or(|e| e != "rn") || !path.is_file() {
        return None;
    }
    let root = drop::find_manifest(path)?.parent()?.to_path_buf();
    let file = std::fs::canonicalize(path).ok()?;
    let rel = file
        .strip_prefix(std::fs::canonicalize(&root).ok()?)
        .ok()?
        .to_path_buf();
    rel.starts_with("test").then_some((root, file))
}

/// The folder whose real files a test reads through its in-memory ones
/// (runtime/rain_rt.c, "the files a test sees"): the repository the drop
/// is in (the nearest folder above it with a `.git` or another version-control
/// folder, or a workspace inside one), so a test can read fixtures beside
/// its drop. With none below the home folder (a repository downloaded as
/// a ZIP has neither), it's the outermost folder with a `rain.yml`, which
/// is the drop's own unless it's inside another.
fn files_root(drop: &Path) -> PathBuf {
    let start = std::fs::canonicalize(drop).unwrap_or_else(|_| drop.to_path_buf());
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut at = Some(start.as_path());
    let mut outermost = start.as_path();
    while let Some(dir) = at {
        if home.as_deref().is_some_and(|h| h == dir) || dir.parent().is_none() {
            break;
        }
        let workspace = dir.parent().is_some_and(|p| {
            p.file_name().is_some_and(|n| n == "workspaces")
                && p.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|n| n == ".lit")
        });
        if workspace || dir.join(".git").exists() || dir.join(".lit").is_dir() {
            return dir.to_path_buf();
        }
        if dir.join("rain.yml").is_file() {
            outermost = dir;
        }
        at = dir.parent();
    }
    outermost.to_path_buf()
}

/// What `rain test PATH` runs when the path is a folder that isn't part
/// of a drop.
#[derive(Default)]
struct TestFolder {
    /// The files with tests, each a program of its own, as `rain test
    /// FILE` runs it.
    files: Vec<PathBuf>,
    /// Folders in it with a `rain.yml`: their tests run with their drop.
    drops: Vec<PathBuf>,
    /// Whether it has any `.rn` file.
    any: bool,
}

impl TestFolder {
    /// The folder at `path`, unless it's (in) a drop's own code: the
    /// drop's folder, its `src/` or its `test/`. Without a path the drop
    /// the current directory is in is tested, if there is one.
    fn at(path: Option<&Path>) -> Option<Self> {
        let dir = path.unwrap_or(Path::new("."));
        if !dir.is_dir() {
            return None;
        }
        if let Some(manifest) = drop::find_manifest(dir) {
            let root = std::fs::canonicalize(manifest.parent()?).ok()?;
            let real = std::fs::canonicalize(dir).ok()?;
            let rel = real.strip_prefix(root).ok()?;
            if path.is_none()
                || rel.as_os_str().is_empty()
                || rel.starts_with("src")
                || rel.starts_with("test")
            {
                return None;
            }
        }
        let mut out = Self::default();
        out.find(dir);
        // Without a program in it, it's a drop's folder with no rain.yml.
        (out.any || !out.drops.is_empty() || drop::find_manifest(dir).is_some()).then_some(out)
    }

    fn find(&mut self, dir: &Path) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        entries.sort();
        for p in entries {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            if p.is_dir() {
                // Hidden folders hold no code (`.git`), `corpus`
                // holds fuzz inputs, and a link could lead back here.
                if name.starts_with('.') || name == "corpus" || p.is_symlink() {
                    continue;
                }
                if p.join("rain.yml").is_file() {
                    self.drops.push(p);
                } else {
                    self.find(&p);
                }
            } else if p.extension().is_some_and(|e| e == "rn") {
                self.any = true;
                let Ok(text) = std::fs::read_to_string(&p) else {
                    self.files.push(p);
                    continue;
                };
                let parsed = rain_syntax::parse(rain_diagnostics::FileId(0), &text);
                let tests = parsed
                    .file
                    .items
                    .iter()
                    .any(|i| matches!(i.kind, rain_syntax::ast::ExprKind::Test { .. }));
                // A file that doesn't parse may have tests: its errors are
                // reported.
                if tests || !parsed.errors.is_empty() {
                    self.files.push(p);
                }
            }
        }
    }
}

/// What the programs `rain test` ran found: one, or a folder's files.
#[derive(Default)]
struct TestReport {
    /// JSON: each test, and each compile error.
    tests: Vec<serde_json::Value>,
    diagnostics: Vec<serde_json::Value>,
    /// The failing tests' output and panics, shown after all the results.
    details: String,
    /// Tests that ran, passed and failed, that `--affected` left out, and
    /// (with `--cached`) whose results were reused.
    ran: usize,
    passed: usize,
    failed: usize,
    skipped: usize,
    cached: Option<usize>,
    /// Tests that always run (`--cached`), and why.
    outside_tests: usize,
    outside_seen: std::collections::BTreeSet<&'static str>,
    /// Whether some program compiled, and whether one couldn't be tested.
    any: bool,
    errors: bool,
}

impl TestReport {
    /// A program whose tests can't run: compile errors (or only warnings,
    /// with no program to test). `file` names it among a folder's.
    fn cant_run(&mut self, project: &drop::Project, format: Format, file: Option<&Path>) {
        let errors = render::count(&project.diagnostics, Severity::Error);
        self.errors |= errors > 0;
        match format {
            Format::Json => {
                let mut diags: serde_json::Value =
                    serde_json::from_str(&render::json(&project.map, &project.diagnostics))
                        .expect("json");
                if let Some(d) = diags["diagnostics"].as_array_mut() {
                    self.diagnostics.append(d);
                }
            }
            Format::Human => {
                eprint!("{}", render::human(&project.map, &project.diagnostics));
                if errors > 0 {
                    let tests = file.map_or("the tests".to_string(), |f| {
                        format!("the tests in `{}`", f.display())
                    });
                    eprintln!(
                        "error: {errors} error{}; {tests} didn't run",
                        if errors == 1 { "" } else { "s" }
                    );
                } else {
                    self.any = true;
                }
            }
        }
    }

    /// Prints the results and their summary.
    fn finish(self, format: Format) -> ExitCode {
        let (passed, failed, skipped) = (self.passed, self.failed, self.skipped);
        match format {
            Format::Json => {
                let mut summary =
                    serde_json::json!({ "passed": passed, "failed": failed, "skipped": skipped });
                if let Some(n) = self.cached {
                    summary["cached"] = serde_json::json!(n);
                }
                println!(
                    "{}",
                    serde_json::json!({ "version": 1, "tests": self.tests, "diagnostics": self.diagnostics, "summary": summary })
                );
            }
            Format::Human if !self.any => {}
            Format::Human if self.ran == 0 && skipped == 0 => println!("no tests found"),
            Format::Human => {
                print!("{}", self.details);
                let s = if self.ran == 1 { "" } else { "s" };
                let rest = if skipped > 0 {
                    format!(", {skipped} not affected")
                } else {
                    String::new()
                };
                let hits = self
                    .cached
                    .map_or(String::new(), |n| format!(" ({n} cached)"));
                println!(
                    "\n{} test{s}: {passed} passed{hits}, {failed} failed{rest}",
                    self.ran
                );
                if self.outside_tests > 0 {
                    let kinds: Vec<&str> = self.outside_seen.iter().copied().collect();
                    let (s, verb, pron) = if self.outside_tests == 1 {
                        ("", "reaches", "it")
                    } else {
                        ("s", "reach", "them")
                    };
                    let run = if self.outside_tests == 1 {
                        "runs"
                    } else {
                        "run"
                    };
                    println!(
                        "{} test{s} {verb} the world outside the program ({}) and always {run}; rain.yml's `test: cache_outside` lets {pron} be cached",
                        self.outside_tests,
                        kinds.join(", ")
                    );
                }
            }
        }
        ExitCode::from(u8::from(failed > 0 || self.errors))
    }
}

/// `rain test`: the drop, file or folder of test files at `path`.
fn test(path: Option<PathBuf>, o: TestOptions) -> ExitCode {
    let format = o.format;
    let mut report = TestReport::default();
    let folder = if o.std_docs.is_none() {
        TestFolder::at(path.as_deref())
    } else {
        None
    };
    let path = path.unwrap_or_else(|| PathBuf::from("."));
    let Some(folder) = folder else {
        test_program(&path, &o, false, &mut report);
        return report.finish(format);
    };
    if folder.files.is_empty() {
        let help = match folder.drops.first() {
            Some(d) => format!(
                "its drops are tested on their own: `rain test {}`",
                d.display()
            ),
            None => {
                "pass a drop's folder, a file, or a folder of files with `test \"name\" do ... end` blocks"
                    .to_string()
            }
        };
        let mut none = drop::Project::default();
        none.diagnostics.push(
            Diagnostic::new(&E0001, format!("no tests found in `{}`", path.display())).help(help),
        );
        report.cant_run(&none, format, None);
        return report.finish(format);
    }
    for f in &folder.files {
        test_program(f, &o, true, &mut report);
    }
    if let Format::Human = format {
        for d in &folder.drops {
            eprintln!(
                "note: `{0}` is a drop of its own; `rain test {0}` runs its tests",
                d.display()
            );
        }
    }
    report.finish(format)
}

/// Runs the tests of one program: a drop, or a file (one of a folder's if
/// `in_folder`). Results are printed as the program's tests end; what's
/// said after them all goes to `report`.
fn test_program(path: &Path, o: &TestOptions, in_folder: bool, report: &mut TestReport) {
    let TestOptions {
        filter,
        affected,
        cached,
        format,
        std_docs,
        seed,
        fuzz,
        sanitize,
        jobs,
    } = o;
    let (affected, cached, format, seed) = (*affected, *cached, *format, *seed);
    let (fuzz, sanitize, jobs) = (*fuzz, *sanitize, *jobs);
    let shown = in_folder.then(|| path.to_path_buf());
    let path = path.to_path_buf();
    // A file in a drop's `test/` folder runs with its drop, loaded as `rain
    // test` loads it, so it sees the drop's namespace; only its tests run.
    let (path, only_file) = match test_file_root(&path) {
        Some((root, file)) => (root, Some(file)),
        None => (path, None),
    };
    // Where fuzz inputs are saved: the drop's (or file's) folder, above a
    // `test/` folder the path is in.
    let corpus_root = {
        let dir = if path.is_file() {
            path.parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
        } else {
            path.clone()
        };
        if dir.file_name().is_some_and(|n| n == "test") {
            dir.parent().map_or(dir.clone(), Path::to_path_buf)
        } else {
            dir
        }
    };
    let (mut project, mut docs) = match std_docs {
        Some(name) => match testing::std_doc_project(name) {
            Some((p, d)) => (p, Some(d)),
            None => {
                eprintln!(
                    "error: `{name}` has no doc examples, or isn't part of the standard library"
                );
                report.errors = true;
                return;
            }
        },
        None => {
            let mut p = timed("load", || drop::load_tests_with_interfaces(&path));
            let d = timed("doc tests", || testing::add_doc_tests(&mut p));
            (p, d)
        }
    };
    // Tests of the main drop and of its `test/` folder.
    let test_drop = project.drops.first().and_then(|m| {
        let name = drop::test_drop_name(&m.name);
        project.drops.iter().position(|d| d.name == name)
    });
    // The declarations' fingerprint (without the doc tests' file), for
    // the tests' reach hashes.
    let print: String;
    let program = if std_docs.is_none() {
        // Clean bodies are loaded from the cache of the last `rain test`,
        // as a build loads them from `rain check`'s (docs/check-cache.md).
        let mut cache =
            check_cache::CheckCache::open_for_tests(&path, &project, docs.as_ref().map(|d| d.file));
        let mut again = None;
        let program = analyze_with(&mut project, &mut cache, &mut |source| {
            let mut p = if source {
                drop::load_from_source(&path, true)
            } else {
                drop::load_tests_with_interfaces(&path)
            };
            again = Some(testing::add_doc_tests(&mut p));
            p
        });
        if let Some(d) = again {
            docs = d;
        }
        print = cache.tests_print().to_string();
        program
    } else {
        let mut probe = check_cache::Fingerprint::new(&project);
        if let Some(d) = &docs {
            probe.skip = Some(d.file);
        }
        let program = analyze_both(
            &mut project,
            Some(&mut probe as &mut dyn rain_hir::BodyCache),
        );
        print = probe.print;
        program
    };
    if let Some(d) = &docs {
        let map = &project.map;
        for diag in &mut project.diagnostics {
            d.map_diagnostic(map, diag);
        }
    }
    mark_root_causes(&mut project.diagnostics);
    let compile_errors = render::count(&project.diagnostics, Severity::Error) > 0;
    let (hir, mir) = match program {
        Some(p) if !compile_errors => p,
        _ => return report.cant_run(&project, format, shown.as_deref()),
    };
    let mut cache = testing::TestCache::open(&path);
    // The tests to run (with their reach hashes), and how many
    // `--affected` leaves out.
    let mut selected = Vec::new();
    let mut skipped = 0;
    let started = std::time::Instant::now();
    let mut reach_of = testing::Reach::new(&hir, &project.map, &print);
    // `--cached` (docs/testing.md, "Cached tests"): each test's inputs, the
    // tests whose result is reused (with their place among the tests), and
    // the kinds of outside-world use that keep others running.
    let main_manifest = project.drops.first().and_then(|d| d.manifest.clone());
    let cached_mode = std_docs.is_none()
        && cached.unwrap_or_else(|| main_manifest.as_ref().is_some_and(|m| m.test_cached));
    let outside_ok: Vec<String> = main_manifest
        .as_ref()
        .map(|m| m.test_cache_outside.clone())
        .unwrap_or_default();
    let flags = {
        let o = codegen_options(sanitize);
        format!(
            "{}{} panic={} target={}",
            if o.dev { "dev" } else { "release" },
            if o.sanitize_address { "+asan" } else { "" },
            if o.panic_abort { "abort" } else { "unwind" },
            o.triple.as_deref().unwrap_or("host"),
        )
    };
    let hir_keys = if cached_mode {
        hir.func_keys()
    } else {
        Vec::new()
    };
    // What each test reaches: for `--cached`, and to know which tests have
    // the real files from their start (runtime/rain_rt.c, "the files a
    // test sees").
    let mut inputs_all = test_cache::Inputs::new(&hir, &project, &flags);
    let mut world = native_tests::World::default();
    if std_docs.is_none() {
        // The folder whose real files a test can read: its repository's, or
        // the drop's (or file's).
        let root = files_root(&corpus_root);
        let abs = std::path::absolute(&root).unwrap_or_else(|_| root.clone());
        if let Ok(canonical) = std::fs::canonicalize(&root) {
            world.roots.push(canonical.to_string_lossy().into_owned());
        }
        let abs = abs.to_string_lossy().trim_end_matches('/').to_string();
        if !world.roots.contains(&abs) {
            world.roots.push(abs);
        }
    }
    let mut results_db = cached_mode.then(|| test_cache::Results::open(&path));
    // Per test that runs, by its place among the tests: its key, flags and
    // inputs, to record; per cached one, its place and stored output; per
    // test, how the cache treated it (for JSON).
    let mut to_record: std::collections::BTreeMap<usize, (String, String, test_cache::TestInputs)> =
        std::collections::BTreeMap::new();
    let mut hits: Vec<(usize, &String, Span, String)> = Vec::new();
    let mut cache_note: std::collections::BTreeMap<usize, String> =
        std::collections::BTreeMap::new();
    let mut order: Vec<usize> = Vec::new();
    let mut outside_seen: std::collections::BTreeSet<&'static str> =
        std::collections::BTreeSet::new();
    let mut outside_tests = 0;
    for (place, (name, func, drop, span)) in mir.tests.iter().enumerate() {
        if (*drop != 0 && Some(*drop) != test_drop)
            || filter.as_ref().is_some_and(|f| !name.contains(f.as_str()))
            || only_file.as_ref().is_some_and(|f| {
                std::fs::canonicalize(&project.map.file(span.file).name)
                    .ok()
                    .as_ref()
                    != Some(f)
            })
        {
            continue;
        }
        let found = hir
            .tests
            .iter()
            .find(|t| &t.name == name && t.span == *span);
        let reach = found.map(|t| reach_of.hash(t.func)).unwrap_or_default();
        if affected && !cache.affected(name, &reach) {
            skipped += 1;
            continue;
        }
        let kind = found.map_or(rain_syntax::ast::TestKind::Test, |t| t.kind);
        // All it reaches for `--cached`; else only whether it has the real
        // files from its start.
        let ti = found.filter(|_| cached_mode).map(|t| inputs_all.of(t.func));
        let real = match &ti {
            Some(ti) => ti.real_files_from_start,
            None => found.and_then(|t| inputs_all.real_files_from_start(t.func)),
        };
        if real.is_some() {
            world.real_files.push(place);
        }
        if let (Some(ti), Some(db), Some(t)) = (ti, &results_db, found) {
            if kind == rain_syntax::ast::TestKind::Fuzz {
                cache_note.insert(place, "fuzz".into());
            } else {
                let key = hir_keys[t.func.0 as usize].clone();
                let test_flags = if kind == rain_syntax::ast::TestKind::Property {
                    format!("{flags} seed={}", seed.unwrap_or(0))
                } else {
                    flags.clone()
                };
                let blocked: Vec<&str> = ti
                    .outside
                    .iter()
                    .copied()
                    .filter(|k| !outside_ok.iter().any(|o| o == k))
                    .collect();
                if !blocked.is_empty() {
                    outside_seen.extend(blocked.iter().copied());
                    outside_tests += 1;
                    cache_note.insert(place, format!("outside world: {}", blocked.join(", ")));
                    if std::env::var_os("RAIN_TIMINGS").is_some() {
                        for k in &blocked {
                            let path = ti.via.get(k).map_or(String::new(), |p| p.join(" -> "));
                            timing_note(&format!("{name} reaches {k}: {path}"));
                        }
                    }
                } else if let Some(c) = db.cached(&key, &test_flags, &ti) {
                    cache_note.insert(place, "hit".into());
                    hits.push((place, name, *span, c.output));
                    continue;
                } else {
                    cache_note.insert(place, "miss".into());
                    to_record.insert(place, (key, test_flags, ti));
                }
            }
        }
        order.push(place);
        selected.push((name, *func, *span, reach, kind));
    }
    timing("test selection", started.elapsed());
    if std::env::var_os("RAIN_TIMINGS").is_some() {
        timing_note(&format!(
            "{} of {} tests have the real files from their start (exec, ffi or Unix sockets)",
            world.real_files.len(),
            selected.len()
        ));
    }
    // The tests run in a native test binary (one per program and
    // options, its objects cached), started only if a test runs.
    let mut runners: Vec<NativeRunner> = Vec::new();
    let mut pin: Option<Pin> = None;
    if !selected.is_empty() {
        let mut test_drops = vec![0];
        test_drops.extend(test_drop);
        let mut opts = codegen_options(sanitize);
        // A dev build's panic sites count from their functions' starts,
        // and the reports are made here from the source (as `rain dev`
        // does; docs/dev.md, "Panic positions"): so a function an edit
        // above it moved has the same code, and its object is reused.
        opts.relative_sites = opts.dev;
        let abs = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let what = match std_docs {
            Some(n) => format!("std-docs {n}"),
            None => abs.to_string_lossy().into_owned(),
        };
        let slot = native::cache_dir()
            .join("test")
            .join(native::slot("test", &what, &opts));
        cache::used(&slot);
        let name = project
            .drops
            .first()
            .map_or("main".to_string(), |d| d.name.clone());
        let latest = slot.join(&name);
        // The servers start from a link of this run's own: another `rain
        // test` of the project may replace `latest` while they start.
        let bin = pin.insert(Pin::new(&slot, &name)).0.clone();
        if cache::vanish("test") {
            let _ = std::fs::remove_dir_all(&slot);
        }
        let built = native::build_with_tests(
            &hir,
            &mir,
            &project.map,
            &latest,
            &opts,
            &test_drops,
            Some(&bin),
        );
        if let Err(e) = &built {
            let missing = missing_c_functions(&mir.externs, &mir.links, e);
            if !missing.is_empty() {
                project.diagnostics.extend(missing);
                return report.cant_run(&project, format, shown.as_deref());
            }
        }
        let index: Vec<(rain_mir::FnId, Span)> = mir
            .tests
            .iter()
            .map(|t| (t.1, t.3))
            .chain(mir.test_describe.iter().map(|(t, d)| {
                let span = mir
                    .tests
                    .iter()
                    .find(|x| x.1 == *t)
                    .map_or(Span::new(rain_diagnostics::FileId(0), 0, 0), |x| x.3);
                (*d, span)
            }))
            .collect();
        // One test server per test that may run at once: `--jobs`, else
        // rain.yml's `test: jobs`, else one per core.
        let jobs = test_jobs(jobs, &project);
        let started = std::time::Instant::now();
        let spans = panic::function_spans(&mir);
        if cache::vanish("latest") {
            // Another run's build replacing the binary (a test of pins).
            let junk = slot.join(format!("{name}.junk"));
            let _ = std::fs::write(&junk, "not a program")
                .and_then(|()| std::fs::rename(&junk, &latest));
        }
        // A property test's describe function sees the files its test does.
        for (j, (t, _)) in mir.test_describe.iter().enumerate() {
            if let Some(place) = mir.tests.iter().position(|x| x.1 == *t)
                && world.real_files.contains(&place)
            {
                world.real_files.push(mir.tests.len() + j);
            }
        }
        let servers: Result<Vec<native_tests::Server>, String> = built.and_then(|_| {
            (0..jobs.min(selected.len()))
                .map(|_| native_tests::Server::start(&bin, spans.clone(), &world))
                .collect()
        });
        timing("test server start", started.elapsed());
        match servers {
            Ok(servers) => {
                runners = servers
                    .into_iter()
                    .map(|server| NativeRunner {
                        server,
                        map: &project.map,
                        index: index.clone(),
                    })
                    .collect();
            }
            Err(e) => {
                eprintln!("error: {e}");
                report.errors = true;
                return;
            }
        }
    }
    report.any = true;
    let mut results = Vec::new();
    let mut records = Vec::new();
    let (mut passed, mut failed) = (0, 0);
    let started = std::time::Instant::now();
    // What one test did: its output, its result, how many fuzz inputs ran,
    // what it printed to stderr other than panic reports, and the real
    // files it read through its in-memory ones.
    type Outcome = (
        String,
        Result<(), crate::panic::Panic>,
        Option<u64>,
        String,
        std::collections::BTreeSet<String>,
    );
    let run_one = |runner: &mut NativeRunner,
                   name: &String,
                   func: rain_mir::FnId,
                   kind: rain_syntax::ast::TestKind|
     -> Outcome {
        let mut fuzz_inputs = None;
        let (output, result) = match kind {
            rain_syntax::ast::TestKind::Test => {
                let (out, panic) = property::Runner::run(runner, func, &[]);
                (out, panic.map_or(Ok(()), Err))
            }
            rain_syntax::ast::TestKind::Property => {
                let describe = mir
                    .test_describe
                    .iter()
                    .find(|(f, _)| *f == func)
                    .map(|(_, d)| *d);
                let o = property::run_property(runner, func, describe, seed.unwrap_or(0), name);
                (o.output, o.panic.map_or(Ok(()), Err))
            }
            rain_syntax::ast::TestKind::Fuzz => {
                let dir = property::corpus_dir(&corpus_root, name);
                let budget = fuzz.map(std::time::Duration::from_secs);
                let o = property::run_fuzz(runner, func, name, &dir, budget, seed.unwrap_or(0));
                fuzz_inputs = o.fuzz_inputs;
                (o.output, o.panic.map_or(Ok(()), Err))
            }
        };
        (
            output,
            result,
            fuzz_inputs,
            runner.server.take_stderr(),
            runner.server.take_files(),
        )
    };
    let outcomes: Vec<Outcome> = if runners.len() <= 1 {
        // One at a time: each test's stderr is passed on as it ends.
        selected
            .iter()
            .map(|(name, func, _, _, kind)| {
                let o = run_one(&mut runners[0], name, *func, *kind);
                eprint!("{}", o.3);
                o
            })
            .collect()
    } else {
        // Each server's thread takes the next test until none are left;
        // stderr is passed on afterwards in the tests' order.
        let next = std::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<Outcome>>> = selected
            .iter()
            .map(|_| std::sync::Mutex::new(None))
            .collect();
        std::thread::scope(|scope| {
            for mut runner in runners.drain(..) {
                let (next, slots, selected, run_one) = (&next, &slots, &selected, &run_one);
                scope.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((name, func, _, _, kind)) = selected.get(i) else {
                            break;
                        };
                        let o = run_one(&mut runner, name, *func, *kind);
                        *slots[i].lock().expect("test slot") = Some(o);
                    }
                });
            }
        });
        let outcomes: Vec<Outcome> = slots
            .into_iter()
            .map(|m| m.into_inner().expect("test slot").expect("every test ran"))
            .collect();
        for o in &outcomes {
            eprint!("{}", o.3);
        }
        outcomes
    };
    // Each test's place among the tests, and whether it's cached.
    let mut places: Vec<(usize, bool)> = Vec::new();
    let mut recorded = Vec::new();
    for (((name, _, span, reach, _), (output, result, fuzz_inputs, _, files)), place) in
        selected.into_iter().zip(outcomes).zip(order)
    {
        let at = docs.as_ref().map_or(span, |d| d.map(&project.map, span));
        let file = project.map.file(at.file);
        let line = file.line_col(at.start).line;
        let panic = result.err().map(|mut p| {
            if let Some(d) = &docs {
                d.map_panic(&project.map, &mut p);
            }
            panic_diagnostic(&project.map, &p)
        });
        if panic.is_some() {
            failed += 1;
        } else {
            passed += 1;
        }
        records.push((name.clone(), reach, panic.is_none()));
        // A result whose real files can't all be named isn't kept.
        if let Some(r) = to_record.remove(&place)
            && let Some(files) = test_cache::file_inputs(&files)
        {
            recorded.push((r, panic.is_none(), output.clone(), files));
        }
        places.push((place, false));
        results.push((
            name.clone(),
            file.name.clone(),
            line,
            output,
            panic,
            fuzz_inputs,
        ));
    }
    let cached_count = hits.len();
    for (place, name, span, output) in hits {
        let at = docs.as_ref().map_or(span, |d| d.map(&project.map, span));
        let file = project.map.file(at.file);
        let line = file.line_col(at.start).line;
        passed += 1;
        places.push((place, true));
        results.push((name.clone(), file.name.clone(), line, output, None, None));
    }
    // In the tests' order, cached ones among the others.
    let mut both: Vec<_> = places.into_iter().zip(results).collect();
    both.sort_by_key(|((place, _), _)| *place);
    let (places, results): (Vec<(usize, bool)>, Vec<_>) = both.into_iter().unzip();
    timing("running tests", started.elapsed());
    if std_docs.is_none() {
        timed("test cache", || cache.save(&records));
    }
    if let Some(db) = &mut results_db {
        let rows: Vec<test_cache::SavedResult> = recorded
            .iter()
            .map(|((key, f, ti), ok, out, files)| {
                (
                    key.as_str(),
                    f.as_str(),
                    ti,
                    *ok,
                    out.as_str(),
                    files.as_str(),
                )
            })
            .collect();
        timed("test results", || db.save(&rows));
    }
    // The standard library's doc-example lint: every public declaration
    // has an example.
    let missing: Vec<Diagnostic> = if std_docs.is_some() {
        project
            .diagnostics
            .iter()
            .filter(|d| d.code.id == "L0004")
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    if !missing.is_empty() {
        eprint!("{}", render::human(&project.map, &missing));
        eprintln!(
            "error: {} public declarations have no doc example",
            missing.len()
        );
        failed += 1;
    }
    match format {
        Format::Json => {
            for ((name, file, line, output, panic, fuzz_inputs), (place, hit)) in
                results.iter().zip(&places)
            {
                let panic = panic.as_ref().map(|d| {
                    let v: serde_json::Value =
                        serde_json::from_str(&render::json(&project.map, std::slice::from_ref(d)))
                            .expect("json");
                    v["diagnostics"][0].clone()
                });
                let mut v = serde_json::json!({
                    "name": name, "file": file, "line": line,
                    "passed": panic.is_none(), "output": output, "panic": panic,
                    "fuzz_inputs": fuzz_inputs,
                });
                if cached_mode {
                    v["cached"] = serde_json::json!(hit);
                    v["cache"] = serde_json::json!(cache_note.get(place));
                }
                report.tests.push(v);
            }
        }
        Format::Human => {
            use std::fmt::Write;
            for ((name, file, line, output, panic, fuzz_inputs), (_, hit)) in
                results.iter().zip(&places)
            {
                let status = if panic.is_some() { "FAILED" } else { "ok" };
                let inputs = fuzz_inputs.map_or(String::new(), |n| format!(" ({n} fuzz inputs)"));
                let hit = if *hit { " (cached)" } else { "" };
                println!("test {file}:{line} {name} ... {status}{inputs}{hit}");
                if let Some(d) = panic {
                    let _ = write!(
                        report.details,
                        "\n---- {name} ({file}:{line}) ----\n{output}{}",
                        render::human(&project.map, std::slice::from_ref(d))
                    );
                }
            }
        }
    }
    report.ran += results.len();
    report.passed += passed;
    report.failed += failed;
    report.skipped += skipped;
    if cached_mode {
        *report.cached.get_or_insert(0) += cached_count;
    }
    report.outside_tests += outside_tests;
    report.outside_seen.extend(outside_seen);
}

/// A runtime panic as a diagnostic: the values involved and the call stack
/// become notes.
fn panic_diagnostic(map: &SourceMap, p: &crate::panic::Panic) -> Diagnostic {
    let mut d = Diagnostic::new(p.code, p.message.clone()).at(p.span);
    if let Some(l) = &p.label {
        d = d.label(l.clone());
    }
    if let Some((span, msg)) = &p.secondary {
        d = d.secondary(*span, msg.clone());
    }
    for v in &p.values {
        d = d.note(format!("values: {v}"));
    }
    // Long stacks (runaway recursion) keep the innermost 8 frames and the outermost 2.
    let n = p.stack.len();
    for (i, (name, span)) in p.stack.iter().enumerate() {
        if n > 12 && (8..n - 2).contains(&i) {
            if i == 8 {
                d = d.note(format!("... {} more frames ...", n - 10));
            }
            continue;
        }
        let file = map.file(span.file);
        let lc = file.line_col(span.start);
        d = d.note(format!(
            "in `{name}` at {}:{}:{}",
            file.name, lc.line, lc.col
        ));
    }
    d
}

/// Type-checks the project with the core library, unless syntax, file or
/// manifest errors make the result unreliable (naming errors don't).
/// Type-checks, then lowers to MIR and checks ownership. Returns the MIR
/// when there were no errors.
fn analyze(project: &mut drop::Project) -> Option<rain_mir::Program> {
    analyze_both(project, None).map(|(_, mir)| mir)
}

/// `rain check`'s analysis: like [`analyze`], but leaving out the function
/// bodies an earlier check found clean, and the ownership check of code
/// whose result it kept, and remembering this check's clean ones
/// (`check_cache`). Reports the same diagnostics as a full check.
fn check_with_cache(project: &mut drop::Project, path: &Path) {
    check_saving(project, path, None);
}

/// [`check_with_cache`], also checking the bodies `also` picks (as `rain
/// query refs` does), and returning the typed program with what the
/// cache saved when it could be lowered (no type errors): what each
/// function touches is worked out from them ([`touches::compute`]).
pub(crate) fn check_saving(
    project: &mut drop::Project,
    path: &Path,
    also: Option<std::rc::Rc<check_cache::AlsoFn>>,
) -> Option<(rain_hir::Program, check_cache::Saved)> {
    let mut cache = check_cache::CheckCache::open(path, project);
    if let Some(a) = &also {
        cache.check_also(std::rc::Rc::clone(a));
    }
    let had_core = project.core.is_some();
    let (mut core, mut partial) = type_check_partial(project, &mut cache)?;
    if !partial.program().unloadable.is_empty() {
        // A body saved in an interface file didn't load into this program:
        // check everything from source.
        unloadable_note(partial.program());
        *project = drop::load_from_source(path, false);
        cache = check_cache::CheckCache::open(path, project);
        if let Some(a) = &also {
            cache.check_also(std::rc::Rc::clone(a));
        }
        (core, partial) = type_check_partial(project, &mut cache)?;
    }
    if !cache.inferred_unchanged(partial.program()) {
        // A return or block type inferred from a body changed, so bodies
        // left out may now check differently: check everything.
        *project = drop::load_with_interfaces(path);
        cache.forget();
        (core, partial) = type_check_partial(project, &mut cache)?;
    }
    report_checked(partial.program());
    let total = partial
        .program()
        .def_spans
        .iter()
        .filter(|s| s.is_some())
        .count();
    if std::env::var_os("RAIN_TIMINGS").is_some() {
        eprintln!(
            "timing: cache reused {} of {total} function bodies",
            check_cache::CheckCache::reused(partial.program())
        );
    }
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        let more = ownership_despite_errors(project, partial.program());
        project.diagnostics.extend(more);
        return None;
    }
    let mut mir = timed("lower", || {
        rain_mir::lower::lower_for_check(partial.program())
    });
    // Generic code that what was checked reaches other than by calling it
    // (an interface's vtable, a `finalize`) may have been left out: its
    // instances need their bodies, as in a full check.
    let mut asked = std::collections::BTreeSet::new();
    while !mir.missing.is_empty() && mir.missing.iter().any(|f| asked.insert(*f)) {
        timing_note(&format!(
            "checking {} left-out bodies that instances need",
            mir.missing.len()
        ));
        let more = {
            let input = hir_input(project, &core);
            partial.check_more(&input, &mir.missing)
        };
        project.diagnostics.extend(more);
        if render::count(&project.diagnostics, Severity::Error) > 0 {
            return None;
        }
        mir = timed("lower", || {
            rain_mir::lower::lower_for_check(partial.program())
        });
    }
    let program = partial.into_program();
    let checked = timed("borrowck", || borrowck(project, &program, &mir));
    let found_in = check_cache::found_in(&mir, &checked);
    let mut diags: Vec<Diagnostic> = checked.into_iter().map(|(_, d)| d).collect();
    diags.extend(mir.diags.iter().cloned());
    let per_fn = timed("capabilities", || {
        let summaries = cache.summaries(&program, &mir);
        caps::per_function(project, &mir, &summaries)
    });
    let used = caps::by_drop(project, &mir, &per_fn, &cache.skipped_uses(&program));
    diags.extend(caps::check_with(project, &used));
    diags.extend(caps::contract_uses(project, &mir, &per_fn));
    diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
    project.diagnostics.extend(diags);
    let saved = timed("cache", || {
        cache.save(
            &project.map,
            &program,
            &mir,
            &per_fn,
            &project.diagnostics,
            &found_in,
        )
    });
    if had_core {
        project.core = Some(core);
    }
    write_interfaces(project, &program, &saved);
    timed("index update", || {
        index::update(project, &program, &saved, cache.print())
    });
    Some((program, saved))
}

/// Writes interface files for the drops read from source whose check was
/// clean (docs/interfaces.md), unless `RAIN_INTERFACES=0`.
pub(crate) fn write_interfaces(
    project: &drop::Project,
    program: &rain_hir::Program,
    saved: &check_cache::Saved,
) {
    if !iface::enabled() || project.core.is_none() {
        return;
    }
    timed("interfaces", || {
        iface::write_all(
            project,
            &iface::Saved {
                program,
                records: &saved.records,
                bodies: &saved.bodies,
                diagnostics: &project.diagnostics,
            },
        )
    });
}

/// With `RAIN_TIMINGS=1`, which saved bodies of interface files didn't
/// load (the check starts again from source).
pub(crate) fn unloadable_note(program: &rain_hir::Program) {
    let keys: Vec<String> = program
        .unloadable
        .iter()
        .take(3)
        .map(|f| program.func_key(*f))
        .collect();
    timing_note(&format!(
        "{} bodies of interface files didn't load ({}); checking from source",
        program.unloadable.len(),
        keys.join(", ")
    ));
}

/// With `RAIN_TIMINGS=1`, how many function bodies were checked, by drop
/// (not left out, loaded from a cache, or loaded from an interface file).
fn report_checked(program: &rain_hir::Program) {
    if std::env::var_os("RAIN_TIMINGS").is_none() {
        return;
    }
    let mut by_drop: Vec<usize> = vec![0; program.drops.len()];
    let mut seen: Vec<bool> = vec![false; program.drops.len()];
    for (i, s) in program.def_spans.iter().enumerate() {
        if s.is_none() {
            continue;
        }
        let id = rain_hir::FuncId(i as u32);
        let d = program.func(id).drop;
        seen[d] = true;
        let checked = matches!(program.func(id).body, rain_hir::FuncBody::Code(_))
            && !program.loaded.contains(&id)
            && !program.from_interface.contains(&id);
        if checked {
            by_drop[d] += 1;
        }
    }
    let parts: Vec<String> = (0..program.drops.len())
        .filter(|&d| seen[d])
        .map(|d| format!("{} {}", program.drops[d], by_drop[d]))
        .collect();
    eprintln!(
        "timing: bodies checked: {}; from interface files: {}",
        parts.join(", "),
        program.from_interface.len()
    );
}

/// [`type_check`] for `rain check`, keeping the check open so bodies it
/// left out can be checked after all ([`rain_hir::Partial`]); the core
/// library's drop with it.
fn type_check_partial(
    project: &mut drop::Project,
    cache: &mut check_cache::CheckCache,
) -> Option<(drop::Drop, rain_hir::Partial)> {
    let structural = project
        .diagnostics
        .iter()
        .any(|d| d.severity() == Severity::Error && !d.code.id.starts_with("E020"));
    if structural || project.drops.iter().all(|d| d.files.is_empty()) {
        return None;
    }
    let core = take_core(project);
    let (partial, diags) = {
        let input = hir_input(project, &core);
        let (partial, diags, times) =
            rain_hir::check_partial(&input, Some(cache as &mut dyn rain_hir::BodyCache));
        for (name, d) in times {
            timing(name, d);
        }
        (partial, diags)
    };
    project.diagnostics.extend(diags);
    Some((core, partial))
}

/// The ownership check, with the MIR function each diagnostic came from.
/// It leaves out code whose result `rain check`'s cache kept: functions
/// lowered from a body the cache says is unchanged and was clean
/// ([`rain_hir::Program::unchanged`]). A release build of the compiler
/// also leaves out the standard library's functions: their code is built
/// into the compiler, so they can't change, and debug builds (which the
/// test suite uses) still check them. Saves about 20 ms per build.
pub(crate) fn borrowck(
    project: &drop::Project,
    program: &rain_hir::Program,
    mir: &rain_mir::Program,
) -> Vec<(usize, Diagnostic)> {
    let all = cfg!(debug_assertions) || std::env::var_os("RAIN_CHECK_STD").is_some();
    let std: Vec<bool> = (0..mir.drops.len())
        .map(|d| {
            !all && (mir.drops[d].core
                || project
                    .drops
                    .get(d)
                    .is_some_and(|p| p.std && p.name == mir.drops[d].name))
        })
        .collect();
    let reused = |i: usize| {
        mir.origins
            .get(i)
            .copied()
            .flatten()
            .is_some_and(|o| program.unchanged.contains(&o))
    };
    let wanted = |f: &rain_mir::Function| {
        !f.instance && !f.skipped && !std.get(f.drop).copied().unwrap_or(false)
    };
    if std::env::var_os("RAIN_TIMINGS").is_some() {
        // Counting check-only copies `lower_for_check` left out for the
        // same reason (not those of bodies left out).
        let (mut n, mut r) = (0, 0);
        for (i, f) in mir.funcs.iter().enumerate() {
            let stub = f.skipped
                && f.check_only
                && reused(i)
                && mir.origins[i].is_some_and(|o| !program.skipped.contains(&o));
            if wanted(f) || stub {
                n += 1;
                r += usize::from(reused(i));
            }
        }
        eprintln!("timing: ownership reused {r} of {n} functions");
    }
    let checked = rain_mir::borrowck::check_each(mir, |i, f| wanted(f) && !reused(i));
    let lint = timed("clone lint", || {
        clone_lint::unneeded(project, program, mir, &checked, &|i, f| {
            wanted(f) && !reused(i)
        })
    });
    let mut out = checked;
    out.extend(lint);
    out
}

/// [`borrowck`] without the clone lint (L0010): for a program with type
/// errors, whose ownership errors are all that's wanted.
fn borrowck_only(
    project: &drop::Project,
    program: &rain_hir::Program,
    mir: &rain_mir::Program,
) -> Vec<(usize, Diagnostic)> {
    let all = cfg!(debug_assertions) || std::env::var_os("RAIN_CHECK_STD").is_some();
    let std: Vec<bool> = (0..mir.drops.len())
        .map(|d| {
            !all && (mir.drops[d].core
                || project
                    .drops
                    .get(d)
                    .is_some_and(|p| p.std && p.name == mir.drops[d].name))
        })
        .collect();
    let reused = |i: usize| {
        mir.origins
            .get(i)
            .copied()
            .flatten()
            .is_some_and(|o| program.unchanged.contains(&o))
    };
    rain_mir::borrowck::check_each(mir, |i, f| {
        !f.instance && !f.skipped && !std.get(f.drop).copied().unwrap_or(false) && !reused(i)
    })
}

/// [`analyze_both`] for a build or a run: clean functions' bodies are
/// loaded from `rain check`'s cache instead of checked, the ownership
/// check reuses their results, and the cache is saved afterwards. Reports
/// the same diagnostics and makes the same program as a full analysis.
fn analyze_cached(
    project: &mut drop::Project,
    path: &Path,
) -> Option<(rain_hir::Program, rain_mir::Program)> {
    let mut cache = check_cache::CheckCache::open(path, project).for_build();
    analyze_with(project, &mut cache, &mut |source| {
        if source {
            drop::load_from_source(path, false)
        } else {
            drop::load_with_interfaces(path)
        }
    })
}

/// [`analyze_cached`] with the cache to use, and how to load the project
/// again if loaded bodies can't be trusted (`true`: every drop from
/// source, when an interface file's body didn't load).
fn analyze_with(
    project: &mut drop::Project,
    cache: &mut check_cache::CheckCache,
    reload: &mut dyn FnMut(bool) -> drop::Project,
) -> Option<(rain_hir::Program, rain_mir::Program)> {
    let mut program = type_check(project, Some(cache as &mut dyn rain_hir::BodyCache))?;
    if !program.unloadable.is_empty() {
        unloadable_note(&program);
        *project = reload(true);
        cache.reopen(project);
        program = type_check(project, Some(cache as &mut dyn rain_hir::BodyCache))?;
    }
    if !cache.inferred_unchanged(&program) {
        // A return or block type inferred from a body changed, so loaded
        // bodies may no longer be what checking would give: check all.
        *project = reload(false);
        cache.forget();
        program = type_check(project, Some(cache as &mut dyn rain_hir::BodyCache))?;
    }
    report_checked(&program);
    if std::env::var_os("RAIN_TIMINGS").is_some() {
        let total = program.def_spans.iter().filter(|s| s.is_some()).count();
        eprintln!(
            "timing: build loaded {} of {total} function bodies",
            program.loaded.len()
        );
    }
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        let more = ownership_despite_errors(project, &program);
        project.diagnostics.extend(more);
        return None;
    }
    let mir = timed("lower", || rain_mir::lower::lower(&program));
    let checked = timed("borrowck", || borrowck(project, &program, &mir));
    let found_in = check_cache::found_in(&mir, &checked);
    let mut diags: Vec<Diagnostic> = checked.into_iter().map(|(_, d)| d).collect();
    diags.extend(mir.diags.iter().cloned());
    let per_fn = timed("capabilities", || {
        caps::per_function(project, &mir, &std::collections::BTreeMap::new())
    });
    let used = caps::by_drop(project, &mir, &per_fn, &[]);
    diags.extend(caps::check_with(project, &used));
    diags.extend(caps::contract_uses(project, &mir, &per_fn));
    diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
    let ok = render::count(&diags, Severity::Error) == 0;
    project.diagnostics.extend(diags);
    let saved = timed("cache", || {
        cache.save(
            &project.map,
            &program,
            &mir,
            &per_fn,
            &project.diagnostics,
            &found_in,
        )
    });
    write_interfaces(project, &program, &saved);
    ok.then_some((program, mir))
}

/// Like [`analyze`], also returning the typed program.
fn analyze_both(
    project: &mut drop::Project,
    cache: Option<&mut dyn rain_hir::BodyCache>,
) -> Option<(rain_hir::Program, rain_mir::Program)> {
    let program = type_check(project, cache)?;
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        let more = ownership_despite_errors(project, &program);
        project.diagnostics.extend(more);
        return None;
    }
    let mir = timed("lower", || rain_mir::lower::lower(&program));
    let mut diags: Vec<Diagnostic> = timed("borrowck", || borrowck(project, &program, &mir))
        .into_iter()
        .map(|(_, d)| d)
        .collect();
    // Found while lowering: values escaping an arena (E0701).
    diags.extend(mir.diags.iter().cloned());
    diags.extend(timed("capabilities", || caps::check(project, &mir)));
    diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
    let ok = render::count(&diags, Severity::Error) == 0;
    project.diagnostics.extend(diags);
    ok.then_some((program, mir))
}

/// The ownership errors of a program with type errors, when every error is
/// inside a function's definition and every signature, field and constant
/// type is sound: those functions are left out (stubs, as `rain check`'s
/// cache leaves out clean ones) and the rest are lowered and checked, so
/// one check (and one `rain fix` pass) sees both kinds. Nothing when an
/// error is elsewhere or in a method that yields, as before. Sorted by
/// span, after the type errors.
fn ownership_despite_errors(
    project: &drop::Project,
    program: &rain_hir::Program,
) -> Vec<Diagnostic> {
    use rain_hir::{FuncBody, FuncId, Ty};
    let mut bad = std::collections::BTreeSet::new();
    for d in &project.diagnostics {
        if d.severity() != Severity::Error {
            continue;
        }
        let Some(s) = d.span else {
            return Vec::new();
        };
        // The innermost definition holding it (`main`'s statements hold
        // the entry file's `def`s).
        let mut best: Option<(u32, FuncId)> = None;
        for (i, def) in program.def_spans.iter().enumerate() {
            if let Some(def) = def
                && def.file == s.file
                && def.start <= s.start
                && s.end <= def.end
                && best.is_none_or(|(len, _)| def.end - def.start < len)
            {
                best = Some((def.end - def.start, FuncId(i as u32)));
            }
        }
        let Some((_, f)) = best else {
            return Vec::new();
        };
        bad.insert(f);
    }
    if bad.is_empty() || bad.iter().any(|f| program.func(*f).block.is_some()) {
        return Vec::new();
    }
    let unsound = |t: &Ty| program.mentions(*t, Ty::Error);
    let signatures = program.funcs.iter().any(|f| {
        f.params.iter().any(|p| unsound(&p.ty))
            || unsound(&f.ret)
            || f.block
                .as_ref()
                .is_some_and(|b| b.params.iter().any(unsound) || unsound(&b.ret))
    });
    let fields = program.types.iter().any(|t| {
        t.kind == rain_hir::TypeKind::Unsupported || t.fields.iter().any(|f| unsound(&f.ty))
    });
    if signatures || fields || program.consts.iter().any(|c| unsound(&c.ty)) {
        return Vec::new();
    }
    let mut p = program.clone();
    for f in &bad {
        p.funcs[f.0 as usize].body = FuncBody::Missing;
    }
    let mir = rain_mir::lower::lower_for_check(&p);
    let mut diags: Vec<Diagnostic> = borrowck_only(project, &p, &mir)
        .into_iter()
        .map(|(_, d)| d)
        .collect();
    diags.extend(mir.diags.iter().cloned());
    diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
    diags
}

fn type_check(
    project: &mut drop::Project,
    cache: Option<&mut dyn rain_hir::BodyCache>,
) -> Option<rain_hir::Program> {
    type_check_by(project, |input| {
        let (program, diags, times) = rain_hir::check_timed(input, cache);
        for (name, d) in times {
            timing(name, d);
        }
        (program, diags)
    })
}

/// [`type_check`] with every body checked, and which declaration each type
/// name in the source means (for `rain edit`'s references).
pub(crate) fn type_check_names(
    project: &mut drop::Project,
) -> Option<(rain_hir::Program, rain_hir::Names)> {
    let mut found = rain_hir::Names::default();
    let program = type_check_by(project, |input| {
        let (program, diags, names) = rain_hir::check_with_names(input);
        found = names;
        (program, diags)
    })?;
    Some((program, found))
}

fn type_check_by(
    project: &mut drop::Project,
    check: impl FnOnce(&rain_hir::Input) -> (rain_hir::Program, Vec<Diagnostic>),
) -> Option<rain_hir::Program> {
    let structural = project
        .diagnostics
        .iter()
        .any(|d| d.severity() == Severity::Error && !d.code.id.starts_with("E020"));
    if structural || project.drops.iter().all(|d| d.files.is_empty()) {
        return None;
    }
    let had_core = project.core.is_some();
    let core = take_core(project);
    let input = hir_input(project, &core);
    let (program, diags) = check(&input);
    project.diagnostics.extend(diags);
    if had_core {
        project.core = Some(core);
    }
    Some(program)
}

/// The core library: the project's, when it was loaded with it (from its
/// interface file, perhaps), else parsed now.
pub(crate) fn take_core(project: &mut drop::Project) -> drop::Drop {
    match project.core.take() {
        Some(c) => c,
        None => {
            let (core, diags) = timed("core", || core::load(&mut project.map));
            project.diagnostics.extend(diags);
            core
        }
    }
}

/// With `RAIN_TIMINGS=1`, prints how long a phase took to stderr.
pub(crate) fn timing(name: &str, d: std::time::Duration) {
    if std::env::var_os("RAIN_TIMINGS").is_some() {
        eprintln!("timing: {name} {:.1}ms", d.as_secs_f64() * 1000.0);
    }
}

/// With `RAIN_TIMINGS=1`, prints a note about the build to stderr.
pub(crate) fn timing_note(note: &str) {
    if std::env::var_os("RAIN_TIMINGS").is_some() {
        eprintln!("timing: {note}");
    }
}

/// Runs `f`, recording how long it took under `name`.
fn timed<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let t = std::time::Instant::now();
    let r = f();
    timing(name, t.elapsed());
    r
}

/// The checker's input: the project's drops, then the core library.
fn hir_input<'a>(project: &'a drop::Project, core: &'a drop::Drop) -> rain_hir::Input<'a> {
    let mut all: Vec<&drop::Drop> = project.drops.iter().collect();
    all.push(core);
    let index_of: std::collections::BTreeMap<&str, usize> = all
        .iter()
        .enumerate()
        .map(|(i, d)| (d.name.as_str(), i))
        .collect();
    let n = all.len();
    rain_hir::Input {
        map: &project.map,
        drops: all
            .iter()
            .enumerate()
            .map(|(di, d)| {
                let file_index: std::collections::BTreeMap<&Path, usize> = d
                    .files
                    .iter()
                    .enumerate()
                    .map(|(i, f)| (f.path.as_path(), i))
                    .collect();
                rain_hir::InputDrop {
                    name: d.name.clone(),
                    namespace: d.namespace.clone(),
                    core: di == n - 1,
                    contracts_dev_only: d.manifest.as_ref().is_some_and(|m| m.contracts_dev_only),
                    stripped: d
                        .interface
                        .as_deref()
                        .filter(|_| d.from_interface)
                        .map(|i| i as &dyn rain_hir::StrippedBodies),
                    files: d
                        .files
                        .iter()
                        .map(|f| rain_hir::InputFile {
                            id: f.id,
                            ast: &f.ast,
                            requires: f
                                .requires
                                .iter()
                                .filter_map(|p| file_index.get(p.as_path()).copied())
                                .collect(),
                            drop_requires: f
                                .drop_requires
                                .iter()
                                .filter_map(|n| index_of.get(n.as_str()).copied())
                                .collect(),
                            templates: f
                                .templates
                                .iter()
                                .map(|(lit, id, _)| (lit.clone(), *id))
                                .collect(),
                            embeds: f
                                .embeds
                                .iter()
                                .map(|e| {
                                    (
                                        e.pattern.clone(),
                                        e.text,
                                        e.files
                                            .iter()
                                            .map(|x| (x.key.clone(), x.id.clone()))
                                            .collect(),
                                    )
                                })
                                .collect(),
                        })
                        .collect(),
                }
            })
            .collect(),
        main_drop: Some(0),
        embeds: embedded(&all),
    }
}

/// Every file the drops' `embed` and `embed_text` calls matched, once each,
/// sorted by id.
fn embedded(drops: &[&drop::Drop]) -> Vec<rain_hir::Embedded> {
    let mut by_id: std::collections::BTreeMap<String, rain_hir::Embedded> = Default::default();
    for d in drops {
        for f in &d.files {
            for call in &f.embeds {
                for x in &call.files {
                    by_id
                        .entry(x.id.clone())
                        .or_insert_with(|| rain_hir::Embedded {
                            id: x.id.clone(),
                            path: x.path.clone(),
                            bytes: x.bytes.clone(),
                        });
                }
            }
        }
    }
    by_id.into_values().collect()
}

/// Marks every syntax error after the first in a file as a possible
/// consequence of it.
fn mark_root_causes(diagnostics: &mut [Diagnostic]) {
    let mut seen: Vec<rain_diagnostics::FileId> = Vec::new();
    for d in diagnostics.iter_mut() {
        if !d.code.id.starts_with("E01") {
            continue;
        }
        if let Some(span) = d.span {
            if seen.contains(&span.file) {
                d.root_cause = false;
            } else {
                seen.push(span.file);
            }
        }
    }
}

/// `.rn` files named by `paths`, directories searched recursively (skipping
/// hidden directories and `target`), sorted and without duplicates.
fn rn_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !name.starts_with('.') && name != "target" {
                    walk(&p, out);
                }
            } else if p.extension().is_some_and(|x| x == "rn") {
                out.push(p);
            }
        }
    }
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() {
            walk(p, &mut out);
        } else {
            out.push(p.clone());
        }
    }
    out.sort();
    out.dedup();
    out
}

fn fmt(paths: Vec<PathBuf>, check: bool, stdout: bool, format: Format) -> ExitCode {
    use rain_syntax::fmt::{FmtError, format_source};
    // With no paths, format the current drop's `src/` (like `cargo fmt`),
    // or the current directory outside a drop.
    let paths = if !paths.is_empty() {
        paths
    } else {
        match drop::find_manifest(Path::new(".")) {
            Some(m) => {
                let src = m
                    .parent()
                    .map_or_else(|| PathBuf::from("src"), |p| p.join("src"));
                if src.is_dir() { vec![src] } else { Vec::new() }
            }
            None => vec![PathBuf::from(".")],
        }
    };
    let files = rn_files(&paths);
    if stdout && files.len() != 1 {
        eprintln!("rain fmt: --stdout needs exactly one file");
        return ExitCode::from(2);
    }
    let mut map = SourceMap::new();
    let mut diagnostics = Vec::new();
    let mut unformatted = Vec::new();
    for path in &files {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                diagnostics.push(Diagnostic::new(
                    &E0001,
                    format!("can't read `{}`: {}", display(path), drop::io_reason(&e)),
                ));
                continue;
            }
        };
        let id = map.add(display(path), text.clone());
        match format_source(id, &text) {
            Ok(out) => {
                if stdout {
                    print!("{out}");
                } else if out != text {
                    unformatted.push(display(path));
                    if !check && let Err(e) = write_source(path, &out) {
                        eprintln!("rain fmt: can't write {}: {e}", display(path));
                        return ExitCode::from(2);
                    }
                }
            }
            Err(FmtError::Syntax(mut errs)) => {
                mark_root_causes(&mut errs);
                diagnostics.extend(errs);
            }
            Err(e @ FmtError::Comment { line }) => {
                let offset = text
                    .split_inclusive('\n')
                    .take(line as usize - 1)
                    .map(str::len)
                    .sum::<usize>();
                diagnostics.push(Diagnostic::new(&E0003, e.to_string()).at(Span::at(id, offset)));
            }
            Err(e @ FmtError::Changed) => {
                diagnostics.push(Diagnostic::new(&E0003, e.to_string()).at(Span::at(id, 0)));
            }
        }
    }
    let errors = render::count(&diagnostics, Severity::Error);
    match format {
        Format::Json => {
            let report: serde_json::Value = serde_json::from_str(&render::json(&map, &diagnostics))
                .expect("diagnostics render as JSON");
            let mut obj = report.as_object().cloned().unwrap_or_default();
            let key = if check { "unformatted" } else { "formatted" };
            obj.insert(key.to_string(), serde_json::json!(unformatted));
            println!("{}", serde_json::Value::Object(obj));
        }
        Format::Human => {
            eprint!("{}", render::human(&map, &diagnostics));
            for f in &unformatted {
                if check {
                    eprintln!("would reformat {f}");
                } else if !stdout {
                    eprintln!("formatted {f}");
                }
            }
        }
    }
    if errors > 0 || (check && !unformatted.is_empty()) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

fn explain(code: Option<&str>, format: Format) -> ExitCode {
    let Some(id) = code else {
        match format {
            Format::Human => {
                for c in codes::ALL {
                    println!("{}  {}", c.id, c.title);
                }
            }
            Format::Json => {
                let list: Vec<_> = codes::ALL
                    .iter()
                    .map(|c| serde_json::json!({ "code": c.id, "title": c.title }))
                    .collect();
                println!("{}", serde_json::json!({ "version": 1, "codes": list }));
            }
        }
        return ExitCode::SUCCESS;
    };
    let Some(c) = codes::lookup(id) else {
        eprintln!("rain explain: no error code `{id}`; run `rain explain` to list them");
        return ExitCode::from(2);
    };
    match format {
        Format::Human => print!("{}", c.explanation),
        Format::Json => println!(
            "{}",
            serde_json::json!({
                "version": 1,
                "code": c.id,
                "title": c.title,
                "severity": c.severity,
                "explanation": c.explanation,
            })
        ),
    }
    ExitCode::SUCCESS
}
