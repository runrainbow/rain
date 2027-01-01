//! Drops written for the self-hosted compiler (selfhost/README.md): their
//! tests pass as dev builds (`rain test`) and release builds.

use std::path::{Path, PathBuf};
use std::process::Command;

fn selfhost() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../selfhost")
}

/// Whether LLVM's shared library is where `selfhost/llvm` looks for it
/// (Homebrew's `llvm@22` or Ubuntu's `llvm-22`).
fn have_llvm() -> bool {
    [
        "/opt/homebrew/opt/llvm@22/lib/libLLVM.dylib",
        "/usr/lib/llvm-22/lib/libLLVM.so",
    ]
    .iter()
    .any(|p| Path::new(p).exists())
}

#[test]
fn llvm_bindings_pass_their_tests() {
    if !have_llvm() {
        eprintln!("skipped: LLVM 22's shared library wasn't found");
        return;
    }
    let dir = selfhost().join("llvm");
    for mode in [&["test"][..], &["test", "--release"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_rain"))
            .args(mode)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{mode:?}:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// The `Os` operations a compiler's source lists, in order, as
/// `NAME PARAMS RET CAPABILITY`: `call` starts each entry.
fn os_operations(source: &str, call: &str) -> Vec<String> {
    let mut out = Vec::new();
    for entry in source.split(call).skip(1) {
        let args: Vec<&str> = entry[..entry.find(')').unwrap()]
            .split(',')
            .map(|a| a.trim().trim_matches(['"', '\'']))
            .filter(|a| !a.is_empty() && *a != "mut t")
            .collect();
        // An operation without parameters has one word fewer.
        out.push(args.join(" "));
    }
    out
}

/// The port knows every operation of the standard library's `Os` that the
/// Rust compiler does: one missing makes it stop on any program that
/// reaches it (`Os.temp_salt`).
#[test]
fn port_has_every_os_operation() {
    let read = |p: &str| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(p);
        std::fs::read_to_string(path).unwrap()
    };
    let part = |text: &str, from: &str, to: &str| {
        let start = text.find(from).unwrap();
        let end = start + text[start..].find(to).unwrap();
        text[start..end].to_string()
    };
    let rust = part(&read("crates/mir/src/lib.rs"), "pub const OS_OPS", "\n];");
    let port = part(
        &read("selfhost/mir/src/mir/lib.rn"),
        "def self.os_ops",
        "private def self.os(",
    );
    let rust = os_operations(&rust, " os(");
    let port = os_operations(&port, "Mir.os(");
    assert!(rust.len() > 80, "only {} operations found", rust.len());
    let missing: Vec<&String> = rust.iter().filter(|x| !port.contains(x)).collect();
    assert!(missing.is_empty(), "not in selfhost/mir: {missing:?}");
    assert_eq!(rust, port);
}

/// `rain test` in `selfhost/NAME` passes.
fn drop_passes_its_tests(name: &str) {
    let dir = selfhost().join(name);
    let out = Command::new(env!("CARGO_BIN_EXE_rain"))
        .arg("test")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{name}:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn compare_passes_its_tests() {
    drop_passes_its_tests("compare");
}

#[test]
fn diagnostics_port_passes_its_tests() {
    drop_passes_its_tests("diagnostics");
}

#[test]
fn syntax_port_passes_its_tests() {
    drop_passes_its_tests("syntax");
}

#[test]
fn hir_port_passes_its_tests() {
    drop_passes_its_tests("hir");
}

#[test]
fn mir_port_passes_its_tests() {
    drop_passes_its_tests("mir");
}

/// The SQLite binding the port's definition index uses (libsqlite3).
#[test]
fn sqlite_binding_passes_its_tests() {
    drop_passes_its_tests("sqlite");
}

/// The backend's port links LLVM through `selfhost/llvm` (`emit.rn`).
#[test]
fn codegen_port_passes_its_tests() {
    if !have_llvm() {
        eprintln!("skipped: LLVM 22's shared library wasn't found");
        return;
    }
    drop_passes_its_tests("codegen");
}

/// The port's driver links LLVM too, through the backend's port.
#[test]
fn driver_port_passes_its_tests() {
    if !have_llvm() {
        eprintln!("skipped: LLVM 22's shared library wasn't found");
        return;
    }
    drop_passes_its_tests("driver");
}

/// Every layer of `rain dump` prints the same text twice, and
/// `selfhost/compare` finds the compiler the same as itself.
#[test]
fn dumps_are_stable_and_compare_finds_no_difference() {
    let rain = env!("CARGO_BIN_EXE_rain");
    let input = selfhost().join("../tests/run-pass/arithmetic.rn");
    for layer in [
        "ast",
        "hir",
        "mir",
        "ir",
        "diagnostics",
        "syntax",
        "input",
        "codec",
    ] {
        let run = || {
            Command::new(rain)
                .args(["dump", layer])
                .arg(&input)
                .output()
                .unwrap()
        };
        let (a, b) = (run(), run());
        assert!(
            a.status.success(),
            "{layer}: {}",
            String::from_utf8_lossy(&a.stderr)
        );
        assert!(!a.stdout.is_empty(), "{layer}: no output");
        assert_eq!(a.stdout, b.stdout, "{layer}: two dumps differ");
    }
    let hir = Command::new(rain)
        .args(["dump", "hir"])
        .arg(&input)
        .output()
        .unwrap();
    let hir = String::from_utf8_lossy(&hir.stdout);
    assert!(hir.contains("func F"), "{hir}");
    assert!(hir.contains("|main/0 free : T"), "{hir}");
    let signatures = Command::new(rain)
        .args(["dump", "hir", "--no-bodies"])
        .arg(&input)
        .output()
        .unwrap();
    let signatures = String::from_utf8_lossy(&signatures.stdout);
    assert!(signatures.contains("|main/0 free : T"), "{signatures}");
    assert!(signatures.contains(" skipped @"), "{signatures}");
    assert!(
        !signatures.contains("  code exit"),
        "no body is checked: {signatures}"
    );
    let out = Command::new(rain)
        .args(["run", "."])
        .arg("--")
        .arg(format!("--old={rain}"))
        .arg(format!("--new={rain}"))
        .arg(&input)
        .current_dir(selfhost().join("compare"))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains(" layers: all the same; 0 of the old"),
        "{text}"
    );
}

/// The port, built by the Rust compiler, compiles programs that run as the
/// Rust compiler's do: the language's newer parts, and standard drops
/// (`csv`, `http` with TLS and compression), with the ownership check run
/// over the standard library too (which releases leave out), so that a
/// std file the port reads wrong fails here. `selfhost/PORTING.md` says how
/// to run every program in `tests/` through it.
#[test]
fn the_port_compiles_programs() {
    if !have_llvm() {
        eprintln!("skipped: LLVM 22's shared library wasn't found");
        return;
    }
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR")).join("port");
    std::fs::create_dir_all(&tmp).unwrap();
    let port = tmp.join("rain");
    let rain = Path::new(env!("CARGO_BIN_EXE_rain"));
    let out = Command::new(rain)
        .args(["build", "--fast", "-o"])
        .arg(&port)
        .arg(selfhost().join("driver"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "building the port:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tests = selfhost().join("../tests/run-pass");
    for program in [
        "arithmetic.rn",
        "collections/hash.rn",
        "contracts/passing.rn",
        "csv/report.rn",
        "errors/try.rn",
        "http/request_parsing.rn",
        "mut_blocks/kept.rn",
    ] {
        let run = |compiler: &Path| {
            Command::new(compiler)
                .arg("run")
                .arg(tests.join(program))
                .env("RAIN_CACHE_DIR", tmp.join("cache"))
                .env("RAIN_CHECK_STD", "1")
                .output()
                .unwrap()
        };
        let (old, new) = (run(rain), run(&port));
        let text = String::from_utf8_lossy(&new.stderr);
        assert_eq!(new.status.code(), old.status.code(), "{program}:\n{text}");
        assert_eq!(new.stdout, old.stdout, "{program}:\n{text}");
        assert!(!new.stdout.is_empty(), "{program}: no output");
    }
}
