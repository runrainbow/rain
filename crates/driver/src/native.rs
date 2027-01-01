//! Native builds: codegen units to cached object files, the runtime, and
//! the system linker.
//!
//! Objects live in the cache directory (`$RAIN_CACHE_DIR`, else
//! `$XDG_CACHE_HOME/rain`, else `~/.cache/rain`) under the SHA-256 of what
//! produced them: a unit's LLVM IR plus the target and options. A unit whose
//! IR is unchanged is not compiled again.

use rain_codegen_llvm as codegen;
use rain_diagnostics::SourceMap;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What happened to one codegen unit in a build.
pub struct UnitReport {
    /// The unit (its source file).
    pub name: String,
    /// Its drop.
    pub drop: String,
    /// Compiled to an object in this build.
    pub compiled: bool,
    /// Taken from its drop's library without generating its IR.
    pub from_library: bool,
}

/// What a build did.
pub struct Report {
    /// Every unit, in link order.
    pub units: Vec<UnitReport>,
    /// The SHA-256 of the binary this build left at the output path, taken
    /// before it was renamed there (or, when the link was skipped, of the
    /// file the last link left), so a build record never names another
    /// process's binary (security review, finding 21).
    pub output_hash: Option<String>,
}

/// The cache directory. Its objects are linked into programs and run, so
/// it must be this user's: made private (0700) when it's created, and
/// refused when another user owns it or its group or anyone may write to
/// it. Without
/// `HOME` it's a folder of this user's in the temporary directory, not one
/// shared by everyone (security review 2026-10-30).
///
/// The first use records this compiler build and may start an automatic
/// trim; every use records, at most hourly, that the build still runs
/// (docs/cache.md).
pub fn cache_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let dir = cache_dir_named();
        if let Err(why) = private_dir(&dir) {
            eprintln!("error: can't use the cache directory: {why}");
            std::process::exit(1);
        }
        crate::cache::started(&dir);
        dir
    });
    crate::cache::beat(dir);
    dir.clone()
}

/// Where the cache directory is, without making or checking it (for
/// `rain cache`, which only reads it).
pub(crate) fn cache_dir_named() -> PathBuf {
    if let Some(d) = std::env::var_os("RAIN_CACHE_DIR") {
        return PathBuf::from(d);
    }
    if let Some(d) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(d).join("rain");
    }
    match std::env::var_os("HOME") {
        Some(h) => PathBuf::from(h).join(".cache").join("rain"),
        None => std::env::temp_dir().join(format!("rain-cache-{}", crate::sys::current_uid())),
    }
}

/// Makes `dir` (0700, with its parents as usual) if it's missing; else
/// checks it's a folder this user owns that neither its group nor anyone
/// else can write to (as `.rain` for the dev API).
pub(crate) fn private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if std::fs::symlink_metadata(dir).is_err() {
        if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
    let m = std::fs::metadata(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let me = crate::sys::current_uid();
    if !m.is_dir() {
        return Err(format!("{} isn't a folder", dir.display()));
    }
    if m.uid() != me {
        return Err(format!("{} belongs to another user", dir.display()));
    }
    // Group-writable too: with the cache on a team folder,
    // group members could replace objects that get linked into programs.
    let path = dir.display();
    match m.mode() & 0o022 {
        0 => Ok(()),
        0o020 => Err(format!("its group can write to {path}; `chmod g-w {path}`")),
        0o002 => Err(format!("anyone can write to {path}; `chmod o-w {path}`")),
        _ => Err(format!(
            "its group and anyone can write to {path}; `chmod go-w {path}`"
        )),
    }
}

/// A new folder in `base` that only this user can enter, named `PREFIX-`
/// and random hex so no one can make it first: made with mode 0700 and
/// never reused (an existing one, or a symlink, is skipped). For
/// temporary files in a shared folder such as /tmp (a
/// predictable name there let another user read them and plant symlinks
/// that rain followed when writing).
pub(crate) fn fresh_private_dir(base: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    use std::io::Read;
    use std::os::unix::fs::DirBuilderExt;
    for _ in 0..16 {
        let mut bytes = [0u8; 8];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
        let dir = base.join(format!("{prefix}-{}", hex(&bytes)));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(format!(
        "can't make a new folder in {}",
        base.display()
    )))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of a file's bytes, if it can be read.
pub fn file_hash(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(hex(&Sha256::digest(&bytes)))
}

/// The cache key for some content compiled with these settings.
pub fn key(kind: &str, content: &str, opts: &codegen::Options) -> String {
    let mut h = Sha256::new();
    h.update(kind.as_bytes());
    h.update([0]);
    h.update(env!("CARGO_PKG_VERSION").as_bytes());
    h.update([0]);
    h.update(codegen::ABI_VERSION.to_le_bytes());
    h.update(codegen::build_id().as_bytes());
    h.update([0]);
    h.update(opts.triple.as_deref().unwrap_or("").as_bytes());
    h.update([0]);
    h.update(cc().as_bytes());
    h.update([u8::from(opts.sanitize_address)]);
    if opts.panic_abort {
        h.update(b"panic=abort ");
    }
    if opts.dev {
        h.update(b"dev ");
        h.update(codegen::DEV_PASSES.as_bytes());
        if opts.inspect {
            h.update(b" inspect");
        }
    } else {
        h.update(codegen::RELEASE_PASSES.as_bytes());
    }
    h.update(content.as_bytes());
    hex(&h.finalize())[..32].to_string()
}

/// The folder in `run/` or `test/` (`kind`) for the program `what` (its
/// path) built with `opts`: one per program and flavor (dev or release,
/// sanitizer, WASM), but not per compiler version, C compiler or ABI, so a
/// rebuild by any compiler replaces the binary there instead of adding one
/// (docs/cache.md). The binary is replaced by a rename, so one that's
/// running keeps its file.
pub fn slot(kind: &str, what: &str, opts: &codegen::Options) -> String {
    let flavor = format!(
        "{} inspect={} relative={} asan={} wasm={}{}",
        if opts.dev { "dev" } else { "release" },
        opts.inspect,
        opts.relative_sites,
        opts.sanitize_address,
        opts.triple.as_deref() == Some(WASM_TRIPLE),
        if opts.panic_abort { " panic=abort" } else { "" },
    ) + &match &opts.triple {
        Some(t) if t.contains("-windows-") => format!(" {t}"),
        _ => String::new(),
    };
    let mut h = Sha256::new();
    for part in [kind, what, &flavor] {
        h.update(part.as_bytes());
        h.update([0]);
    }
    hex(&h.finalize())[..32].to_string()
}

/// Writes a file atomically (a temporary file, then a rename), so an
/// interrupted build never leaves a truncated object in the cache.
/// Units compile on several threads, and two may write the same object;
/// a folder a trim removed meanwhile is made again (`cache::write_atomic`).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    crate::cache::write_atomic(path, bytes).map_err(|e| {
        format!(
            "can't write {}: {}",
            path.display(),
            crate::drop::io_reason(&e)
        )
    })
}

/// The C compiler used for the runtime and for linking: `$CC`, else the
/// clang of the LLVM the compiler was built with (its sanitizer runtimes
/// match the instrumentation LLVM adds), else `cc`.
pub fn cc() -> String {
    if let Ok(cc) = std::env::var("CC") {
        return cc;
    }
    if let Some(prefix) = option_env!("LLVM_SYS_221_PREFIX") {
        let clang = Path::new(prefix).join("bin").join("clang");
        if clang.exists() {
            return clang.to_string_lossy().into_owned();
        }
    }
    "cc".into()
}

