//! Which Rain this is, for `rain --version`: the git commit the compiler
//! was built from (its short hash, `-dirty` when tracked files had
//! changes) and that commit's date, not the build's, so building the same
//! tree twice gives the same binary. Outside a git checkout (or without
//! `git`) there's nothing to say, and `rain --version` prints the version
//! number alone.
//!
//! The same line goes to `selfhost/driver/embedded/version.txt` (not
//! committed: it would have to name its own commit), which the port's
//! driver embeds, so a port built from this tree says the same thing
//! (and its builds of itself stay byte for byte the same).

use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Every file under `p` (or `p` itself), sorted, skipping hidden ones.
fn files_in(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_file() {
        out.push(p.to_path_buf());
        return;
    }
    let Ok(entries) = std::fs::read_dir(p) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for q in paths {
        let hidden = q
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        if !hidden {
            files_in(&q, out);
        }
    }
}

/// What decides how this compiler behaves, as a 128-bit hash: the text of
/// every file it's built from (`inputs`, under `root`; each named by its
/// path there), the Rust toolchain, the target and the profile. The same
/// source gives the same hash on every machine, and a rebuild of
/// unchanged source keeps it (phase 1 of the plan for Rain and agents).
fn source_hash(root: &Path, inputs: &[PathBuf]) -> String {
    let mut files = Vec::new();
    for i in inputs {
        files_in(i, &mut files);
    }
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let toolchain = Command::new(rustc)
        .arg("-vV")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    let target = std::env::var("TARGET").unwrap_or_default();
    let profile = std::env::var("PROFILE").unwrap_or_default();
    let mut halves = [DefaultHasher::new(), DefaultHasher::new()];
    halves[1].write(b"second half");
    for h in &mut halves {
        h.write(toolchain.as_bytes());
        h.write(target.as_bytes());
        h.write(profile.as_bytes());
        for f in &files {
            let rel = f.strip_prefix(root).unwrap_or(f);
            h.write(rel.to_string_lossy().replace('\\', "/").as_bytes());
            h.write(&[0]);
            h.write(&std::fs::read(f).unwrap_or_default());
            h.write(&[0]);
        }
    }
    format!("{:016x}{:016x}", halves[0].finish(), halves[1].finish())
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // `git status` mustn't lock and rewrite the index under a git
        // command running at the same time.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// `HASH DATE` or `HASH-dirty DATE`, or "" outside a checkout.
fn facts(root: &Path) -> String {
    let (Some(hash), Some(date)) = (
        git(root, &["rev-parse", "--short=7", "HEAD"]),
        git(root, &["log", "-1", "--format=%cs", "HEAD"]),
    ) else {
        return String::new();
    };
    let dirty = git(root, &["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|s| !s.is_empty());
    format!("{hash}{} {date}", if dirty { "-dirty" } else { "" })
}

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let root = manifest.join("../..");
    let facts = facts(&root);
    println!("cargo:rustc-env=RAIN_BUILD_FACTS={facts}");
    // Again when the commit changes (HEAD, the branch's ref) or the
    // compiler's own sources do (for `-dirty`). Not the index, which
    // `git status` rewrites at will: each run would rebuild the driver.
    let mut watch: Vec<PathBuf> = Vec::new();
    if let Some(r) = git(&root, &["symbolic-ref", "-q", "HEAD"]) {
        watch.extend(git(&root, &["rev-parse", "--git-path", &r]).map(PathBuf::from));
    }
    for p in ["HEAD", "packed-refs"] {
        watch.extend(git(&root, &["rev-parse", "--git-path", p]).map(PathBuf::from));
    }
    for p in ["std", "runtime", "Cargo.toml", "Cargo.lock"] {
        watch.push(root.join(p));
    }
    if let Ok(crates) = std::fs::read_dir(root.join("crates")) {
        let mut dirs: Vec<PathBuf> = crates.flatten().map(|e| e.path()).collect();
        dirs.sort();
        for d in dirs {
            watch.push(d.join("src"));
            watch.push(d.join("Cargo.toml"));
        }
    }
    watch.push(root.join("crates/diagnostics/explain"));
    watch.push(root.join("rust-toolchain.toml"));
    // The compiler's identity for its caches: what it's built from, not
    // when (phase 1 of the plan for Rain and agents).
    let inputs: Vec<PathBuf> = watch
        .iter()
        .filter(|p| p.starts_with(&root))
        .cloned()
        .chain(
            std::fs::read_dir(root.join("crates"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path().join("build.rs")),
        )
        .collect();
    println!(
        "cargo:rustc-env=RAIN_COMPILER_SOURCE={}",
        source_hash(&root, &inputs)
    );
    for p in watch {
        // A path that doesn't exist would run this on every build.
        let p = if p.is_relative() { root.join(p) } else { p };
        if p.exists() {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    }
    println!("cargo:rerun-if-changed=build.rs");
    // The port's copy, rewritten only when it changes (its builds key on it).
    let port = root.join("selfhost/driver/embedded");
    if port.is_dir() {
        let file = port.join("version.txt");
        let text = format!("{facts}\n");
        if std::fs::read_to_string(&file).ok().as_deref() != Some(text.as_str()) {
            let _ = std::fs::write(&file, text);
        }
    }
}
