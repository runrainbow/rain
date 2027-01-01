//! Runs compiletest against a fake `rain` (a shell script) over the fixtures
//! in `tests/fixtures`. Fixtures named `pass_*` must pass and `fail_*` must
//! fail. The fake compiler reads directives from the test file itself:
//!
//! - `#> text` prints `text` in both modes; `#dev> text` / `#rel> text` in one
//! - `#exit N` exits with N; `#sleep N` sleeps N seconds first
//! - `#! CODE LINE` makes `check` report a diagnostic

use compiletest::{Config, Suite, run};
use std::path::Path;

const FAKE_RAIN: &str = r#"#!/bin/sh
cmd=$1; shift
mode=dev
if [ "$1" = "--release" ]; then mode=rel; shift; fi
if [ "$1" = "--format=json" ]; then shift; fi
f=$1
s=$(sed -n 's/^#sleep //p' "$f"); if [ -n "$s" ]; then sleep "$s"; fi
case $cmd in
  run|test) sed -n -e 's/^#> //p' -e "s/^#$mode> //p" "$f" ;;
  check)
    printf '{"version":1,"diagnostics":['
    sed -n 's/^#! //p' "$f" | {
      sep=''
      while read -r c l; do
        printf '%s{"code":"%s","severity":"error","message":"m","span":{"file":"%s","line":%s}}' "$sep" "$c" "$f" "$l"
        sep=','
      done
    }
    printf ']}\n' ;;
esac
code=$(sed -n 's/^#exit //p' "$f")
exit "${code:-0}"
"#;

#[test]
fn fixtures() {
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let fake = tmp.join("fake-rain.sh");
    std::fs::write(&fake, FAKE_RAIN).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let report = run(&Config::new(&fake, &root));
    println!("{}", report.human());

    let paths: Vec<&str> = report.tests.iter().map(|t| t.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "run-pass/fail_exit_code.rn",
            "run-pass/fail_output.rn",
            "run-pass/fail_timeout.rn",
            "run-pass/nested/pass_nested.rn",
            "run-pass/pass_exit_code.rn",
            "run-pass/pass_output.rn",
            "compile-fail/fail_exit_zero.rn",
            "compile-fail/fail_missing.rn",
            "compile-fail/fail_no_annotations.rn",
            "compile-fail/fail_unexpected.rn",
            "compile-fail/pass_annotations.rn",
            "dev-vs-release/fail_differ.rn",
            "dev-vs-release/fail_expected.rn",
            "dev-vs-release/pass_same.rn",
            "test-modes/fail_differ.rn",
            "test-modes/pass_same.rn",
        ],
        "discovery order"
    );
    for t in &report.tests {
        let name = Path::new(&t.path).file_name().unwrap().to_str().unwrap();
        assert_eq!(
            t.passed,
            name.starts_with("pass_"),
            "{}: passed={} message:\n{}",
            t.path,
            t.passed,
            t.message
        );
    }

    let message = |path: &str| {
        &report
            .tests
            .iter()
            .find(|t| t.path == path)
            .unwrap()
            .message
    };
    assert!(message("run-pass/fail_timeout.rn").contains("timed out after 1s"));
    assert!(message("run-pass/fail_output.rn").contains("stdout differs at line 1"));
    assert!(
        message("compile-fail/fail_missing.rn")
            .contains("expected error[E0001] at compile-fail/fail_missing.rn:2, not reported")
    );
    assert!(
        message("compile-fail/fail_unexpected.rn")
            .contains("unexpected error[E0003] at compile-fail/fail_unexpected.rn:1")
    );
    assert!(
        message("compile-fail/fail_no_annotations.rn").contains("no `# error[CODE]` annotations")
    );
    assert!(
        message("compile-fail/fail_exit_zero.rn").contains("expected exit code 1, got exit code 0")
    );
    assert!(message("dev-vs-release/fail_differ.rn").contains("stdout (dev vs release) differs"));
    assert!(message("dev-vs-release/fail_expected.rn").contains("dev: stdout differs"));
    assert!(message("test-modes/fail_differ.rn").contains("stdout (dev vs release) differs"));

    let json: serde_json::Value = serde_json::from_str(&report.json()).unwrap();
    assert_eq!(json["version"], 1);
    assert_eq!(json["tests"][0]["suite"], "run-pass");
    assert_eq!(report.passed(), 6);
    assert_eq!(Suite::ALL.len(), 7);
}

#[test]
fn filter_and_release() {
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let fake = tmp.join("fake-rain-2.sh");
    std::fs::write(&fake, FAKE_RAIN).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let mut config = Config::new(&fake, &root);
    config.filter = Some("pass_output".into());
    config.release = true;
    let report = run(&config);
    assert_eq!(report.tests.len(), 1);
    assert!(report.tests[0].passed, "{}", report.tests[0].message);
}