/// The C compiler that links: `cc()`, except on macOS without `$CC` or a
/// sanitizer, where it's the system's `/usr/bin/cc`. Both run Apple's
/// linker, but Homebrew's clang takes about 30 ms longer to start (it loads
/// LLVM's shared library), most of a small program's link. AddressSanitizer
/// needs LLVM's clang (its runtime matches the instrumentation), and WASM
/// its `wasm-ld`. A Windows program links with its toolchain's.
fn linker(kind: Kind, opts: &codegen::Options) -> Result<String, String> {
    if kind == Kind::Windows {
        return windows_cc(opts);
    }
    let system = Path::new("/usr/bin/cc");
    if cfg!(target_os = "macos")
        && kind != Kind::Wasm
        && !opts.sanitize_address
        && std::env::var_os("CC").is_none()
        && system.exists()
    {
        return Ok(system.to_string_lossy().into_owned());
    }
    Ok(cc())
}

/// On Linux, the flag that has the C compiler link with LLVM's lld
/// (`-fuse-ld=lld`): when `$CC` isn't set and an `ld.lld` is beside the C
/// compiler or on `PATH`, as the compiler driver looks for it. It links the
/// 20,000-line benchmark program in 60 ms where GNU ld takes 210 ms.
/// `None` on macOS, whose
/// linker is quick already, and when `$CC` is set: then it links as it
/// would on its own.
pub(crate) fn lld_flag() -> Option<&'static str> {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if cfg!(target_os = "macos") || std::env::var_os("CC").is_some() {
        return None;
    }
    let found = *FOUND.get_or_init(|| {
        let cc = cc();
        let beside = Path::new(&cc)
            .parent()
            .filter(|_| cc.contains('/'))
            .map(|d| d.join("ld.lld"));
        beside.into_iter().any(|p| p.is_file())
            || std::env::var_os("PATH").is_some_and(|path| {
                std::env::split_paths(&path).any(|d| d.join("ld.lld").is_file())
            })
    });
    found.then_some("-fuse-ld=lld")
}

/// Runs a link: with lld first where [`lld_flag`] finds it, and if that
/// fails, once more with the C compiler's own linker, so input lld can't
/// handle (a library's linker script, say) still links as it did before.
fn run_link(cmd: &mut Command, what: &str) -> Result<(), String> {
    if let Some(flag) = lld_flag() {
        let mut fast = Command::new(cmd.get_program());
        fast.args(cmd.get_args()).arg(flag);
        if let Some(dir) = cmd.get_current_dir() {
            fast.current_dir(dir);
        }
        if run_tool(&mut fast, what).is_ok() {
            return Ok(());
        }
    }
    run_tool(cmd, what)
}

/// The target triple the C compiler builds for, so objects from LLVM and
/// from the C compiler agree (asked once per process).
pub fn cc_triple() -> Option<String> {
    static TRIPLE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    TRIPLE
        .get_or_init(|| {
            // Asking the compiler takes 20-50 ms, most of a small build, so
            // the answer is kept in the cache, keyed by the compiler's path,
            // size and modification time.
            let cc = cc();
            let file = triple_cache_file(&cc);
            if let Some(f) = &file
                && let Ok(t) = std::fs::read_to_string(f)
                && !t.trim().is_empty()
            {
                crate::cache::used(f);
                return Some(t.trim().to_string());
            }
            let out = Command::new(&cc)
                .args(["-###", "-x", "c", "-c", "-", "-o", "-"])
                .stdin(std::process::Stdio::null())
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&out.stderr);
            let rest = &text[text.find("\"-triple\" \"")? + 11..];
            let triple = rest[..rest.find('"')?].to_string();
            if let Some(f) = &file {
                let _ = write_atomic(f, triple.as_bytes());
            }
            Some(triple)
        })
        .clone()
}

/// Where [`cc_triple`]'s answer for compiler `cc` is kept: `None` when the
/// compiler can't be found on disk to key it by.
fn triple_cache_file(cc: &str) -> Option<PathBuf> {
    let path = if cc.contains('/') {
        PathBuf::from(cc)
    } else {
        std::env::var_os("PATH")
            .into_iter()
            .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .map(|d| d.join(cc))
            .find(|p| p.is_file())?
    };
    let meta = std::fs::metadata(std::fs::canonicalize(&path).ok()?).ok()?;
    let mtime = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let mut h = Sha256::new();
    h.update(path.to_string_lossy().as_bytes());
    h.update([0]);
    h.update(meta.len().to_le_bytes());
    h.update(mtime.to_le_bytes());
    Some(cache_dir().join("triples").join(&hex(&h.finalize())[..32]))
}

/// The runtime's object file, compiled once per set of options. A test
/// binary's (`tests`) is compiled apart, with `RAIN_TEST_WORLD`: only it
/// holds the world a test sees (a fixed clock, seeded random bytes, an
/// empty environment, files in memory; runtime/rain_rt.c), so no program `rain build`,
/// `rain run` or `rain dev` makes has any of it.
///
fn runtime_object(opts: &codegen::Options, kind: Kind, tests: bool) -> Result<PathBuf, String> {
    let name = match kind {
        Kind::Program if tests => "runtime-test",
        Kind::Program => "runtime",
        Kind::Library => "runtime-lib",
        Kind::Wasm => "runtime-wasm",
        Kind::Windows => "runtime-windows",
        Kind::WindowsObjects => return Err("there's no runtime for the MSVC targets yet".into()),
    };
    let cc = match kind {
        Kind::Windows => windows_cc(opts)?,
        _ => cc(),
    };
    // The object records its source's name, so the name is in the key:
    // objects compiled from `rt-KEY.c` (before 2026-11-21) aren't reused.
    // A Windows runtime's key names its toolchain too.
    let made_by = match kind {
        Kind::Windows => format!(" {cc}"),
        _ => String::new(),
    };
    let k = key(
        &format!("{name} rain_rt.c{made_by}"),
        codegen::RUNTIME_C,
        opts,
    );
    let path = cache_dir().join("objects").join(format!("rt-{k}.o"));
    if crate::cache::hit(&path) {
        return Ok(path);
    }
    let dir = cache_dir().join("objects");
    std::fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "can't create {}: {}",
            dir.display(),
            crate::drop::io_reason(&e)
        )
    })?;
    // The source is `rain_rt.c` in a folder named by the key, not a file
    // named by it: the object records the file's name (Linux binaries keep
    // it in the symbol table), and the key includes the compiler's
    // identity, which would make two compilers' binaries differ.
    let src_dir = dir.join(format!("rt-{k}"));
    std::fs::create_dir_all(&src_dir).map_err(|e| {
        format!(
            "can't create {}: {}",
            src_dir.display(),
            crate::drop::io_reason(&e)
        )
    })?;
    let src = src_dir.join("rain_rt.c");
    write_atomic(&src, codegen::RUNTIME_C.as_bytes())?;
    let tmp = dir.join(format!(".rt-{k}.{}.o", std::process::id()));
    let mut cmd = Command::new(cc);
    cmd.args(["-std=c11", "-O2", "-c"]);
    // A section per function and global, so links can drop unused ones.
    cmd.args(["-ffunction-sections", "-fdata-sections"]);
    match kind {
        Kind::Program => {
            cmd.arg("-fPIC");
            if tests {
                cmd.arg("-DRAIN_TEST_WORLD=1");
            }
        }
        Kind::Library => {
            cmd.args(["-fPIC", "-DRAIN_LIBRARY"]);
        }
        Kind::Wasm => {
            cmd.arg(format!("--target={WASM_TRIPLE}"));
            cmd.arg(format!("--sysroot={}", wasi_sysroot()?.display()));
        }
        // Its compiler knows its target and headers.
        Kind::Windows => {}
        Kind::WindowsObjects => unreachable!("returned above"),
    }
    if opts.sanitize_address {
        cmd.args(["-fsanitize=address", "-fno-omit-frame-pointer"]);
    }
    // A panic unwinds (SPEC §7): the runtime's own frames between a panic
    // and the Rain code it came from have unwind tables. With `panic:
    // abort` it ends the process, and nothing has them (but macOS's
    // compact unwind, which every function has).
    if kind != Kind::Wasm {
        if opts.panic_abort || kind == Kind::Windows {
            cmd.arg("-DRAIN_PANIC_ABORT");
            cmd.args(["-fno-asynchronous-unwind-tables", "-fno-unwind-tables"]);
        } else {
            cmd.arg("-funwind-tables");
        }
    }
    // Dev and sanitizer builds check `Lock`'s rule (SPEC §9): no blocking
    // while holding one, no second `acquire` on the thread holding it.
    if opts.dev || opts.sanitize_address {
        cmd.arg("-DRAIN_CHECK_LOCKS=1");
    }
    // Keep the cache path out of the object (reproducible builds).
    cmd.arg(format!("-ffile-prefix-map={}=.", src_dir.display()));
    cmd.arg(&src).arg("-o").arg(&tmp);
    run_tool(&mut cmd, "compiling the runtime")?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        format!(
            "can't write {}: {}",
            path.display(),
            crate::drop::io_reason(&e)
        )
    })?;
    Ok(path)
}

