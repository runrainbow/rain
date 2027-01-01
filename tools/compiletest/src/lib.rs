//! Runs the Rain test suites in `tests/`. The file format is in
//! `docs/testing.md`:
//!
//! - `syntax/NAME.rn`: must parse and already be in `rain fmt` style.
//! - `fmt/NAME.rn`: `rain fmt` must turn it into `NAME.expected`, which must
//!   itself be formatted.
//! - `check-pass/NAME.rn`: `rain check` must succeed with no diagnostics.
//! - `run-pass/NAME.rn`: `rain run` (a native dev build) must exit 0 (or
//!   the `# exit-code:` directive) and print `NAME.stdout` (empty if
//!   absent); `NAME.stderr`, if present, must match too. With
//!   [`Config::release`], `rain run --release` must too.
//! - `compile-fail/NAME.rn`: `rain check --format=json` must exit 1 and report
//!   exactly the `# error[CODE]` / `# warning[CODE]` annotations, by file,
//!   code and line. Diagnostics in helper files are matched against
//!   annotations in those files. `NAME.stderr`, if present, must match the
//!   human output of `rain check` too.
//! - `dev-vs-release/NAME.rn`: `rain run` (the dev flavor) and `rain run
//!   --release` must agree on stdout, stderr and exit code, and match
//!   `NAME.stdout` if present.
//! - `test-modes/NAME.rn`: `rain test` (the dev flavor) and `rain test
//!   --release` must agree on stdout, stderr and exit code, and match
//!   `NAME.stdout` if present.
//!
//! Directories named `auxiliary` hold helper files for other tests and are
//! not tests themselves.

use serde::Serialize;
use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// A test suite: one directory under `tests/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Suite {
    /// Files that must parse and already be formatted.
    Syntax,
    /// Formatter input and expected output.
    Fmt,
    /// Programs that must check with no diagnostics.
    CheckPass,
    /// Programs that run and print expected output.
    RunPass,
    /// Programs that must fail to compile with expected diagnostics.
    CompileFail,
    /// Programs whose output must match between dev and release builds.
    DevVsRelease,
    /// Test files whose `rain test` output must match in both modes.
    TestModes,
}

impl Suite {
    /// Every suite, in run order.
    pub const ALL: [Suite; 7] = [
        Suite::Syntax,
        Suite::Fmt,
        Suite::CheckPass,
        Suite::RunPass,
        Suite::CompileFail,
        Suite::DevVsRelease,
        Suite::TestModes,
    ];

    /// Directory name under the tests root.
    pub fn dir(self) -> &'static str {
        match self {
            Suite::Syntax => "syntax",
            Suite::Fmt => "fmt",
            Suite::CheckPass => "check-pass",
            Suite::RunPass => "run-pass",
            Suite::CompileFail => "compile-fail",
            Suite::DevVsRelease => "dev-vs-release",
            Suite::TestModes => "test-modes",
        }
    }
}

/// How to run the suites.
#[derive(Clone, Debug)]
pub struct Config {
    /// The `rain` binary.
    pub rain: PathBuf,
    /// The tests root, containing one directory per suite. Tests run with
    /// this as the working directory, so paths in output are relative to it.
    pub root: PathBuf,
    /// Run only tests whose path contains this string.
    pub filter: Option<String>,
    /// Also run every run-pass test with `--release` and compare (from M5).
    pub release: bool,
    /// Build release runs with AddressSanitizer and fail on leaks
    /// (LeakSanitizer and the runtime's own count).
    pub sanitize: bool,
    /// Run run-pass tests as programs for this target (`--target`), such as
    /// `x86_64-pc-windows-gnu`, through its runner. A program the target
    /// can't run (E0910), or that `windows-skip.txt` in the root lists, is
    /// skipped: [`TestResult::skipped`].
    pub target: Option<String>,
    /// Extra environment variables for every `rain` command.
    pub env: Vec<(String, String)>,
    /// Only these suites; empty for all.
    pub suites: Vec<Suite>,
    /// Default per-command timeout; a `# timeout: SECONDS` directive overrides it.
    /// Under `sanitize` both are [`SANITIZE_SLOWDOWN`] times longer.
    pub timeout: Duration,
    /// Parallel jobs.
    pub jobs: usize,
}

