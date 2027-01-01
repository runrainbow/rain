//! M1 "done when": every test file parses and round-trips through the
//! formatter. Files that are meant to have syntax errors (compile-fail tests
//! for E01xx) are skipped; everything else must parse, format (which checks
//! the tree is unchanged), and format again to the same text.

use rain_diagnostics::FileId;
use rain_syntax::fmt::format_source;
use rain_syntax::parse;
use std::path::{Path, PathBuf};

fn rn_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rn_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rn") {
            out.push(p);
        }
    }
}

#[test]
fn every_test_file_round_trips() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut files = Vec::new();
    rn_files(&root, &mut files);
    files.sort();
    assert!(files.len() >= 20, "found only {} test files", files.len());
    let mut checked = 0;
    let mut failures = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(path).unwrap();
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        let parsed = parse(FileId(0), &text);
        if !parsed.complete {
            // A syntax error (E01xx), or the parser's own report of
            // something it can't read on (`StaticArray(T, N + 1)`, E0513),
            // annotated in a compile-fail test.
            let code = parsed.errors[0].code.id;
            let expected_syntax_error = rel.starts_with("compile-fail/")
                && (text.contains("# error[E01") || text.contains(&format!("# error[{code}]")));
            if !expected_syntax_error {
                failures.push(format!(
                    "{rel}: unexpected syntax error: {}",
                    parsed.errors[0].message
                ));
            }
            continue;
        }
        match format_source(FileId(0), &text) {
            Ok(once) => match format_source(FileId(0), &once) {
                Ok(twice) if twice == once => checked += 1,
                Ok(_) => failures.push(format!("{rel}: formatting is not idempotent")),
                Err(e) => failures.push(format!("{rel}: formatted output fails to format: {e}")),
            },
            Err(e) => failures.push(format!("{rel}: {e}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    assert!(checked >= 15, "round-tripped only {checked} files");
}
