//! Running `property` and `fuzz` blocks (SPEC §13).
//!
//! A property's inputs are drawn in Rain (`TestGen`) from a list of numbers
//! this module supplies through `Os.test_choices`. Each property runs 100
//! cases from a seed; a failing case is shrunk by making the list shorter
//! and its numbers smaller (smaller numbers draw simpler values), then its
//! inputs are printed by the property's `describe` function. A fuzz block
//! gets its bytes the same way: it runs the empty input and each saved
//! input in `test/corpus/NAME/` on every `rain test`, and mutated inputs
//! for a time budget under `--fuzz`; an input that panics is saved there.

use rain_mir::FnId;
use std::path::{Path, PathBuf};

/// What one property or fuzz test did: output to show and the panic of the
/// failing case, if any.
pub struct Outcome {
    pub output: String,
    pub panic: Option<crate::panic::Panic>,
    /// Mutated inputs a fuzz test ran under `--fuzz`.
    pub fuzz_inputs: Option<u64>,
}

/// Cases per property.
const CASES: usize = 100;
/// Choices offered to each case (more than any ordinary input uses).
const CHOICES: usize = 256;
/// Runs allowed while shrinking one failing case.
const SHRINK_RUNS: usize = 2000;
/// Mutated fuzz inputs made and run at a time.
const FUZZ_BATCH: usize = 128;