impl Config {
    /// Defaults: no filter, dev builds only, 20 s timeout, one job per CPU.
    pub fn new(rain: impl Into<PathBuf>, root: impl Into<PathBuf>) -> Config {
        Config {
            rain: rain.into(),
            root: root.into(),
            filter: None,
            release: false,
            sanitize: false,
            target: None,
            env: Vec::new(),
            suites: Vec::new(),
            timeout: Duration::from_secs(20),
            jobs: std::thread::available_parallelism().map_or(4, |n| n.get()),
        }
    }
}

/// One test file.
#[derive(Clone, Debug)]
pub struct TestCase {
    /// Which suite it is in.
    pub suite: Suite,
    /// Path relative to the tests root, with `/` separators.
    pub path: String,
}

/// Outcome of one test.
#[derive(Clone, Debug, Serialize)]
pub struct TestResult {
    /// Suite.
    pub suite: Suite,
    /// Path relative to the tests root.
    pub path: String,
    /// `true` if the test passed, or was skipped.
    pub passed: bool,
    /// The program uses what [`Config::target`] hasn't got.
    pub skipped: bool,
    /// Why it failed; empty when it passed.
    pub message: String,
    /// Wall time in milliseconds. Not shown in human output, so that output
    /// stays deterministic.
    pub millis: u64,
}

/// Results of a run, sorted by suite and path.
#[derive(Debug, Serialize)]
pub struct Report {
    /// Format version.
    pub version: u32,
    /// Every test that ran.
    pub tests: Vec<TestResult>,
}

impl Report {
    /// Number of passing tests.
    pub fn passed(&self) -> usize {
        self.tests.iter().filter(|t| t.passed).count()
    }

    /// Number of passing tests that were skipped.
    pub fn skipped(&self) -> usize {
        self.tests.iter().filter(|t| t.skipped).count()
    }

    /// Number of failing tests.
    pub fn failed(&self) -> usize {
        self.tests.len() - self.passed()
    }

    /// Human-readable report: one line per test, failure details, a summary.
    pub fn human(&self) -> String {
        let mut out = String::new();
        for t in &self.tests {
            let status = match (t.passed, t.skipped) {
                (true, true) => "skipped",
                (true, false) => "ok",
                (false, _) => "FAILED",
            };
            let _ = writeln!(out, "test {} ... {status}", t.path);
        }
        for t in self.tests.iter().filter(|t| !t.passed) {
            let _ = writeln!(out, "\n---- {} ----\n{}", t.path, t.message.trim_end());
        }
        let _ = writeln!(
            out,
            "\n{} passed; {} failed;{} {} total",
            self.passed() - self.skipped(),
            self.failed(),
            match self.skipped() {
                0 => String::new(),
                n => format!(" {n} skipped;"),
            },
            self.tests.len()
        );
        out
    }

    /// The report as one line of JSON.
    pub fn json(&self) -> String {
        serde_json::to_string(self).expect("report serializes")
    }
}

/// Finds every `.rn` test under `root`, sorted. Missing suite directories are
/// treated as empty.
pub fn discover(root: &Path) -> Vec<TestCase> {
    let mut cases = Vec::new();
    for suite in Suite::ALL {
        let mut files = Vec::new();
        collect(&root.join(suite.dir()), &mut files);
        files.sort();
        for f in files {
            let rel = f.strip_prefix(root).expect("under root");
            let path = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            cases.push(TestCase { suite, path });
        }
    }
    cases
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "auxiliary") {
                collect(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rn") {
            out.push(path);
        }
    }
}

/// Discovers and runs every test matching the config.
pub fn run(config: &Config) -> Report {
    let cases: Vec<TestCase> = discover(&config.root)
        .into_iter()
        .filter(|c| {
            config
                .filter
                .as_ref()
                .is_none_or(|f| c.path.contains(f.as_str()))
                && (config.suites.is_empty() || config.suites.contains(&c.suite))
        })
        .collect();
    let next = AtomicUsize::new(0);
    let results = Mutex::new(Vec::with_capacity(cases.len()));
    std::thread::scope(|s| {
        for _ in 0..config.jobs.max(1).min(cases.len().max(1)) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(case) = cases.get(i) else { break };
                    let result = run_case(config, case);
                    results
                        .lock()
                        .expect("no panics while locked")
                        .push((i, result));
                }
            });
        }
    });
    let mut results = results.into_inner().expect("threads joined");
    results.sort_by_key(|(i, _)| *i);
    Report {
        version: 1,
        tests: results.into_iter().map(|(_, r)| r).collect(),
    }
}