/// The object file of a dev build's patch unit (`rain dev`, docs/dev.md).
pub fn patch_object(
    mir: &rain_mir::Program,
    map: &SourceMap,
    unit: &codegen::Unit,
    opts: &codegen::Options,
) -> Result<Vec<u8>, String> {
    let ir = codegen::unit_ir(mir, map, unit, std::slice::from_ref(unit));
    if let Some(dir) = std::env::var_os("RAIN_DUMP_IR") {
        let n = unit.patch.as_ref().map_or(0, |p| p.number);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(Path::new(&dir).join(format!("patch-{n}.ll")), &ir);
    }
    crate::timed("patch object", || codegen::compile(&ir, &unit.name, opts))
}

/// Links a patch's object into `output`, a shared object the running
/// program `exe` loads: on macOS a bundle resolved against the executable
/// (`-bundle_loader`), with what earlier patches define found when it
/// loads; on Linux a shared object, resolved against what's loaded already.
pub fn link_patch(
    obj: &[u8],
    exe: &Path,
    output: &Path,
    opts: &codegen::Options,
) -> Result<(), String> {
    let o = output.with_extension("o");
    write_atomic(&o, obj)?;
    let mut cmd = Command::new(linker(Kind::Program, opts)?);
    if cfg!(target_os = "macos") {
        cmd.args(["-bundle", "-bundle_loader"])
            .arg(exe)
            .args(["-undefined", "dynamic_lookup"]);
    } else {
        cmd.arg("-shared");
    }
    cmd.arg(&o).arg("-o").arg(output);
    run_link(&mut cmd, "linking a patch")?;
    let _ = std::fs::remove_file(&o);
    Ok(())
}

/// The units and objects a library's metadata lists, if the metadata and
/// every object are there.
fn read_library(path: &Path) -> Option<Vec<(String, String)>> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let units: Vec<(String, String)> = v["units"]
        .as_array()?
        .iter()
        .map(|u| {
            Some((
                u["name"].as_str()?.to_string(),
                u["object"].as_str()?.to_string(),
            ))
        })
        .collect::<Option<_>>()?;
    let objects = cache_dir().join("objects");
    crate::cache::used(path);
    units
        .iter()
        .all(|(_, o)| crate::cache::hit(&objects.join(o)))
        .then_some(units)
}

fn run_tool(cmd: &mut Command, what: &str) -> Result<(), String> {
    let out = cmd.output().map_err(|e| {
        format!(
            "{what}: can't run `{}`: {e}",
            cmd.get_program().to_string_lossy()
        )
    })?;
    if !out.status.success() {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let help = tool_help(&text, cfg!(target_os = "macos"))
            .map(|h| format!("\nhelp: {h}"))
            .unwrap_or_default();
        return Err(format!("{what} failed:\n{}{help}", text.trim_end()));
    }
    Ok(())
}

/// What to install when the C compiler or a library it was asked for isn't
/// on this computer, from what the tool printed (`mac`: on macOS).
fn tool_help(text: &str, mac: bool) -> Option<String> {
    if text.contains("No developer tools were found")
        || text.contains("invalid active developer path")
    {
        return Some(
            "Rain links programs with Apple's command-line tools: install them with `xcode-select --install`"
                .into(),
        );
    }
    // Each linker's words: Apple's, GNU's, LLVM's.
    let missing = |lib: &str| {
        text.contains(&format!("library '{lib}' not found"))
            || text.contains(&format!("cannot find -l{lib}:"))
            || text.contains(&format!("cannot find -l{lib}\n"))
            || text.contains(&format!("unable to find library -l{lib}\n"))
    };
    let (name, brew, apt) = [
        ("ssl", "OpenSSL 3", "openssl@3", "libssl-dev"),
        ("crypto", "OpenSSL 3", "openssl@3", "libssl-dev"),
        ("zstd", "zstd", "zstd", "libzstd-dev"),
        ("sqlite3", "SQLite", "sqlite", "libsqlite3-dev"),
        ("z", "zlib", "zlib", "zlib1g-dev"),
    ]
    .into_iter()
    .find_map(|(lib, name, brew, apt)| missing(lib).then_some((name, brew, apt)))?;
    Some(if mac {
        format!(
            "this program needs {name}: install it with `brew install {brew}` (https://brew.sh)"
        )
    } else {
        format!(
            "this program needs {name}: on Debian and Ubuntu, install it with `sudo apt install {apt}`"
        )
    })
}

#[cfg(test)]
mod tool_help_tests {
    use super::tool_help;

    #[test]
    fn says_what_to_install() {
        let mac = tool_help("ld: library 'ssl' not found\nclang: error: x", true).unwrap();
        assert!(mac.contains("brew install openssl@3"), "{mac}");
        for text in [
            "/usr/bin/ld: cannot find -lssl: No such file or directory\n",
            "/usr/bin/ld: cannot find -lssl\n",
            "ld.lld: error: unable to find library -lssl\n",
        ] {
            let linux = tool_help(text, false).unwrap();
            assert!(linux.contains("apt install libssl-dev"), "{linux}");
        }
        let tools = tool_help("xcode-select: note: No developer tools were found, x", true);
        assert!(tools.unwrap().contains("xcode-select --install"));
        // Another library, or another mistake, gets no guess.
        assert_eq!(tool_help("ld: library 'zebra' not found", true), None);
        assert_eq!(tool_help("ld: symbol(s) not found for arm64", true), None);
    }
}

/// The key of a drop's library: its name, its files (path and text) and
/// its dependencies' keys, compiled with these settings.
fn drop_key(
    mir: &rain_mir::Program,
    map: &SourceMap,
    d: usize,
    opts: &codegen::Options,
    memo: &mut BTreeMap<usize, String>,
) -> String {
    if let Some(k) = memo.get(&d) {
        return k.clone();
    }
    let info = &mir.drops[d];
    // The compiler too: a library made by another build of it may name
    // its helpers differently (its IR isn't made again to compare).
    let mut content = format!("{}\0{}\0", crate::check_cache::compiler_id(), info.name);
    // Drops that require each other in a cycle are keyed by all of the
    // cycle's files together: each one's code may inline the others'.
    // Loading refuses such drops since 2026-11-04 (E0810); this stays so a
    // build given one anyway doesn't follow the cycle forever.
    let reach = |from: usize| -> std::collections::BTreeSet<usize> {
        let mut seen = std::collections::BTreeSet::new();
        let mut stack = vec![from];
        while let Some(x) = stack.pop() {
            for &e in &mir.drops[x].deps {
                if seen.insert(e) {
                    stack.push(e);
                }
            }
        }
        seen
    };
    let mine = reach(d);
    let cycle: Vec<usize> = std::iter::once(d)
        .chain(
            mine.iter()
                .copied()
                .filter(|&e| e != d && reach(e).contains(&d)),
        )
        .collect();
    let mut outside = std::collections::BTreeSet::new();
    for &m in &cycle {
        let file_of = &mir.drops[m];
        if m != d {
            content.push_str(&format!("cycle {}\0", file_of.name));
        }
        for f in &file_of.files {
            let file = map.file(*f);
            content.push_str(&format!(
                "{}\0{}\0{}\0",
                file.name,
                file.text.len(),
                file.text
            ));
        }
        outside.extend(file_of.deps.iter().copied().filter(|e| !cycle.contains(e)));
    }
    for dep in outside {
        let k = drop_key(mir, map, dep, opts, memo);
        content.push_str(&k);
        content.push('\0');
    }
    let k = key("drop", &content, opts);
    memo.insert(d, k.clone());
    k
}

