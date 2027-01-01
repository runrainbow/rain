//! `rain audit --panics` (SPEC §16, 2026-11-06): golden output for the
//! programs in tests/fixtures/audit_panics, as text and JSON. Regenerate
//! the expected files with `RAIN_BLESS=1 cargo test -p rain_driver --test
//! audit_panics` and read the difference.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audit_panics")
}

fn audit(file: &str, json: bool) -> String {
    let mut args = vec!["audit", "--panics", file];
    if json {
        args.push("--format=json");
    }
    let out = Command::new(rain_bin())
        .args(&args)
        .current_dir(fixtures())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Compares `rain audit --panics FILE` (text and JSON) with FILE's
/// `.txt` and `.json` beside it.
fn golden(name: &str) -> (String, Value) {
    let text = audit(&format!("{name}.rn"), false);
    let json = audit(&format!("{name}.rn"), true);
    let v: Value = serde_json::from_str(&json).unwrap();
    let pretty = serde_json::to_string_pretty(&v).unwrap() + "\n";
    for (ext, have) in [("txt", &text), ("json", &pretty)] {
        let path = fixtures().join(format!("{name}.{ext}"));
        if std::env::var_os("RAIN_BLESS").is_some() {
            std::fs::write(&path, have).unwrap();
        } else {
            let want = std::fs::read_to_string(&path).unwrap_or_default();
            assert_eq!(
                *have,
                want,
                "{} differs; RAIN_BLESS=1 rewrites it",
                path.display()
            );
        }
    }
    // The same output every time.
    assert_eq!(audit(&format!("{name}.rn"), false), text);
    (text, v)
}

/// The places a root lists, as `line:col`.
fn places(root: &Value) -> Vec<String> {
    root["panics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| format!("{}:{}", e["line"], e["col"]))
        .collect()
}

/// A server whose handlers reach each kind of panic, directly and through
/// calls; a check the compiler proves can't fail; the standard library's
/// own checks behind the call the program wrote.
#[test]
fn server_handlers() {
    let (text, v) = golden("server");
    let roots = v["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 3, "{text}");
    assert_eq!(roots[0]["kind"], "handler");
    assert_eq!(roots[0]["name"], "Shop.page");
    assert_eq!(roots[1]["name"], Value::Null);
    assert_eq!(roots[2]["kind"], "main");
    let page = &roots[0];
    let codes: std::collections::BTreeSet<&str> = page["panics"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|e| e["codes"].as_array().unwrap().iter())
        .filter_map(Value::as_str)
        .collect();
    for c in [
        "R0101", "R0103", "R0104", "R0106", "R0107", "R0108", "R0112",
    ] {
        assert!(codes.contains(c), "no {c} in\n{text}");
    }
    // Through a call: the offset's overflow, with the chain to it.
    let offset = page["panics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["line"] == 9)
        .expect("Shop.offset's overflow");
    let chain: Vec<&str> = offset["chain"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["function"].as_str().unwrap())
        .collect();
    assert_eq!(chain, ["Shop.page", "Shop.offset"]);
    // The loop's index and `i += 1` are proven: not listed, but counted.
    let at = places(page);
    assert!(!at.contains(&"24:14".to_string()), "{text}");
    assert!(!at.contains(&"25:7".to_string()), "{text}");
    assert!(page["left_out"].as_u64().unwrap() >= 2, "{text}");
    assert!(text.contains("left out: the compiler proves"), "{text}");
    // The standard library's checks are behind the call the program wrote:
    // every place is in the program's own file.
    for r in roots {
        for e in r["panics"].as_array().unwrap() {
            assert_eq!(e["file"], "server.rn", "{text}");
        }
    }
    assert!(
        text.contains("`Int64#succ` (standard library) can panic inside: integer overflow (R0101)"),
        "{text}"
    );
    // In order: by line, then column.
    let lines: Vec<(u64, u64)> = page["panics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["line"].as_u64().unwrap(), e["col"].as_u64().unwrap()))
        .collect();
    let mut sorted = lines.clone();
    sorted.sort();
    assert_eq!(lines, sorted);
}

/// With no handlers, the report is from `main`.
#[test]
fn plain_program_from_main() {
    let (text, v) = golden("plain");
    let roots = v["roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1, "{text}");
    assert_eq!(roots[0]["kind"], "main");
    assert!(text.starts_with("main: 2 places can panic"), "{text}");
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}