/// Why a test didn't pass.
enum Failure {
    /// The target can't run it ([`TestResult::skipped`]).
    Skipped,
    /// It failed, for this reason.
    Failed(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::Failed(why)
    }
}

/// How many times longer a test may take under `--sanitize`.
pub const SANITIZE_SLOWDOWN: u32 = 3;

/// Runs one test.
pub fn run_case(config: &Config, case: &TestCase) -> TestResult {
    let started = Instant::now();
    let outcome = std::fs::read_to_string(config.root.join(&case.path))
        .map_err(|e| Failure::Failed(format!("can't read test file: {e}")))
        .and_then(|text| {
            let directives = Directives::parse(&text)?;
            let timeout = directives.timeout.unwrap_or(config.timeout);
            // AddressSanitizer builds and runs several times slower; a test
            // near the limit failed at random under load.
            let timeout = if config.sanitize {
                timeout * SANITIZE_SLOWDOWN
            } else {
                timeout
            };
            let runner = Runner {
                config,
                case,
                timeout,
                env: &directives.env,
            };
            let outcome = match case.suite {
                Suite::RunPass if config.target.is_some() => {
                    return runner.run_pass_on_target(&directives);
                }
                Suite::Syntax => runner.syntax(),
                Suite::Fmt => runner.fmt(),
                Suite::CheckPass => runner.check_pass(),
                Suite::RunPass => runner.run_pass(&directives),
                Suite::CompileFail => runner.compile_fail(&text),
                Suite::DevVsRelease => runner.dev_vs_release(&directives),
                Suite::TestModes => runner.test_modes(&directives),
            };
            outcome.map_err(Failure::Failed)
        });
    TestResult {
        suite: case.suite,
        path: case.path.clone(),
        passed: matches!(&outcome, Ok(()) | Err(Failure::Skipped)),
        skipped: matches!(&outcome, Err(Failure::Skipped)),
        message: match outcome {
            Err(Failure::Failed(why)) => why,
            _ => String::new(),
        },
        millis: started.elapsed().as_millis() as u64,
    }
}

/// Settings from the comment block at the top of a test file.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Directives {
    /// `# exit-code: N`: expected exit code for run-pass tests (default 0).
    pub exit_code: Option<i32>,
    /// `# timeout: SECONDS`.
    pub timeout: Option<Duration>,
    /// `# env: NAME=VALUE`: set for every command the test runs (several
    /// lines for several variables).
    pub env: Vec<(String, String)>,
}

impl Directives {
    /// Reads directives from the leading `#` comment lines.
    pub fn parse(text: &str) -> Result<Directives, String> {
        let mut d = Directives::default();
        for line in text.lines() {
            let Some(comment) = line.trim_start().strip_prefix('#') else {
                break;
            };
            let comment = comment.trim();
            if let Some(v) = comment.strip_prefix("exit-code:") {
                d.exit_code = Some(
                    v.trim()
                        .parse()
                        .map_err(|_| format!("bad exit-code directive: `{line}`"))?,
                );
            } else if let Some(v) = comment.strip_prefix("timeout:") {
                let secs: u64 = v
                    .trim()
                    .parse()
                    .map_err(|_| format!("bad timeout directive: `{line}`"))?;
                d.timeout = Some(Duration::from_secs(secs));
            } else if let Some(v) = comment.strip_prefix("env:") {
                let (k, val) = v
                    .trim()
                    .split_once('=')
                    .ok_or_else(|| format!("bad env directive: `{line}`"))?;
                d.env.push((k.to_string(), val.to_string()));
            }
        }
        Ok(d)
    }
}

/// An expected diagnostic from a `# error[CODE]` or `# warning[CODE]` annotation.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Expected {
    /// File, relative to the tests root.
    pub file: String,
    /// 1-based line the diagnostic must start on.
    pub line: u32,
    /// The code, e.g. `E0301`.
    pub code: String,
    /// `error` or `warning`.
    pub severity: String,
}