/// How many units compile at once: `RAIN_JOBS`, else one per core.
pub(crate) fn jobs_count() -> usize {
    std::env::var("RAIN_JOBS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

/// Runs `make` for each job and `runtime` once, on one thread per core
/// (`RAIN_JOBS` overrides the count), and returns the results in the jobs'
/// order. Jobs start in `order` (heaviest first). Each job's object goes
/// to the cache under a key of its own IR, so the order they run or finish
/// in changes nothing.
#[allow(clippy::type_complexity)]
fn parallel_objects<'u, T: Send>(
    jobs: &[&'u codegen::Unit],
    order: &[usize],
    runtime: impl FnOnce() -> Result<PathBuf, String> + Send,
    make: impl Fn(&'u codegen::Unit) -> Result<T, String> + Sync,
) -> (Vec<Result<T, String>>, Result<PathBuf, String>) {
    let threads = jobs_count();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<Result<T, String>>>> =
        jobs.iter().map(|_| std::sync::Mutex::new(None)).collect();
    let runtime = std::thread::scope(|s| {
        let rt = s.spawn(runtime);
        for _ in 0..threads.min(jobs.len()).max(1) {
            s.spawn(|| {
                loop {
                    let n = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(&i) = order.get(n) else { break };
                    let unit = jobs[i];
                    let r = make(unit);
                    *slots[i].lock().expect("unit slot") = Some(r);
                }
            });
        }
        rt.join().expect("runtime build thread")
    });
    let results = slots
        .into_iter()
        .map(|m| m.into_inner().expect("unit slot").expect("every unit ran"))
        .collect();
    (results, runtime)
}

/// With `RAIN_TIMINGS`, the time units spent in each step of
/// [`unit_object`], summed over the build's threads, in nanoseconds: IR
/// text, its key, LLVM's parse, passes, ELF sections, emit, and writing
/// the object; then how many units were compiled and found in the cache,
/// and the slowest unit's time.
static UNIT_TIMES: [std::sync::atomic::AtomicU64; 11] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 11];

fn add_unit_time(i: usize, d: std::time::Duration) {
    UNIT_TIMES[i].fetch_add(d.as_nanos() as u64, std::sync::atomic::Ordering::Relaxed);
}

/// Prints [`UNIT_TIMES`] and what proving checks took
/// ([`rain_mir::proven::take_stats`]) (`RAIN_TIMINGS=1`), and clears them.
fn report_unit_times(threads: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    let t: Vec<u64> = UNIT_TIMES.iter().map(|a| a.swap(0, Relaxed)).collect();
    let (proofs, functions, past) = rain_mir::proven::take_stats();
    if std::env::var_os("RAIN_TIMINGS").is_none() {
        return;
    }
    let ms = |n: u64| n as f64 / 1e6;
    eprintln!(
        "timing: units {} compiled, {} cached ({} known without IR), {threads} threads; summed: IR {:.1}ms, key {:.1}ms, \
         parse {:.1}ms, passes {:.1}ms, sections {:.1}ms, emit {:.1}ms, write {:.1}ms; slowest {:.1}ms",
        t[7],
        t[8],
        t[10],
        ms(t[0]),
        ms(t[1]),
        ms(t[2]),
        ms(t[3]),
        ms(t[4]),
        ms(t[5]),
        ms(t[6]),
        ms(t[9]),
    );
    eprintln!(
        "timing: proofs {:.1}ms summed over {functions} functions, {past} past the step limit",
        proofs.as_secs_f64() * 1e3
    );
}

/// Compiles one unit to an object (or finds it in the object cache).
/// Returns the object's path and whether it was compiled.
fn unit_object(
    mir: &rain_mir::Program,
    map: &SourceMap,
    unit: &codegen::Unit,
    units: &[codegen::Unit],
    opts: &codegen::Options,
    ir: Option<&str>,
) -> Result<(PathBuf, bool), String> {
    let started = std::time::Instant::now();
    let ir = match ir {
        Some(ir) => ir.to_string(),
        None => {
            let ir = codegen::unit_ir(mir, map, unit, units);
            add_unit_time(0, started.elapsed());
            ir
        }
    };
    // For debugging the compiler: `RAIN_DUMP_IR=dir` writes each unit's IR.
    if let Some(dir) = std::env::var_os("RAIN_DUMP_IR") {
        let name: String = unit
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(Path::new(&dir).join(format!("{name}.ll")), &ir);
    }
    let t = std::time::Instant::now();
    let k = key("unit", &ir, opts);
    let path = cache_dir().join("objects").join(format!("{k}.o"));
    let cached = crate::cache::hit(&path);
    add_unit_time(1, t.elapsed());
    if cached {
        UNIT_TIMES[8].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Ok((path, false));
    }
    let (obj, phases) = codegen::compile_timed(&ir, &unit.name, opts)?;
    for (i, d) in [phases.parse, phases.passes, phases.sections, phases.emit]
        .into_iter()
        .enumerate()
    {
        add_unit_time(2 + i, d);
    }
    let t = std::time::Instant::now();
    write_atomic(&path, &obj)?;
    add_unit_time(6, t.elapsed());
    UNIT_TIMES[7].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if std::env::var("RAIN_TIMINGS").as_deref() == Ok("units") {
        eprintln!(
            "timing: unit {:.1}ms (passes {:.1}ms, emit {:.1}ms, IR {} KB) {}",
            started.elapsed().as_secs_f64() * 1e3,
            phases.passes.as_secs_f64() * 1e3,
            phases.emit.as_secs_f64() * 1e3,
            ir.len() / 1024,
            unit.name
        );
    }
    UNIT_TIMES[9].fetch_max(
        started.elapsed().as_nanos() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
    Ok((path, true))
}

/// Compiles a checked program to a native executable at `output`.
///
/// Every drop other than the one being built (dependencies and the core
/// library) is compiled once into a library: its units' objects plus a
/// metadata file (`libs/ID/NAME-KEY.json` in the cache) listing them and the
/// drop's public signatures. A later build whose drop has the same key
/// links those objects without generating the drop's IR again.
pub fn build(
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    map: &SourceMap,
    output: &Path,
    opts: &codegen::Options,
) -> Result<Report, String> {
    build_with_tests(hir, mir, map, output, opts, &[], None)
}

/// Like [`build`], but the binary also holds the tests of `test_drops`
/// and runs them as a test server (`RAIN_TEST_SERVER=1`, runtime/rain_rt.c)
/// for `rain test --release`. Drops with tests aren't kept as libraries.
///
/// With `pin`, the binary this build made (or kept) is also linked (a hard
/// link) at `pin`, a name of this process's own: a build of the same
/// output by another process may replace `output` at any moment, while the
/// binary at `pin` stays this build's for as long as the caller needs it
/// (`rain test` starts several test servers from it).
pub fn build_with_tests(
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    map: &SourceMap,
    output: &Path,
    opts: &codegen::Options,
    test_drops: &[usize],
    pin: Option<&Path>,
) -> Result<Report, String> {
    build_inner(hir, mir, map, output, opts, test_drops, Kind::Program, pin)
}

/// Like [`build`], but a shared library (`rain build --lib`): no `main`,
/// and the `@[Export]` functions are its C interface (SPEC §12).
pub fn build_library(
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    map: &SourceMap,
    output: &Path,
    opts: &codegen::Options,
) -> Result<Report, String> {
    build_inner(hir, mir, map, output, opts, &[], Kind::Library, None)
}

/// Writes the list of a library's public symbols where the linker runs
/// (the objects directory), named by its contents so builds stay
/// reproducible, and returns that name: the symbols, one per line with
/// Mach-O's `_` (macOS), or a version script (`global: ...; local: *;`).
fn export_list(dir: &Path, names: &[String]) -> Result<String, String> {
    let text = if cfg!(target_os = "macos") {
        names.iter().map(|n| format!("_{n}\n")).collect::<String>()
    } else {
        let globals: String = names.iter().map(|n| format!("  {n};\n")).collect();
        format!("{{\n global:\n{globals} local: *;\n}};\n")
    };
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    let file = format!("exports-{}.txt", &hex(&h.finalize())[..32]);
    write_atomic(&dir.join(&file), text.as_bytes())?;
    Ok(file)
}

/// The WASI target's triple (`rain build --target wasm32-wasi`).
pub const WASM_TRIPLE: &str = "wasm32-wasip1";

/// Like [`build`], but a WebAssembly module for WASI (`opts.triple` is
/// [`WASM_TRIPLE`]): one thread, no fibers or sockets (SPEC §13).
pub fn build_wasm(
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    map: &SourceMap,
    output: &Path,
    opts: &codegen::Options,
) -> Result<Report, String> {
    build_inner(hir, mir, map, output, opts, &[], Kind::Wasm, None)
}

/// Like [`build`], but a Windows program (`NAME.exe`) for a
/// `*-pc-windows-gnu` target (`opts.triple`), compiled and linked with
/// llvm-mingw. One thread for now, and a panic ends the program.
///
pub fn build_windows(
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    map: &SourceMap,
    output: &Path,
    opts: &codegen::Options,
) -> Result<Report, String> {
    build_inner(hir, mir, map, output, opts, &[], Kind::Windows, None)
}

/// Compiles a checked program's units to COFF objects for an MSVC Windows
/// target (`opts.triple`), kept in the cache like any others, and stops
/// there: Rain has no link step for those yet.
/// Nothing is written at `output`.
pub fn build_windows_objects(
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    map: &SourceMap,
    output: &Path,
    opts: &codegen::Options,
) -> Result<Report, String> {
    build_inner(hir, mir, map, output, opts, &[], Kind::WindowsObjects, None)
}

/// What a build makes.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Program,
    Library,
    Wasm,
    /// A Windows program (`*-pc-windows-gnu`).
    Windows,
    /// A Windows program's objects, without the runtime or a link.
    WindowsObjects,
}

/// llvm-mingw's C compiler for the Windows target `opts.triple`: in
/// `$RAIN_WINDOWS_SYSROOT`, the folder of an unpacked llvm-mingw release,
/// else the last by name in `~/.local/share/llvm-mingw/`.
pub(crate) fn windows_cc(opts: &codegen::Options) -> Result<String, String> {
    let arch = match opts.triple.as_deref() {
        Some(t) if t.starts_with("aarch64") => "aarch64",
        _ => "x86_64",
    };
    let cc = format!("bin/{arch}-w64-mingw32-clang");
    let (found, looked) = match std::env::var_os("RAIN_WINDOWS_SYSROOT") {
        Some(dir) => {
            // The compiler runs in other folders than this one.
            let dir = PathBuf::from(dir);
            let dir = std::path::absolute(&dir).unwrap_or(dir);
            (Some(dir.join(&cc)).filter(|p| p.is_file()), dir)
        }
        None => {
            let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
            let dir = home.join(".local/share/llvm-mingw");
            let found = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path().join(&cc))
                .filter(|p| p.is_file())
                .max();
            (found, dir)
        }
    };
    found
        .map(|p| p.to_string_lossy().into_owned())
        .ok_or_else(|| {
            format!(
                "no llvm-mingw in {}: unpack a release from https://github.com/mstorsjo/llvm-mingw (a `ucrt` one) there, or set RAIN_WINDOWS_SYSROOT to its folder (docs/native.md)",
                looked.display()
            )
        })
}

/// An object defining every C function the standard drops over C libraries
/// declare (`tls`, `compress`): a program that requires `http` holds code
/// calling them, which it never runs (E0910), but a Windows linker wants
/// every name it sees before it drops what nothing uses.
fn windows_c_stubs(
    mir: &rain_mir::Program,
    opts: &codegen::Options,
    objects: &Path,
) -> Result<Option<PathBuf>, String> {
    let names: std::collections::BTreeSet<&str> = mir
        .externs
        .iter()
        .filter(|e| {
            mir.drops
                .iter()
                .any(|d| crate::target_check::is_c_drop(&d.name) && d.files.contains(&e.span.file))
        })
        // The runtime's own.
        .filter(|e| !e.c_name.starts_with("rain_"))
        .map(|e| e.c_name.as_str())
        .collect();
    if names.is_empty() {
        return Ok(None);
    }
    let source: String = names
        .iter()
        // Not C's own (`tls` declares `malloc`, `free` and `memcpy`), which
        // clang knows as builtins: those are there, and would lose to these.
        .map(|n| {
            format!("#if !__has_builtin({n})\nvoid {n}(void) {{ __builtin_trap(); }}\n#endif\n")
        })
        .collect();
    let cc = windows_cc(opts)?;
    let k = key(&format!("windows-stubs {cc}"), &source, opts);
    let path = objects.join(format!("{k}.o"));
    if crate::cache::hit(&path) {
        return Ok(Some(path));
    }
    let src = objects.join(format!(".stubs-{k}.{}.c", std::process::id()));
    let tmp = src.with_extension("o");
    write_atomic(&src, source.as_bytes())?;
    let mut cmd = Command::new(cc);
    cmd.args(["-w", "-ffunction-sections", "-c"]);
    cmd.arg(&src).arg("-o").arg(&tmp);
    let made = run_tool(&mut cmd, "compiling stand-ins for C libraries");
    let _ = std::fs::remove_file(&src);
    made?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        format!(
            "can't write {}: {}",
            path.display(),
            crate::drop::io_reason(&e)
        )
    })?;
    Ok(Some(path))
}

