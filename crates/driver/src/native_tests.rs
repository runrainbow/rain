//! Running tests natively (`rain test`, and `--release`).
//!
//! The test binary (built by [`crate::native::build_with_tests`]) runs as a
//! test server: each case is a line on its stdin, and the server forks a
//! child that runs that one test from a clean start (as the interpreter ran
//! each case fresh until 2026-11-01). This module drives it: it sends a
//! case, collects what the child printed, and turns its exit into a result,
//! rendering a panic's raw report from the source (a dev build's sites
//! count from their functions' starts). Seeds, case generation, shrinking
//! and fuzzing stay in [`crate::property`], so dev and release builds see
//! the same cases.

use rain_diagnostics::codes::R0113;
use rain_diagnostics::{SourceMap, Span};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

const END: &[u8] = b"\x1erain-case-end";
const OK: &[u8] = b"\x1erain-batch-ok";
/// A real path a test read through its in-memory files (runtime/rain_rt.c,
/// "the files a test sees").
const FILE: &str = "\u{1e}rain-file ";
/// The exit status of a panicking native program.
const PANIC_EXIT: i32 = 101;

/// A running test server.
pub struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: Receiver<Vec<u8>>,
    /// The test a worker child is running, if one is.
    worker: Option<usize>,
    /// Each function's span by symbol, for a dev build's panic sites,
    /// which count from their function's start (docs/dev.md, "Panic
    /// positions").
    spans: BTreeMap<String, Span>,
    /// What cases printed to stderr, other than panic reports, since
    /// [`Server::take_stderr`] last took it.
    passed_on: String,
    /// The real paths cases read through their in-memory files since
    /// [`Server::take_files`] last took them (`KIND PATH` each).
    files: std::collections::BTreeSet<String>,
}

/// What the test binary needs to know of the world its tests see
/// (runtime/rain_rt.c, "the files a test sees").
#[derive(Clone, Default)]
pub struct World {
    /// The drop's folder, whose real files a test can read: its canonical
    /// path first, then other spellings of it.
    pub roots: Vec<String>,
    /// The places (indexes) of the tests that have the real files from
    /// their start.
    pub real_files: Vec<usize>,
}

/// What one case did.
pub struct Case {
    /// What it printed to stdout.
    pub output: String,
    /// Its panic, if it failed.
    pub panic: Option<crate::panic::Panic>,
}

impl Server {
    /// Starts the test binary `bin` as a server. `spans` are the
    /// program's functions' spans by symbol ([`crate::panic::function_spans`]),
    /// which make a dev build's relative panic sites absolute.
    pub fn start(
        bin: &Path,
        spans: BTreeMap<String, Span>,
        world: &World,
    ) -> Result<Server, String> {
        let real: Vec<String> = world.real_files.iter().map(|i| i.to_string()).collect();
        let mut child = Command::new(bin)
            .env("RAIN_TEST_SERVER", "1")
            .env("RAIN_PANIC_RAW", "1")
            .env("RAIN_TEST_FILES_ROOT", world.roots.join("\n"))
            .env("RAIN_TEST_REAL_FILES", real.join(","))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("can't run {}: {e}", bin.display()))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut err = BufReader::new(child.stderr.take().expect("piped stderr"));
        // Stderr is read on its own thread, so a case that prints a lot
        // there can't block on a full pipe while stdout is being read.
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            loop {
                let mut line = Vec::new();
                match err.read_until(b'\n', &mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Server {
            child,
            stdin,
            stdout,
            stderr: rx,
            worker: None,
            spans,
            passed_on: String::new(),
            files: Default::default(),
        })
    }

    /// What the cases run since the last call printed to stderr, other
    /// than their panic reports, for the caller to pass on.
    pub fn take_stderr(&mut self) -> String {
        std::mem::take(&mut self.passed_on)
    }

    /// The real paths the cases run since the last call read through their
    /// in-memory files, as `KIND PATH` ([`crate::test_cache::file_inputs`]).
    pub fn take_files(&mut self) -> std::collections::BTreeSet<String> {
        std::mem::take(&mut self.files)
    }

    /// Runs test `index` (its position in `Program::tests`) with `choices`.
    /// `at` is the test's span, where a crash is reported. Stderr output
    /// other than a panic report is kept for [`Server::take_stderr`].
    pub fn run(
        &mut self,
        map: &SourceMap,
        index: usize,
        choices: &[i64],
        at: Span,
    ) -> Result<Case, String> {
        self.stop_worker()?;
        let mut cmd = format!("{index} {}", choices.len());
        for c in choices {
            cmd.push(' ');
            cmd.push_str(&c.to_string());
        }
        cmd.push('\n');
        let (out, status, _) = self.exchange(&cmd)?;
        self.finish(map, out, status, at)
    }

    /// Whether test `index` fails with `choices`, run in a worker child
    /// that stays up while inputs pass (for shrinking: no report, and
    /// inputs see state earlier ones left).
    pub fn fails(
        &mut self,
        map: &SourceMap,
        index: usize,
        choices: &[i64],
    ) -> Result<bool, String> {
        if self.worker != Some(index) {
            self.stop_worker()?;
            self.send(&format!("worker {index}\n"))?;
            self.worker = Some(index);
        }
        let mut cmd = choices.len().to_string();
        for c in choices {
            cmd.push(' ');
            cmd.push_str(&c.to_string());
        }
        cmd.push('\n');
        self.send(&cmd)?;
        // Stdout up to the input's `OK`, or to `END` if the child ended.
        loop {
            let line = self.stdout_line()?;
            if find(&line, OK).is_some() {
                self.stderr_until(OK)?;
                return Ok(false);
            }
            if find(&line, END).is_some() {
                self.worker = None;
                let at = Span::new(rain_diagnostics::FileId(0), 0, 0);
                let _ = self.finish(map, Vec::new(), 1, at)?;
                return Ok(true);
            }
        }
    }