/// Parses annotations. `# error[E0301]` (optionally followed by `: message`)
/// expects a diagnostic on its own line; each `^` before `error` moves the
/// target one line up, for lines that can't hold a trailing comment:
///
/// ```text
/// x = moved_value     # error[E0301]: use of moved value
/// # ^error[E0301]     (refers to the line above)
/// ```
pub fn parse_annotations(text: &str, file: &str) -> Result<Vec<Expected>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let mut rest = line;
        while let Some(hash) = rest.find('#') {
            let after = &rest[hash + 1..];
            rest = after;
            let body = after.trim_start();
            let ups = body.len() - body.trim_start_matches('^').len();
            let body = &body[ups..];
            let severity = if body.starts_with("error[") {
                "error"
            } else if body.starts_with("warning[") {
                "warning"
            } else {
                continue;
            };
            let inner = &body[severity.len() + 1..];
            let close = inner
                .find(']')
                .ok_or_else(|| format!("line {}: unclosed annotation", i + 1))?;
            let code = &inner[..close];
            let valid = code.len() == 5
                && code.starts_with(['E', 'L', 'R'])
                && code[1..].bytes().all(|b| b.is_ascii_digit());
            if !valid {
                return Err(format!("line {}: bad code `{code}` in annotation", i + 1));
            }
            let target = (i + 1)
                .checked_sub(ups)
                .filter(|&l| l >= 1)
                .ok_or_else(|| format!("line {}: annotation points above the file", i + 1))?;
            out.push(Expected {
                file: file.to_string(),
                line: target as u32,
                code: code.to_string(),
                severity: severity.to_string(),
            });
            // Keep scanning: a line may carry several annotations.
            rest = &inner[close..];
        }
    }
    out.sort();
    Ok(out)
}

/// Reads the diagnostics in `rain check --format=json` output as
/// [`Expected`] values. Diagnostics without a span get line 0.
pub fn parse_reported(json: &str) -> Result<Vec<Expected>, String> {
    let v: serde_json::Value = serde_json::from_str(json.trim())
        .map_err(|e| format!("rain check printed invalid JSON: {e}\n{json}"))?;
    let list = v["diagnostics"]
        .as_array()
        .ok_or_else(|| format!("JSON output has no `diagnostics` list:\n{json}"))?;
    let mut out: Vec<Expected> = list
        .iter()
        .map(|d| Expected {
            file: d["span"]["file"].as_str().unwrap_or("").to_string(),
            line: d["span"]["line"].as_u64().unwrap_or(0) as u32,
            code: d["code"].as_str().unwrap_or("?").to_string(),
            severity: d["severity"].as_str().unwrap_or("error").to_string(),
        })
        .collect();
    out.sort();
    Ok(out)
}

/// Compares expected and reported diagnostics as multisets.
pub fn compare_diagnostics(expected: &[Expected], reported: &[Expected]) -> Result<(), String> {
    let mut missing: Vec<&Expected> = Vec::new();
    let mut extra: Vec<&Expected> = reported.iter().collect();
    for e in expected {
        match extra.iter().position(|r| *r == e) {
            Some(i) => {
                extra.remove(i);
            }
            None => missing.push(e),
        }
    }
    if missing.is_empty() && extra.is_empty() {
        return Ok(());
    }
    let mut msg = String::new();
    for e in missing {
        let _ = writeln!(
            msg,
            "expected {}[{}] at {}:{}, not reported",
            e.severity, e.code, e.file, e.line
        );
    }
    for e in extra {
        let where_ = if e.line == 0 {
            "with no span".to_string()
        } else {
            format!("at {}:{}", e.file, e.line)
        };
        let _ = writeln!(msg, "unexpected {}[{}] {where_}", e.severity, e.code);
    }
    Err(msg)
}

/// Compares two outputs; the error shows the first differing line.
pub fn compare_output(what: &str, expected: &str, actual: &str) -> Result<(), String> {
    let expected = expected.replace("\r\n", "\n");
    let actual = actual.replace("\r\n", "\n");
    if expected == actual {
        return Ok(());
    }
    let e: Vec<&str> = expected.split('\n').collect();
    let a: Vec<&str> = actual.split('\n').collect();
    let first = e
        .iter()
        .zip(&a)
        .position(|(x, y)| x != y)
        .unwrap_or(e.len().min(a.len()));
    Err(format!(
        "{what} differs at line {}:\n  expected: {:?}\n  actual:   {:?}\n--- expected {what}\n{expected}\n--- actual {what}\n{actual}",
        first + 1,
        e.get(first).copied().unwrap_or("<end>"),
        a.get(first).copied().unwrap_or("<end>"),
    ))
}

