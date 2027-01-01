//! Runs every suite in the repository's `tests/` directory with the `rain`
//! binary built from this crate. Filter with `RAIN_TEST_FILTER=substring`.
//!
//! `rain run` and `rain test` build the dev flavor (`--fast`); run-pass
//! tests also run as release builds (`rain run --release`), once plainly
//! and once under AddressSanitizer with leak checks, and dev-vs-release and
//! test-modes compare the two. Native objects are cached in the target
//! directory, so only the first run compiles everything.

use std::path::Path;

fn config(sanitize: bool) -> compiletest::Config {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut config = compiletest::Config::new(env!("CARGO_BIN_EXE_rain"), root);
    config.filter = std::env::var("RAIN_TEST_FILTER").ok();
    config.release = true;
    config.sanitize = sanitize;
    let cache = Path::new(env!("CARGO_TARGET_TMPDIR")).join("rain-cache");
    config.env.push((
        "RAIN_CACHE_DIR".into(),
        cache.to_string_lossy().into_owned(),
    ));
    config
}

/// What the tests' cache may hold before a run (it had grown to 4.5 GB):
/// what older builds of the compiler left goes first, and nothing used in
/// the last two hours (docs/cache.md, "Rules").
const CACHE_LIMIT: &str = "2G";

/// Trims the tests' cache, once for a run of this file.
fn trim_cache(config: &compiletest::Config) {
    static TRIMMED: std::sync::Once = std::sync::Once::new();
    TRIMMED.call_once(|| {
        let out = std::process::Command::new(&config.rain)
            .args(["cache", "trim", "--max-size", CACHE_LIMIT])
            .envs(config.env.iter().map(|(k, v)| (k, v)))
            .output()
            .expect("rain cache trim");
        assert!(
            out.status.success(),
            "rain cache trim: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    });
}

fn check(config: &compiletest::Config) {
    trim_cache(config);
    // The standard library compiled first (`rain setup`), so no test's
    // first build waits for it under its time limit.
    let mut setup = std::process::Command::new(&config.rain);
    setup
        .arg("setup")
        .envs(config.env.iter().map(|(k, v)| (k, v)));
    if config.sanitize {
        setup.args(["--sanitize", "address"]);
    }
    let out = setup.output().expect("rain setup");
    assert!(
        out.status.success(),
        "rain setup: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = compiletest::run(config);
    print!("{}", report.human());
    assert_eq!(
        report.failed(),
        0,
        "{} suite test(s) failed",
        report.failed()
    );
}

#[test]
fn suites() {
    check(&config(false));
}

/// The run-pass programs as Windows ones, where `RAIN_WINDOWS_RUNNER` says
/// how to run those (docs/native.md); skipped elsewhere.
fn on_windows(target: &str) {
    if std::env::var_os("RAIN_WINDOWS_RUNNER").is_none() {
        eprintln!("skipped: needs llvm-mingw and RAIN_WINDOWS_RUNNER (docs/native.md)");
        return;
    }
    let mut c = config(false);
    c.suites = vec![compiletest::Suite::RunPass];
    c.target = Some(target.into());
    // Beside the other suites, and with a slow start under Wine.
    c.jobs = (c.jobs / 4).max(1);
    c.timeout *= 3;
    let report = compiletest::run(&c);
    print!("{}", report.human());
    assert_eq!(report.failed(), 0);
    // Not everything skipped.
    let ran = report.passed() - report.skipped();
    assert!(c.filter.is_some() || ran >= 200, "only {ran} ran");
}

#[test]
fn suites_windows_x86_64() {
    on_windows("x86_64-pc-windows-gnu");
}

#[test]
fn suites_windows_aarch64() {
    on_windows("aarch64-pc-windows-gnu");
}

/// Native runs under AddressSanitizer: memory errors and leaks fail.
#[test]
fn suites_asan() {
    let mut c = config(true);
    c.suites = vec![
        compiletest::Suite::RunPass,
        compiletest::Suite::DevVsRelease,
        compiletest::Suite::TestModes,
    ];
    check(&c);
}