/// SplitMix64: small, fast and the same on every platform.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// A stable hash of a test's name, so each test gets its own cases.
fn name_hash(name: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Runs one case of a test (or a property's `describe` function), in a
/// native test binary (`main.rs`'s `NativeRunner`).
pub trait Runner {
    /// Runs `func` with `choices`: its output and panic.
    fn run(&mut self, func: FnId, choices: &[i64]) -> (String, Option<crate::panic::Panic>);

    /// Runs `func` on each of `inputs` until one fails: its position, or
    /// `None` when all pass. A runner may run them in one process, where
    /// they see each other's state, so the failing input is run again on
    /// its own before it's reported.
    fn run_batch(&mut self, func: FnId, inputs: &[Vec<i64>]) -> Option<usize> {
        inputs.iter().position(|c| self.run(func, c).1.is_some())
    }

    /// Whether `func` fails with `choices`, for shrinking: a runner may run
    /// it after earlier inputs in one process. The smallest input found is
    /// run again on its own for the report.
    fn fails(&mut self, func: FnId, choices: &[i64]) -> bool {
        self.run(func, choices).1.is_some()
    }
}

/// The smallest list found that still makes `fails` true: shorter first,
/// then with chunks deleted, then with each number made smaller.
fn shrink(mut c: Vec<i64>, fails: &mut dyn FnMut(&[i64]) -> bool) -> Vec<i64> {
    let mut runs = 0;
    let mut try_it = |cand: &[i64], runs: &mut usize| -> bool {
        *runs += 1;
        *runs <= SHRINK_RUNS && fails(cand)
    };
    let mut improved = true;
    while improved && runs < SHRINK_RUNS {
        improved = false;
        // Shorter: the choices after the end count as zeros.
        let mut len = 0;
        while len < c.len() {
            if try_it(&c[..len], &mut runs) {
                c.truncate(len);
                improved = true;
                break;
            }
            len = if len == 0 { 1 } else { len * 2 };
        }
        // Without a chunk.
        for size in [8, 4, 2, 1] {
            let mut i = 0;
            while i + size <= c.len() && runs < SHRINK_RUNS {
                let mut cand = c.clone();
                cand.drain(i..i + size);
                if try_it(&cand, &mut runs) {
                    c = cand;
                    improved = true;
                } else {
                    i += 1;
                }
            }
        }
        // Smaller numbers: zero, half, half rounded to even (a number's
        // sign comes from its last bit), or a little less, while that fails.
        for i in 0..c.len() {
            while c[i] > 0 && runs < SHRINK_RUNS {
                let v = c[i];
                let mut cands = vec![0, v / 2, (v / 2) & !1, v - 1, v - 2];
                cands.retain(|&x| x >= 0 && x < v);
                cands.dedup();
                let mut done = true;
                for x in cands {
                    let mut cand = c.clone();
                    cand[i] = x;
                    if try_it(&cand, &mut runs) {
                        c = cand;
                        improved = true;
                        done = false;
                        break;
                    }
                }
                if done {
                    break;
                }
            }
        }
    }
    c
}

/// Shrinks a failing input with quick runs, then runs the smallest on its
/// own for the report: the input, its output and its panic. If it doesn't
/// fail on its own (it needed state an earlier quick run left), shrinks
/// again with each candidate run on its own.
fn shrink_checked(
    r: &mut dyn Runner,
    func: FnId,
    choices: Vec<i64>,
) -> (Vec<i64>, String, Option<crate::panic::Panic>) {
    let small = shrink(choices.clone(), &mut |c| r.fails(func, c));
    let (output, panic) = r.run(func, &small);
    if panic.is_some() {
        return (small, output, panic);
    }
    let small = shrink(choices, &mut |c| r.run(func, c).1.is_some());
    let (output, panic) = r.run(func, &small);
    (small, output, panic)
}

/// Runs a property's cases; on failure, shrinks and describes the inputs.
pub fn run_property(
    r: &mut dyn Runner,
    func: FnId,
    describe: Option<FnId>,
    seed: u64,
    name: &str,
) -> Outcome {
    let mut rng = Rng(seed ^ name_hash(name));
    // Early cases draw from short lists, so simple inputs come first.
    let cases: Vec<Vec<i64>> = (0..CASES)
        .map(|case| {
            let len = (CHOICES * (case + 1) / CASES).max(4);
            (0..len).map(|_| (rng.next() >> 2) as i64).collect()
        })
        .collect();
    let mut start = 0;
    while start < CASES {
        let Some(i) = r.run_batch(func, &cases[start..]) else {
            break;
        };
        let case = start + i;
        start = case + 1;
        let choices = cases[case].clone();
        // A batch may run in one process: the case must fail on its own.
        if r.run(func, &choices).1.is_none() {
            continue;
        }
        let (small, output, panic) = shrink_checked(r, func, choices);
        let inputs = describe.map(|d| r.run(d, &small).0).unwrap_or_default();
        let mut text = format!(
            "property failed on case {} of {CASES} (seed {seed}); smallest failing inputs:\n",
            case + 1
        );
        for line in inputs.lines() {
            text.push_str("  ");
            text.push_str(line);
            text.push('\n');
        }
        text.push_str(&output);
        return Outcome {
            output: text,
            panic,
            fuzz_inputs: None,
        };
    }
    Outcome {
        output: String::new(),
        panic: None,
        fuzz_inputs: None,
    }
}

/// The directory of a fuzz test's saved inputs: `test/corpus/NAME/` under
/// the drop (or next to a single file), with the name made safe for paths.
pub fn corpus_dir(root: &Path, name: &str) -> PathBuf {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    root.join("test").join("corpus").join(safe)
}

fn bytes_choices(b: &[u8]) -> Vec<i64> {
    b.iter().map(|&x| i64::from(x)).collect()
}

/// Runs a fuzz test on the empty input and its saved inputs, then, with a
/// budget, on mutated inputs; a panicking input is shrunk and saved.
pub fn run_fuzz(
    r: &mut dyn Runner,
    func: FnId,
    name: &str,
    dir: &Path,
    budget: Option<std::time::Duration>,
    seed: u64,
) -> Outcome {
    let mut pool: Vec<(String, Vec<u8>)> = vec![("(empty input)".into(), Vec::new())];
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        files.sort();
        for f in files {
            if let Ok(b) = std::fs::read(&f) {
                pool.push((f.display().to_string(), b));
            }
        }
    }
    for (label, input) in &pool {
        let (output, panic) = r.run(func, &bytes_choices(input));
        if panic.is_some() {
            return Outcome {
                output: format!(
                    "fuzz input {label} ({} bytes) panics\n{output}",
                    input.len()
                ),
                panic,
                fuzz_inputs: None,
            };
        }
    }
    let Some(budget) = budget else {
        return Outcome {
            output: String::new(),
            panic: None,
            fuzz_inputs: None,
        };
    };
    let start = std::time::Instant::now();
    let mut rng = Rng(seed ^ name_hash(name));
    let mut runs = 0u64;
    'fuzzing: while start.elapsed() < budget {
        // Inputs are made and run in batches (a native runner runs a batch
        // in one process).
        let batch: Vec<Vec<u8>> = (0..FUZZ_BATCH)
            .map(|_| {
                let base = pool[rng.below(pool.len())].1.clone();
                let other = pool[rng.below(pool.len())].1.clone();
                mutate(base, &other, &mut rng)
            })
            .collect();
        let choices: Vec<Vec<i64>> = batch.iter().map(|b| bytes_choices(b)).collect();
        let failed = r.run_batch(func, &choices);
        let passed = failed.unwrap_or(batch.len());
        runs += passed as u64;
        for input in &batch[..passed] {
            // Keep some inputs to build on (no coverage to guide the choice).
            if pool.len() < 64 && rng.below(16) == 0 {
                pool.push(("(mutated)".into(), input.clone()));
            }
        }
        let Some(i) = failed else { continue };
        let input = batch[i].clone();
        runs += 1;
        if r.run(func, &choices[i]).1.is_none() {
            // It failed only after the inputs before it in the batch: not
            // something one input shows. Go on.
            continue 'fuzzing;
        }
        let (small, output, panic) = shrink_checked(r, func, bytes_choices(&input));
        let bytes: Vec<u8> = small.iter().map(|&x| x.clamp(0, 255) as u8).collect();
        let _ = std::fs::create_dir_all(dir);
        let file = dir.join(format!(
            "{:016x}",
            name_hash(&String::from_utf8_lossy(&bytes))
        ));
        let saved = std::fs::write(&file, &bytes).is_ok();
        let where_ = if saved {
            format!("saved to {}", file.display())
        } else {
            format!("couldn't save it to {}", file.display())
        };
        return Outcome {
            output: format!(
                "fuzzing found a panicking input after {runs} runs ({} bytes, {where_}): {:?}\n{output}",
                bytes.len(),
                String::from_utf8_lossy(&bytes)
            ),
            panic,
            fuzz_inputs: Some(runs),
        };
    }
    Outcome {
        output: String::new(),
        panic: None,
        fuzz_inputs: Some(runs),
    }
}

