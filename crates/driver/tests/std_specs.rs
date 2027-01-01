//! The standard library's translated specs (SPEC §14, decided for M11):
//! every `.rn` file in a `test/` folder under `std/` runs with `rain test`
//! and must pass. Files there use only the public API, like a program
//! (`require "json"` for a standard drop).

use std::path::{Path, PathBuf};
use std::process::Command;

fn spec_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let in_test = p.components().any(|c| c.as_os_str() == "test");
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "corpus") {
                continue;
            }
            spec_files(&p, out);
        } else if in_test && p.extension().is_some_and(|e| e == "rn") {
            out.push(p);
        }
    }
}

/// Runs `rain test` with `args` for each of `runs` (extra arguments) in
/// `dir`, a few at a time; the failures, with their output.
fn run_all(dir: &Path, args: &[&str], runs: Vec<Vec<String>>) -> Vec<String> {
    let runs = std::sync::Mutex::new(runs.into_iter());
    let failures = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let Some(extra) = runs.lock().unwrap().next() else {
                        break;
                    };
                    let out = Command::new(rain_bin())
                        .arg("test")
                        .args(args)
                        .args(&extra)
                        .current_dir(dir)
                        .output()
                        .unwrap();
                    if !out.status.success() {
                        failures.lock().unwrap().push(format!(
                            "{}:\n{}{}",
                            extra.join(" "),
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        ));
                    }
                }
            });
        }
    });
    let mut f = failures.into_inner().unwrap();
    f.sort();
    f
}

fn std_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std")
}

fn spec_runs() -> Vec<Vec<String>> {
    let mut files = Vec::new();
    spec_files(&std_dir(), &mut files);
    files
        .iter()
        .map(|f| vec![f.display().to_string()])
        .collect()
}

fn doc_runs() -> Vec<Vec<String>> {
    STD_PARTS
        .iter()
        .map(|n| vec!["--std-docs".to_string(), n.to_string()])
        .collect()
}

#[test]
fn std_specs_pass() {
    let failures = run_all(&std_dir(), &[], spec_runs());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every doc example in the standard library runs as a test (`rain test
/// --std-docs NAME`): the prelude and each standard drop.
#[test]
fn std_doc_examples_pass() {
    let failures = run_all(&std_dir(), &[], doc_runs());
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The same specs and doc examples pass as release builds;
/// the two tests above run dev builds.
#[test]
fn std_specs_and_doc_examples_pass_natively() {
    let mut runs = spec_runs();
    runs.extend(doc_runs());
    let failures = run_all(&std_dir(), &["--release"], runs);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The prelude and the standard drops (`STD_DROPS` in core.rs) whose doc
/// examples run.
const STD_PARTS: &[&str] = &[
    "core",
    "big_decimal",
    "big_int",
    "big_rational",
    "bit_array",
    "compress",
    "crypto",
    "csv",
    "digest",
    "file_utils",
    "http",
    "json",
    "levenshtein",
    "log",
    "mysql",
    "oauth2",
    "option_parser",
    "postgres",
    "string_scanner",
    "tls",
    "uri",
    "uuid",
    "yaml",
    "zstd",
];

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}