/// The WASI sysroot: `$RAIN_WASI_SYSROOT`, else Homebrew's `wasi-libc`.
fn wasi_sysroot() -> Result<PathBuf, String> {
    let p = std::env::var_os("RAIN_WASI_SYSROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/opt/homebrew/opt/wasi-libc/share/wasi-sysroot"));
    if p.is_dir() {
        Ok(p)
    } else {
        Err(format!(
            "no WASI sysroot at {}: install wasi-libc (`brew install wasi-libc`) or set RAIN_WASI_SYSROOT",
            p.display()
        ))
    }
}

/// compiler-rt's builtins for WASI: `$RAIN_WASI_BUILTINS`, else Homebrew's
/// `wasi-runtimes`, if there.
fn wasi_builtins() -> Option<PathBuf> {
    let p = std::env::var_os("RAIN_WASI_BUILTINS").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(
            "/opt/homebrew/opt/wasi-runtimes/share/wasi-runtimes/lib/wasm32-unknown-wasip1/libclang_rt.builtins.a",
        )
    });
    p.is_file().then_some(p)
}

/// The command whose builds say when they compile the standard library
/// (`rain dev`, `rain run`, ...), set by [`announce_std`].
static ANNOUNCE: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();
static ANNOUNCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes this process's builds print one line on stderr, `COMMAND:
/// compiling the standard library first ...`, the first time one has to
/// compile part of the standard library (a cold cache: no `rain setup`, a
/// new `rain`, or a trimmed cache), so a slower first build doesn't look
/// stuck. `rain dev` always asks for it; `rain run`, `build` and `test`
/// only when stderr is a terminal, so scripts see the same output.
pub fn announce_std(command: &'static str) {
    let _ = ANNOUNCE.set(command);
}