/// One to four random edits of `b`: flipped bits, new or interesting
/// bytes, insertions, deletions, copies and splices with `other`.
fn mutate(mut b: Vec<u8>, other: &[u8], rng: &mut Rng) -> Vec<u8> {
    const INTERESTING: [u8; 10] = [0, 1, 0x7f, 0x80, 0xff, b'"', b'\\', b'{', b'[', b'\n'];
    for _ in 0..=rng.below(4) {
        match rng.below(8) {
            0 if !b.is_empty() => {
                let i = rng.below(b.len());
                b[i] ^= 1 << rng.below(8);
            }
            1 if !b.is_empty() => {
                let i = rng.below(b.len());
                b[i] = rng.next() as u8;
            }
            2 => {
                let i = rng.below(b.len() + 1);
                b.insert(i, INTERESTING[rng.below(INTERESTING.len())]);
            }
            3 if !b.is_empty() => {
                let i = rng.below(b.len());
                let n = 1 + rng.below((b.len() - i).min(8));
                b.drain(i..i + n);
            }
            4 if !b.is_empty() => {
                let i = rng.below(b.len());
                let n = 1 + rng.below((b.len() - i).min(8));
                let chunk: Vec<u8> = b[i..i + n].to_vec();
                let at = rng.below(b.len() + 1);
                b.splice(at..at, chunk);
            }
            5 if !other.is_empty() => {
                let i = rng.below(other.len());
                let n = 1 + rng.below((other.len() - i).min(16));
                let at = rng.below(b.len() + 1);
                b.splice(at..at, other[i..i + n].iter().copied());
            }
            _ => {
                let n = 1 + rng.below(8);
                for _ in 0..n {
                    b.push(rng.next() as u8);
                }
            }
        }
        if b.len() > 4096 {
            b.truncate(4096);
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinks_to_the_smallest_failing_list() {
        // Fails when the sum of the first three choices is at least 10.
        let start = vec![50, 70, 90, 3, 4, 5];
        let mut fails = |c: &[i64]| c.iter().take(3).sum::<i64>() >= 10;
        let small = shrink(start, &mut fails);
        assert_eq!(small.iter().take(3).sum::<i64>(), 10);
        assert!(small.len() <= 3);
    }

    #[test]
    fn corpus_names_are_safe() {
        let d = corpus_dir(Path::new("x"), "parser survives / anything");
        assert_eq!(d, Path::new("x/test/corpus/parser_survives___anything"));
    }
}