    /// Ends the worker child, if there is one.
    fn stop_worker(&mut self) -> Result<(), String> {
        if self.worker.take().is_none() {
            return Ok(());
        }
        self.send("end\n")?;
        while find(&self.stdout_line()?, END).is_none() {}
        self.stderr_until(END)?;
        Ok(())
    }

    fn send(&mut self, text: &str) -> Result<(), String> {
        let lost = |e: std::io::Error| format!("the test binary stopped: {e}");
        self.stdin.write_all(text.as_bytes()).map_err(lost)?;
        self.stdin.flush().map_err(lost)
    }

    fn stdout_line(&mut self) -> Result<Vec<u8>, String> {
        let mut line = Vec::new();
        let n = self
            .stdout
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("the test binary stopped: {e}"))?;
        if n == 0 {
            return Err("the test binary stopped".into());
        }
        Ok(line)
    }

    /// Reads stderr up to a line holding `marker`; what came before.
    fn stderr_until(&mut self, marker: &[u8]) -> Result<Vec<u8>, String> {
        let mut err = Vec::new();
        loop {
            let line = self
                .stderr
                .recv()
                .map_err(|_| "the test binary stopped".to_string())?;
            if let Some(i) = find(&line, marker) {
                err.extend_from_slice(&line[..i]);
                return Ok(err);
            }
            err.extend_from_slice(&line);
        }
    }

    /// Reads stderr to the end of the case and makes its result.
    fn finish(
        &mut self,
        map: &SourceMap,
        out: Vec<u8>,
        status: i32,
        at: Span,
    ) -> Result<Case, String> {
        let mut err = self.stderr_until(END)?;
        // A batch's inputs that passed: only what the failing one printed.
        while let Some(i) = find(&err, OK) {
            err.drain(..i + OK.len() + 1);
        }
        let err = String::from_utf8_lossy(&err);
        let mut panic = None;
        let mut rest = String::new();
        for line in err.split_inclusive('\n') {
            // A path the test read: what came before it on the line is the
            // test's own.
            if let Some(i) = line.find(FILE) {
                rest.push_str(&line[..i]);
                self.files
                    .insert(line[i + FILE.len()..].trim_end_matches('\n').to_string());
                continue;
            }
            match line.strip_prefix("\u{1e}rain-panic ") {
                Some(raw) if panic.is_none() => {
                    panic = crate::parse_raw_panic_at(map, raw.trim_end_matches('\n'), &|key| {
                        self.spans.get(key).copied()
                    });
                }
                _ => rest.push_str(line),
            }
        }
        let mut output = String::from_utf8_lossy(&out).into_owned();
        if status != 0 && panic.is_none() {
            // No Rain report: a signal, a sanitizer's report or some other
            // exit; what it printed to stderr goes with the failure.
            output.push_str(&rest);
            rest.clear();
            let message = if status > 128 {
                format!("the test process was killed by signal {}", status - 128)
            } else if status == PANIC_EXIT {
                "the test process panicked without a report".to_string()
            } else {
                format!("the test process exited with status {status}")
            };
            panic = Some(crate::panic::Panic {
                code: &R0113,
                message,
                span: at,
                values: vec![],
                stack: vec![],
                label: None,
                secondary: None,
            });
        }
        self.passed_on.push_str(&rest);
        Ok(Case { output, panic })
    }
}

impl Server {
    /// Runs test `index` on each of `inputs` in turn, in one process: the
    /// first input that fails, with what it printed and its panic, or
    /// `None` when all pass. State left by one input (constants, detached
    /// fibers) is seen by the next, so this is for fuzzing only.
    pub fn run_batch(
        &mut self,
        map: &SourceMap,
        index: usize,
        inputs: &[Vec<i64>],
        at: Span,
    ) -> Result<Option<(usize, Case)>, String> {
        self.stop_worker()?;
        let mut cmd = format!("batch {index} {}\n", inputs.len());
        for choices in inputs {
            cmd.push_str(&choices.len().to_string());
            for c in choices {
                cmd.push(' ');
                cmd.push_str(&c.to_string());
            }
            cmd.push('\n');
        }
        let (out, status, passed) = self.exchange(&cmd)?;
        let case = self.finish(map, out, status, at)?;
        if status == 0 {
            return Ok(None);
        }
        Ok(Some((passed.min(inputs.len().saturating_sub(1)), case)))
    }

    /// Sends `cmd` and reads stdout to the end of the case: what was
    /// printed (after the last input that passed, for a batch), the exit
    /// status, and how many batch inputs passed.
    fn exchange(&mut self, cmd: &str) -> Result<(Vec<u8>, i32, usize), String> {
        self.send(cmd)?;
        let mut out = Vec::new();
        let mut passed = 0;
        loop {
            let line = self.stdout_line()?;
            if find(&line, OK).is_some() {
                passed += 1;
                out.clear();
                continue;
            }
            if let Some(i) = find(&line, END) {
                out.extend_from_slice(&line[..i]);
                let rest = String::from_utf8_lossy(&line[i + END.len()..]);
                return Ok((out, rest.trim().parse().unwrap_or(1), passed));
            }
            out.extend_from_slice(&line);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}