/// Prints [`announce_std`]'s line if a job of the core library or a
/// standard drop has no object in the cache.
fn announce_cold_std(
    mir: &rain_mir::Program,
    jobs: &[&codegen::Unit],
    known: &[Option<PathBuf>],
    test_drops: &[usize],
) {
    let Some(command) = ANNOUNCE.get() else {
        return;
    };
    let cold = jobs.iter().zip(known).any(|(u, k)| {
        let name = &mir.drops[u.drop].name;
        k.is_none()
            && u.drop != 0
            && !test_drops.contains(&u.drop)
            && (name == "core" || crate::core::is_std_drop(name))
    });
    if cold && !ANNOUNCED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!("{command}: compiling the standard library first (it's cached after this)");
    }
}

/// Why a build attempt stopped.
enum Fail {
    /// A cache entry it looked up was removed before it was used (a trim
    /// ran meanwhile): building again makes it anew.
    Vanished,
    Error(String),
}

impl From<String> for Fail {
    fn from(e: String) -> Fail {
        Fail::Error(e)
    }
}

/// Whether an I/O error means something that was there is gone.
fn gone(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound
}

#[allow(clippy::too_many_arguments)]
fn build_inner(
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    map: &SourceMap,
    output: &Path,
    opts: &codegen::Options,
    test_drops: &[usize],
    kind: Kind,
    pin: Option<&Path>,
) -> Result<Report, String> {
    // A trim may remove an object or library between the lookup that found
    // it and the link that uses it (docs/cache.md, "Safety"): the next
    // attempt finds it missing and makes it again.
    for _ in 0..3 {
        match build_once(hir, mir, map, output, opts, test_drops, kind, pin) {
            Ok(r) => return Ok(r),
            Err(Fail::Error(e)) => return Err(e),
            Err(Fail::Vanished) => {
                crate::timing_note("cache entries were removed during the build; building again")
            }
        }
    }
    Err(format!(
        "building {}: cache entries kept disappearing while it was built (is something deleting {}?)",
        output.display(),
        cache_dir().display()
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_once(
    hir: &rain_hir::Program,
    mir: &rain_mir::Program,
    map: &SourceMap,
    output: &Path,
    opts: &codegen::Options,
    test_drops: &[usize],
    kind: Kind,
    pin: Option<&Path>,
) -> Result<Report, Fail> {
    let start = std::time::Instant::now();
    // The drops built from source with relative panic sites, where an edit
    // to one function changes only its part: cut into small parts.
    let fine: Vec<usize> = if opts.dev && opts.relative_sites {
        std::iter::once(0)
            .chain(test_drops.iter().copied())
            .collect()
    } else {
        Vec::new()
    };
    let mut units = codegen::test_units(mir, map, test_drops, &fine);
    for u in &mut units {
        u.dev = opts.dev;
        u.inspect = opts.dev && opts.inspect;
        // Only for the drops built from source here: a library's objects
        // (the standard library's above all) are shared with builds whose
        // sites aren't relative, and its files don't move.
        u.relative_sites =
            opts.dev && opts.relative_sites && (u.drop == 0 || test_drops.contains(&u.drop));
        // WASM has no unwinding: a panic ends the module (SPEC §7). Nor has
        // Windows yet.
        u.panic_abort = opts.panic_abort || matches!(kind, Kind::Wasm | Kind::Windows);
    }
    if kind == Kind::Wasm {
        for u in &mut units {
            u.ptr_size = 4;
        }
    }
    let objects_dir = cache_dir().join("objects");
    // A library's key includes the compiler build, so only this build can
    // use it: it goes in this build's folder (docs/cache.md).
    let libs_dir = cache_dir().join("libs").join(crate::cache::identity());
    let mut memo = BTreeMap::new();
    // Which drops come from a library built before, and which units must
    // be made (or found in the cache).
    let mut from_library = BTreeMap::new();
    let mut meta_paths = BTreeMap::new();
    let mut jobs: Vec<&codegen::Unit> = Vec::new();
    for d in 0..mir.drops.len() {
        let name = &mir.drops[d].name;
        let meta_path = (d != 0 && !test_drops.contains(&d)).then(|| {
            let k = drop_key(mir, map, d, opts, &mut memo);
            libs_dir.join(format!("{name}-{k}.json"))
        });
        if let Some(meta) = meta_path.as_ref().and_then(|p| read_library(p)) {
            from_library.insert(d, meta);
            continue;
        }
        if let Some(p) = meta_path {
            meta_paths.insert(d, p);
        }
        jobs.extend(units.iter().filter(|u| u.drop == d));
    }
    crate::timing("units and library keys", start.elapsed());
    let start = std::time::Instant::now();
    // Each unit's pre-key, and what the cache remembers for it: a unit
    // whose object it knows needs no IR (crate::unit_keys).
    let keyer = crate::unit_keys::Keyer::new(mir, map);
    let mut order: Vec<usize> = (0..jobs.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(codegen::unit_weight(mir, jobs[i])));
    let (pres, _) = parallel_objects(
        &jobs,
        &order,
        || Ok(PathBuf::new()),
        |u| Ok(keyer.key(u, opts)),
    );
    let pres: Vec<String> = pres.into_iter().collect::<Result<_, _>>()?;
    let mut records: Vec<Option<crate::unit_keys::Record>> =
        pres.iter().map(|p| crate::unit_keys::read(p)).collect();
    crate::timing("unit pre-keys", start.elapsed());
    let start = std::time::Instant::now();
    // The program's own drop: its functions that only their unit calls
    // get internal linkage (`codegen::internalize`), which needs every one
    // of the drop's units' mentions of the others first (from their IR, or
    // remembered under their pre-keys), and the IR of a test build's test
    // drop (`test/`), whose tests call the drop's functions. Not for
    // libraries, whose callers are elsewhere, or dev builds, whose patches
    // may call anything.
    let own: Vec<usize> = (0..jobs.len())
        .filter(|&i| jobs[i].drop == 0 || test_drops.contains(&jobs[i].drop))
        .collect();
    let internalizing = kind != Kind::Library && !opts.dev;
    let mut own_ir: BTreeMap<&str, String> = BTreeMap::new();
    let mut internal: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut mentioned: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    if internalizing {
        let unknown: Vec<&codegen::Unit> = own
            .iter()
            .filter(|&&i| records[i].is_none())
            .map(|&i| jobs[i])
            .collect();
        let mut unknown_order: Vec<usize> = (0..unknown.len()).collect();
        unknown_order.sort_by_key(|&i| std::cmp::Reverse(codegen::unit_weight(mir, unknown[i])));
        let (irs, _) = parallel_objects(
            &unknown,
            &unknown_order,
            || Ok(PathBuf::new()),
            |u| {
                let started = std::time::Instant::now();
                let ir = codegen::unit_ir(mir, map, u, &units);
                add_unit_time(0, started.elapsed());
                Ok(ir)
            },
        );
        for (u, ir) in unknown.iter().zip(irs) {
            own_ir.insert(&u.name, ir?);
        }
        let mentions: Vec<std::collections::BTreeSet<String>> = own
            .iter()
            .map(|&i| match &records[i] {
                Some(r) => r.mentions.iter().cloned().collect(),
                None => codegen::mentions(&own_ir[jobs[i].name.as_str()]),
            })
            .collect();
        let own_units: Vec<&codegen::Unit> = own.iter().map(|&i| jobs[i]).collect();
        let sets = codegen::internal_sets(mir, &own_units, &mentions);
        for ((&i, set), m) in own.iter().zip(sets).zip(mentions) {
            internal.insert(i, set);
            mentioned.insert(i, m.into_iter().collect());
        }
    }
    // Each job's object, if its pre-key's record knows it.
    let index_of: BTreeMap<&str, usize> = jobs
        .iter()
        .enumerate()
        .map(|(i, u)| (u.name.as_str(), i))
        .collect();
    let known: Vec<Option<PathBuf>> = (0..jobs.len())
        .map(|i| {
            let ih = internal
                .get(&i)
                .map_or(String::new(), |s| crate::unit_keys::internal_hash(s));
            let k = records[i].as_ref()?.objects.get(&ih)?;
            let path = objects_dir.join(format!("{k}.o"));
            crate::cache::hit(&path).then_some(path)
        })
        .collect();
    announce_cold_std(mir, &jobs, &known, test_drops);
    let verify = crate::unit_keys::verify();
    // Compile them, and the runtime, on one thread per core; the results
    // keep the units' order, so the link and the report don't change.
    // Heaviest first: the last unit to start shouldn't be a big one that
    // then runs alone (gen20000's `main` is a tenth of its work).
    let (results, runtime) = parallel_objects(
        &jobs,
        &order,
        || {
            if kind == Kind::WindowsObjects {
                // No runtime to compile: the build stops before the link.
                return Ok(PathBuf::new());
            }
            runtime_object(opts, kind, !test_drops.is_empty())
        },
        |u| {
            let i = index_of[u.name.as_str()];
            let ir = |own_ir: Option<&String>| -> String {
                let mut ir = match own_ir {
                    Some(ir) => ir.clone(),
                    None => {
                        let started = std::time::Instant::now();
                        let ir = codegen::unit_ir(mir, map, u, &units);
                        add_unit_time(0, started.elapsed());
                        ir
                    }
                };
                if let Some(set) = internal.get(&i) {
                    codegen::apply_internal(&mut ir, set);
                }
                ir
            };
            if let Some(path) = &known[i] {
                UNIT_TIMES[10].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if verify {
                    let ir = ir(own_ir.get(u.name.as_str()));
                    let k = key("unit", &ir, opts);
                    let want = path.file_stem().map(|s| s.to_string_lossy().into_owned());
                    assert_eq!(
                        Some(k),
                        want,
                        "unit `{}`: its pre-key's object isn't what its IR compiles to (a pre-key input is missing: crate::unit_keys)",
                        u.name
                    );
                }
                UNIT_TIMES[8].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Ok((path.clone(), false));
            }
            let ir = ir(own_ir.get(u.name.as_str()));
            unit_object(mir, map, u, &units, opts, Some(&ir))
        },
    );
    // Remember what was learned for each pre-key.
    for (i, r) in results.iter().enumerate() {
        let Ok((path, _)) = r else { continue };
        if known[i].is_some() {
            continue;
        }
        let Some(k) = path.file_stem().map(|s| s.to_string_lossy().into_owned()) else {
            continue;
        };
        let rec = records[i].get_or_insert_with(Default::default);
        if let Some(m) = mentioned.remove(&i) {
            rec.mentions = m;
        }
        let ih = internal
            .get(&i)
            .map_or(String::new(), |s| crate::unit_keys::internal_hash(s));
        rec.objects.insert(ih, k);
        crate::unit_keys::write(&pres[i], rec);
    }
    crate::timing("IR and objects", start.elapsed());
    report_unit_times(jobs_count().min(jobs.len()).max(1));
    let mut results = results.into_iter();
    let mut objects = Vec::new();
    let mut report = Report {
        units: Vec::new(),
        output_hash: None,
    };
    for d in 0..mir.drops.len() {
        let name = mir.drops[d].name.clone();
        if let Some(meta) = from_library.remove(&d) {
            for (unit, obj) in meta {
                report.units.push(UnitReport {
                    name: unit,
                    drop: name.clone(),
                    compiled: false,
                    from_library: true,
                });
                objects.push(objects_dir.join(obj));
            }
            continue;
        }
        let mut listed = Vec::new();
        for unit in units.iter().filter(|u| u.drop == d) {
            let (path, compiled) = results.next().expect("one result per unit")?;
            report.units.push(UnitReport {
                name: unit.name.clone(),
                drop: name.clone(),
                compiled,
                from_library: false,
            });
            listed.push((
                unit.name.clone(),
                path.file_name()
                    .expect("object name")
                    .to_string_lossy()
                    .into_owned(),
            ));
            objects.push(path);
        }
        if let Some(p) = meta_paths.remove(&d) {
            let meta = serde_json::json!({
                "version": 1,
                "drop": name,
                "units": listed.iter().map(|(u, o)| serde_json::json!({"name": u, "object": o})).collect::<Vec<_>>(),
                "public": crate::interface::public_api(hir, mir, d),
            });
            let text = serde_json::to_string_pretty(&meta).expect("json");
            write_atomic(&p, text.as_bytes())?;
        }
    }
    if kind == Kind::WindowsObjects {
        runtime?;
        return Ok(report);
    }
    objects.push(runtime?);
    if kind == Kind::Windows {
        objects.extend(windows_c_stubs(mir, opts, &objects_dir)?);
    }
    if let Some(dir) = output.parent()
        && !dir.as_os_str().is_empty()
    {
        std::fs::create_dir_all(dir).map_err(|e| {
            format!(
                "can't create {}: {}",
                dir.display(),
                crate::drop::io_reason(&e)
            )
        })?;
    }
    // Link inside a private temporary directory, under the final file
    // name (the code signature on macOS records it), then rename: concurrent
    // builds of the same program never see a half-written binary.
    let name = output.file_name().unwrap_or(std::ffi::OsStr::new("out"));
    let parent = match output.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let staging = std::path::absolute(parent.join(format!(".rain-link-{}", std::process::id())))
        .map_err(|e| format!("bad output path: {e}"))?;
    // A new private folder: one left from a crashed build is removed if
    // it's ours, and one made by someone else (in a shared output folder)
    // makes `create` fail rather than be linked into (security review
    // 2026-10-30).
    let _ = std::fs::remove_dir_all(&staging);
    match std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700)
        .create(&staging)
    {
        Ok(()) => {}
        // The output's folder (`run/SLOT/` in the cache) went meanwhile.
        Err(e) if gone(&e) => return Err(Fail::Vanished),
        Err(e) => {
            return Err(Fail::Error(format!(
                "can't create {}: {}",
                staging.display(),
                crate::drop::io_reason(&e)
            )));
        }
    }
    let tmp = staging.join(name);
    // Link from inside the objects directory with relative names: Apple's
    // linker hashes input paths into the binary's UUID, so the cache's
    // location would otherwise change the output.
    let mut cmd = Command::new(linker(kind, opts)?);
    cmd.current_dir(&objects_dir).arg("-o").arg(&tmp);
    for o in &objects {
        cmd.arg(o.file_name().expect("object file name"));
    }
    if opts.sanitize_address {
        cmd.arg("-fsanitize=address");
    }
    match kind {
        Kind::Library => {
            cmd.arg("-shared");
            if cfg!(target_os = "macos") {
                cmd.arg(format!(
                    "-Wl,-install_name,@rpath/{}",
                    name.to_string_lossy()
                ));
            }
            // Only the `@[Export]` functions and `NAME_free_string` are
            // public, so the linker keeps them and what they reach, and
            // drops the rest of the runtime and std (decided 2026-10-26).
            let mut names: Vec<String> = hir.exports.iter().map(|e| e.name.clone()).collect();
            names.push(format!("{}_free_string", mir.drops[0].name));
            let list = export_list(&objects_dir, &names)?;
            if cfg!(target_os = "macos") {
                cmd.arg(format!("-Wl,-exported_symbols_list,{list}"));
                cmd.arg("-Wl,-dead_strip");
            } else {
                cmd.arg(format!("-Wl,--version-script={list}"));
                cmd.arg("-Wl,--gc-sections");
            }
        }
        Kind::WindowsObjects => unreachable!("returned before linking"),
        Kind::Windows => {
            // One file that needs only what every Windows has: MinGW's own
            // libraries go in it. The runtime makes the thread the program
            // runs on, with its own stack size.
            cmd.args(["-static", "-Wl,--gc-sections"]);
        }
        Kind::Wasm => {
            cmd.arg(format!("--target={WASM_TRIPLE}"));
            cmd.arg(format!("--sysroot={}", wasi_sysroot()?.display()));
            // Room for Rain's 10,000-deep calls.
            cmd.arg("-Wl,-z,stack-size=16777216");
            if let Some(b) = wasi_builtins() {
                cmd.arg(b);
            }
            // `@[Export]` functions are the module's exports, with what a
            // host needs to pass strings in and free those it gets back.
            if !hir.exports.is_empty() {
                for e in &hir.exports {
                    cmd.arg(format!("-Wl,--export={}", e.name));
                }
                let lib = &mir.drops[0].name;
                cmd.arg(format!("-Wl,--export={lib}_free_string"));
                cmd.args(["-Wl,--export=malloc", "-Wl,--export=free"]);
            }
        }
        Kind::Program if opts.dev => {
            // Keep everything, and let patches see it (docs/dev.md):
            // Mach-O executables export their symbols already.
            if !cfg!(target_os = "macos") {
                cmd.arg("-rdynamic");
            }
        }
        Kind::Program => {
            // Leave out code and data nothing uses: Mach-O
            // strips per symbol; ELF objects have a section per symbol.
            // And libraries nothing calls: a program that requires `http`
            // without using TLS doesn't load OpenSSL.
            if cfg!(target_os = "macos") {
                cmd.args(["-Wl,-dead_strip", "-Wl,-dead_strip_dylibs"]);
            } else {
                cmd.args(["-Wl,--gc-sections", "-Wl,--as-needed"]);
            }
        }
    }
    // A WASM module calls no C (E0910), so it links no `@[Link]` library,
    // even of a drop it requires (`http` binds OpenSSL through `tls`).
    // Nor does a Windows program link the standard drops' libraries; its
    // own drops' it does, and their `-L` folders.
    if kind == Kind::Windows {
        for flags in &mir.link_flags {
            cmd.args(flags.split_whitespace());
        }
        for (d, _, lib) in &mir.link_uses {
            if !crate::target_check::is_c_drop(&mir.drops[*d].name) {
                cmd.arg(format!("-l{lib}"));
            }
        }
    } else if kind != Kind::Wasm {
        for flags in &mir.link_flags {
            cmd.args(flags.split_whitespace());
        }
        for lib in &mir.links {
            cmd.arg(format!("-l{lib}"));
        }
    }
    if kind == Kind::Wasm {
        cmd.arg("-lm");
    } else if kind == Kind::Windows {
        cmd.args(["-lm", "-lbcrypt", "-lntdll"]);
    } else {
        cmd.args(["-lm", "-lpthread"]);
    }
    // The same link as the one that wrote `output`, which is as it left
    // it: nothing to do (an edit that only moved functions, or changed
    // only a test binary's `main`, compiles nothing).
    let record = LinkRecord::new(&cmd, &tmp, output);
    let before = std::fs::metadata(output).ok();
    if let Some(r) = record.as_ref().filter(|r| r.unchanged(output)) {
        let _ = std::fs::remove_dir_all(&staging);
        if let Some(pin) = pin {
            // Pinned only if it's still the file the record describes:
            // another build may have replaced it since.
            let _ = std::fs::remove_file(pin);
            let pinned = std::fs::hard_link(output, pin).is_ok()
                && same_file(before.as_ref(), std::fs::metadata(pin).ok().as_ref());
            if !pinned {
                let _ = std::fs::remove_file(pin);
                return Err(Fail::Vanished);
            }
        }
        crate::timing_note("link skipped: its inputs and output are as the last link left them");
        // Hashed, then checked again: a file another build renamed over
        // the output while it was read isn't the one the record names.
        report.output_hash = file_hash(output).filter(|_| r.unchanged(output));
        return Ok(report);
    }
    if crate::cache::vanish("objects") {
        for o in &objects {
            let _ = std::fs::remove_file(o);
        }
    }
    let start = std::time::Instant::now();
    let mut link_stamp = None;
    let linked = if matches!(kind, Kind::Wasm | Kind::Windows) {
        run_tool(&mut cmd, "linking")
    } else {
        run_link(&mut cmd, "linking")
    };
    // An object that went since it was looked up: build again.
    if linked.is_err() && objects.iter().any(|o| !o.exists()) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(Fail::Vanished);
    }
    if linked.is_ok() {
        // The staging folder is private, so what's hashed here is what
        // this build linked, whatever another build renames over the
        // output afterwards.
        report.output_hash = file_hash(&tmp);
        link_stamp = LinkRecord::stamp(&tmp);
    }
    if linked.is_ok()
        && let Some(pin) = pin
    {
        let _ = std::fs::remove_file(pin);
        if let Err(e) = std::fs::hard_link(&tmp, pin) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(if gone(&e) {
                Fail::Vanished
            } else {
                Fail::Error(format!("can't write {}: {e}", pin.display()))
            });
        }
    }
    let linked = linked.and_then(|()| match std::fs::rename(&tmp, output) {
        Ok(()) => Ok(()),
        Err(e) if gone(&e) => Err(String::new()),
        Err(e) => Err(format!(
            "can't write {}: {}",
            output.display(),
            crate::drop::io_reason(&e)
        )),
    });
    crate::timing("link", start.elapsed());
    let _ = std::fs::remove_dir_all(&staging);
    match linked {
        Ok(()) => {}
        Err(e) if e.is_empty() => return Err(Fail::Vanished),
        Err(e) => return Err(Fail::Error(e)),
    }
    if let (Some(r), Some(stamp)) = (record, link_stamp) {
        r.save(&stamp);
    }
    Ok(report)
}