struct Output {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Output {
    fn describe_exit(&self) -> String {
        match self.code {
            Some(c) => format!("exit code {c}"),
            None => "killed by a signal".to_string(),
        }
    }
}

struct Runner<'a> {
    config: &'a Config,
    case: &'a TestCase,
    timeout: Duration,
    env: &'a [(String, String)],
}

impl Runner<'_> {
    fn sibling(&self, ext: &str) -> Option<String> {
        let path = self
            .config
            .root
            .join(Path::new(&self.case.path).with_extension(ext));
        std::fs::read_to_string(path).ok()
    }

    fn exec(&self, args: &[&str]) -> Result<Output, String> {
        self.exec_path(args, &self.case.path)
    }

    fn exec_path(&self, args: &[&str], path: &str) -> Result<Output, String> {
        let mut cmd = Command::new(&self.config.rain);
        cmd.envs(self.config.env.iter().map(|(k, v)| (k, v)));
        cmd.envs(self.env.iter().map(|(k, v)| (k, v)));
        let mut args: Vec<&str> = args.to_vec();
        if self.config.sanitize && args.contains(&"--release") {
            args.extend(["--sanitize", "address"]);
            cmd.env("ASAN_OPTIONS", "detect_leaks=1")
                .env("RAIN_CHECK_LEAKS", "1");
        }
        let mut child = cmd
            .args(&args)
            .arg(path)
            .current_dir(&self.config.root)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("can't start {}: {e}", self.config.rain.display()))?;
        let mut out_pipe = child.stdout.take().expect("piped");
        let mut err_pipe = child.stderr.take().expect("piped");
        let out_thread = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = out_pipe.read_to_end(&mut s);
            s
        });
        let err_thread = std::thread::spawn(move || {
            let mut s = Vec::new();
            let _ = err_pipe.read_to_end(&mut s);
            s
        });
        let deadline = Instant::now() + self.timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "`rain {}` timed out after {}s",
                        args.join(" "),
                        self.timeout.as_secs()
                    ));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(e) => return Err(format!("waiting for rain failed: {e}")),
            }
        };
        let stdout = out_thread.join().unwrap_or_default();
        let stderr = err_thread.join().unwrap_or_default();
        Ok(Output {
            code: status.code(),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        })
    }

    /// Checks exit code and output. Without a `.stdout` file, stdout must be
    /// empty when `require_stdout` is set and is not checked otherwise.
    fn check_run(
        &self,
        out: &Output,
        directives: &Directives,
        mode: &str,
        require_stdout: bool,
    ) -> Result<(), String> {
        let want = directives.exit_code.unwrap_or(0);
        if out.code != Some(want) {
            return Err(format!(
                "{mode}: expected exit code {want}, got {}\n--- stderr\n{}",
                out.describe_exit(),
                out.stderr
            ));
        }
        let expected = self
            .sibling("stdout")
            .or_else(|| require_stdout.then(String::new));
        if let Some(expected) = expected {
            compare_output("stdout", &expected, &out.stdout).map_err(|e| format!("{mode}: {e}"))?;
        }
        if let Some(expected) = self.sibling("stderr") {
            compare_output("stderr", &expected, &out.stderr).map_err(|e| format!("{mode}: {e}"))?;
        }
        Ok(())
    }

    fn run_pass(&self, directives: &Directives) -> Result<(), String> {
        let dev = self.exec(&["run"])?;
        self.check_run(&dev, directives, "dev", true)?;
        if self.config.release {
            let release = self.exec(&["run", "--release"])?;
            self.check_run(&release, directives, "release", true)?;
        }
        Ok(())
    }

    /// `rain run --release --target T`, skipped when every error is E0910.
    fn run_pass_on_target(&self, directives: &Directives) -> Result<(), Failure> {
        let target = self.config.target.as_deref().unwrap_or_default();
        if target.contains("-windows-") {
            let list = self.config.root.join("windows-skip.txt");
            let list = std::fs::read_to_string(list).unwrap_or_default();
            let mut paths = list.lines().filter_map(|l| l.split('#').next());
            if paths.any(|p| p.trim() == self.case.path) {
                return Err(Failure::Skipped);
            }
        }
        let out = self.exec(&["run", "--release", "--target", target])?;
        let mut errors = out.stderr.lines().filter(|l| l.starts_with("error[E"));
        if out.code == Some(1)
            && errors.next().is_some_and(|l| l.starts_with("error[E0910]"))
            && errors.all(|l| l.starts_with("error[E0910]"))
        {
            return Err(Failure::Skipped);
        }
        Ok(self.check_run(&out, directives, target, true)?)
    }

    fn syntax(&self) -> Result<(), String> {
        let out = self.exec(&["fmt", "--check"])?;
        if out.code != Some(0) {
            return Err(format!(
                "`rain fmt --check` failed ({}); the file must parse and already be formatted\n{}",
                out.describe_exit(),
                out.stderr
            ));
        }
        Ok(())
    }

    fn check_pass(&self) -> Result<(), String> {
        let out = self.exec(&["check", "--format=json"])?;
        let reported = parse_reported(&out.stdout)?;
        if out.code != Some(0) || !reported.is_empty() {
            let list: Vec<String> = reported
                .iter()
                .map(|r| format!("{}[{}] at {}:{}", r.severity, r.code, r.file, r.line))
                .collect();
            return Err(format!(
                "expected no diagnostics ({}):\n{}",
                out.describe_exit(),
                list.join("\n")
            ));
        }
        Ok(())
    }

    fn fmt(&self) -> Result<(), String> {
        let Some(expected) = self.sibling("expected") else {
            return Err(
                "fmt test needs a NAME.expected file with the formatted output".to_string(),
            );
        };
        let out = self.exec(&["fmt", "--stdout"])?;
        if out.code != Some(0) {
            return Err(format!(
                "`rain fmt --stdout` failed ({})\n{}",
                out.describe_exit(),
                out.stderr
            ));
        }
        compare_output("formatted output", &expected, &out.stdout)?;
        // The expected output must itself be stable.
        let expected_path = Path::new(&self.case.path).with_extension("expected");
        let again = self.exec_path(&["fmt", "--stdout"], &expected_path.to_string_lossy())?;
        compare_output(
            "formatting the .expected file again",
            &expected,
            &again.stdout,
        )
    }

    fn compile_fail(&self, text: &str) -> Result<(), String> {
        let mut expected = parse_annotations(text, &self.case.path)?;
        let out = self.exec(&["check", "--format=json"])?;
        let reported = parse_reported(&out.stdout).ok();
        let mut others: Vec<&str> = reported
            .iter()
            .flatten()
            .map(|r| r.file.as_str())
            .filter(|f| !f.is_empty() && *f != self.case.path)
            .collect();
        others.sort();
        others.dedup();
        for f in others {
            if let Ok(t) = std::fs::read_to_string(self.config.root.join(f)) {
                expected.extend(parse_annotations(&t, f)?);
            }
        }
        // Only warnings expected (lints, also in a helper file such as a
        // template): checking still succeeds.
        let want = i32::from(expected.is_empty() || expected.iter().any(|e| e.severity == "error"));
        if out.code != Some(want) {
            return Err(format!(
                "expected exit code {want}, got {}\n--- stdout\n{}--- stderr\n{}",
                out.describe_exit(),
                out.stdout,
                out.stderr
            ));
        }
        let reported = parse_reported(&out.stdout)?;
        expected.sort();
        if expected.is_empty() {
            return Err("compile-fail test has no `# error[CODE]` annotations".to_string());
        }
        compare_diagnostics(&expected, &reported)?;
        // `NAME.stderr`, if present: the messages' full text as people
        // read it (human output of `rain check`).
        if let Some(golden) = self.sibling("stderr") {
            let human = self.exec(&["check"])?;
            compare_output("stderr (rain check)", &golden, &human.stderr)?;
        }
        Ok(())
    }

    fn test_modes(&self, directives: &Directives) -> Result<(), String> {
        let dev = self.exec(&["test"])?;
        let release = self.exec(&["test", "--release"])?;
        if dev.code != release.code {
            return Err(format!(
                "dev exited with {}, release with {}\n--- dev stdout\n{}--- release stdout\n{}--- release stderr\n{}",
                dev.describe_exit(),
                release.describe_exit(),
                dev.stdout,
                release.stdout,
                release.stderr
            ));
        }
        compare_output("stdout (dev vs release)", &dev.stdout, &release.stdout)?;
        compare_output("stderr (dev vs release)", &dev.stderr, &release.stderr)?;
        self.check_run(&dev, directives, "dev", false)
    }

    fn dev_vs_release(&self, directives: &Directives) -> Result<(), String> {
        let dev = self.exec(&["run"])?;
        let release = self.exec(&["run", "--release"])?;
        if dev.code != release.code {
            return Err(format!(
                "dev exited with {}, release with {}",
                dev.describe_exit(),
                release.describe_exit()
            ));
        }
        compare_output("stdout (dev vs release)", &dev.stdout, &release.stdout)?;
        compare_output("stderr (dev vs release)", &dev.stderr, &release.stderr)?;
        self.check_run(&dev, directives, "dev", false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exp(line: u32, code: &str) -> Expected {
        Expected {
            file: "t.rn".to_string(),
            line,
            code: code.to_string(),
            severity: "error".to_string(),
        }
    }

    #[test]
    fn annotations() {
        let text = "a = 1\nb = a   # error[E0301]: use of moved value\n# ^error[E0302]\nc # x # warning[L0001]\n\n# ^^error[E0303]\ns = \"#{x}\"\n";
        let got = parse_annotations(text, "t.rn").unwrap();
        assert_eq!(
            got,
            vec![
                exp(2, "E0301"),
                exp(2, "E0302"),
                exp(4, "E0303"),
                Expected {
                    file: "t.rn".into(),
                    line: 4,
                    code: "L0001".into(),
                    severity: "warning".into()
                },
            ]
        );
    }

    #[test]
    fn several_annotations_on_one_line() {
        let got = parse_annotations("f(a: 1, b: 2) # error[E0101] # error[E0101]", "t.rn").unwrap();
        assert_eq!(got, vec![exp(1, "E0101"), exp(1, "E0101")]);
    }

    #[test]
    fn bad_annotations() {
        assert!(parse_annotations("x # error[E301]", "t.rn").is_err());
        assert!(parse_annotations("x # error[E0301", "t.rn").is_err());
        assert!(parse_annotations("# ^error[E0301]", "t.rn").is_err());
    }

    #[test]
    fn diagnostics_compare_as_multisets() {
        let e = vec![exp(2, "E0301"), exp(2, "E0301")];
        assert!(compare_diagnostics(&e, &[exp(2, "E0301"), exp(2, "E0301")]).is_ok());
        let err = compare_diagnostics(&e, &[exp(2, "E0301"), exp(3, "E0301")]).unwrap_err();
        assert!(
            err.contains("expected error[E0301] at t.rn:2, not reported"),
            "{err}"
        );
        assert!(err.contains("unexpected error[E0301] at t.rn:3"), "{err}");
    }

    #[test]
    fn reported_json() {
        let json = r#"{"version":1,"diagnostics":[{"code":"E0803","severity":"error","span":{"file":"t.rn","line":4}},{"code":"E0001","severity":"error","span":null}]}"#;
        let mut no_span = exp(0, "E0001");
        no_span.file = String::new();
        assert_eq!(
            parse_reported(json).unwrap(),
            vec![no_span, exp(4, "E0803")]
        );
        assert!(parse_reported("not json").is_err());
    }

    #[test]
    fn directives() {
        let d = Directives::parse(
            "# A test.\n# exit-code: 101\n# timeout: 3\n# env: RAIN_THREADS=1\nputs 1\n# exit-code: 7\n",
        )
        .unwrap();
        assert_eq!(d.exit_code, Some(101));
        assert_eq!(d.timeout, Some(Duration::from_secs(3)));
        assert_eq!(d.env, vec![("RAIN_THREADS".to_string(), "1".to_string())]);
        assert!(Directives::parse("# exit-code: x\n").is_err());
    }

    #[test]
    fn output_diff() {
        assert!(compare_output("stdout", "a\nb\n", "a\r\nb\r\n").is_ok());
        let err = compare_output("stdout", "a\nb\n", "a\nc\n").unwrap_err();
        assert!(err.starts_with("stdout differs at line 2"), "{err}");
    }
}