/// Whether two looks at a path found the same file (device, inode, size and
/// modification time).
fn same_file(a: Option<&std::fs::Metadata>, b: Option<&std::fs::Metadata>) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (a, b) {
        (Some(a), Some(b)) => {
            a.dev() == b.dev()
                && a.ino() == b.ino()
                && a.len() == b.len()
                && a.modified().ok() == b.modified().ok()
        }
        _ => false,
    }
}

/// What the last link of an output was: a hash of its command (the
/// linker, its arguments and the output's name; the objects are named by
/// their contents' key) and the output's size and modification time when
/// it was written. Kept in the cache under a hash of the output's path.
struct LinkRecord {
    file: PathBuf,
    inputs: String,
}

impl LinkRecord {
    /// The record for linking `output` with `cmd`, which writes `tmp`.
    fn new(cmd: &Command, tmp: &Path, output: &Path) -> Option<LinkRecord> {
        let abs = std::path::absolute(output).ok()?;
        let mut h = Sha256::new();
        h.update(cmd.get_program().as_encoded_bytes());
        for a in cmd.get_args() {
            h.update([0]);
            if a == tmp.as_os_str() {
                h.update(output.file_name()?.as_encoded_bytes());
            } else {
                h.update(a.as_encoded_bytes());
            }
        }
        let mut p = Sha256::new();
        p.update(abs.as_os_str().as_encoded_bytes());
        Some(LinkRecord {
            file: cache_dir().join("links").join(&hex(&p.finalize())[..32]),
            inputs: hex(&h.finalize()),
        })
    }

    /// The output's size and modification time, as the record keeps them.
    fn stamp(output: &Path) -> Option<String> {
        let m = std::fs::metadata(output).ok()?;
        let t = m
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        Some(format!("{} {}", m.len(), t.as_nanos()))
    }

    /// Whether the last link of the output was this one, and the output
    /// is still what it wrote.
    fn unchanged(&self, output: &Path) -> bool {
        let Some(stamp) = Self::stamp(output) else {
            return false;
        };
        let same = std::fs::read_to_string(&self.file)
            .is_ok_and(|t| t == format!("{}\n{stamp}\n", self.inputs));
        if same {
            crate::cache::used(&self.file);
        }
        same
    }

    /// Records the link, with the stamp of the file it wrote, taken in
    /// staging (a rename keeps size and modification time), so a binary
    /// another build renamed over the output isn't recorded as this one's.
    fn save(&self, stamp: &str) {
        let _ = write_atomic(&self.file, format!("{}\n{stamp}\n", self.inputs).as_bytes());
    }
}
