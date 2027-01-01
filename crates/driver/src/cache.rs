//! The cache's housekeeping (docs/cache.md): which folders and files Rain
//! writes in the cache directory, when each entry was last used, which
//! compiler build an entry belongs to, and trimming what's no longer needed.
//!
//! - **Last used.** A lookup that finds an entry sets its modification time
//!   to now when it's older than [`REFRESH`], so a hit writes at most once
//!   an hour per entry ([`hit`], [`used`]).
//! - **Compiler builds.** Each build of the compiler has an identity
//!   ([`identity`]: a hash of its version and of what it was built from),
//!   and `ids/ID` records when it last ran. Entries only
//!   that build can use (a drop's library, `rain check`'s records) live under
//!   `FOLDER/ID/`, so they can go once it hasn't run for [`GONE_AFTER`].
//! - **Trimming.** [`KINDS`] lists every folder and file name Rain writes,
//!   with who owns them; anything else is left alone. Entries are removed by
//!   renaming them into `trash/` first, under a lock, and never when they
//!   changed in the last [`MIN_AGE`]. Readers treat a missing entry as a miss.
//!
//! A new kind of entry joins the rules with one line in [`KINDS`].

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

/// A hit marks an entry used (sets its modification time to now) only when
/// it was last marked longer ago than this, so most hits only read.
pub const REFRESH: Duration = Duration::from_secs(HOUR);
/// Nothing modified more recently than this is removed, whatever the rule:
/// twice [`REFRESH`], so an entry used in the last hour (which a hit marked
/// within the hour before it) always stays.
pub const MIN_AGE: Duration = Duration::from_secs(2 * HOUR);
/// The age rule's default: entries unused for this long go.
pub const MAX_AGE_DAYS: f64 = 5.0;
/// Entries only one compiler build can use go once it hasn't run for this
/// long.
pub const GONE_AFTER: Duration = Duration::from_secs(DAY);
/// Automatic trims run at most this often.
pub const AUTO_EVERY: Duration = Duration::from_secs(DAY);
/// The environment variable that turns automatic trims off (`0`).
pub const AUTO_VAR: &str = "RAIN_CACHE_AUTO_TRIM";

/// Who an entry belongs to, which decides the rules that remove it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Owner {
    /// Any compiler build may use it: it goes when unused for the age.
    Shared,
    /// Only the compiler build that wrote it can use it (its key or its
    /// contents name that build): kept under `FOLDER/ID/`, and it goes when
    /// that build hasn't run for [`GONE_AFTER`], or unused for the age.
    /// Entries written before identities (straight in `FOLDER/`) are
    /// shared ones.
    Compiler,
    /// A process's working folder, named by its process id: it goes once
    /// the process is gone, and never while it runs.
    Process,
    /// What a trim moved aside: always removed.
    Trash,
}

/// A folder of the cache and the entries Rain writes there.
pub struct Kind {
    /// The folder, relative to the cache directory (`""` for the cache
    /// directory itself).
    pub folder: &'static str,
    /// What its entries are, for `rain cache`.
    pub about: &'static str,
    /// The names of its entries: `{hex}` stands for lowercase hex digits,
    /// `{n}` for decimal digits, `{name}` for a drop's name, `{any}` for
    /// anything; a trailing `/` means a folder (removed as a whole).
    pub names: &'static [&'static str],
    pub owner: Owner,
    /// Whether automatic trims remove them (`git/`'s aren't: losing them
    /// means fetching again, or a failed offline build).
    pub auto: bool,
}

/// Every kind of entry Rain writes in the cache. Anything in the cache
/// that isn't one of these (and none of the housekeeping files below) is
/// left alone.
pub const KINDS: &[Kind] = &[
    Kind {
        folder: "objects",
        about: "compiled units and the runtime",
        // `rt-{hex}/` holds the runtime's source; `rt-{hex}.c` is where
        // compilers before 2026-11-21 wrote it.
        names: &[
            "{hex}.o",
            "rt-{hex}.o",
            "rt-{hex}/",
            "rt-{hex}.c",
            "exports-{hex}.txt",
        ],
        owner: Owner::Shared,
        auto: true,
    },
    Kind {
        folder: "libs",
        about: "compiled drops' units and interfaces",
        names: &["{name}-{hex}.json"],
        owner: Owner::Compiler,
        auto: true,
    },
    Kind {
        folder: "check",
        about: "what rain check last saw in each project (its records were here before the store)",
        names: &[
            "{hex}.json",
            "{hex}.bodies",
            "{hex}-test.json",
            "{hex}-test.bodies",
        ],
        owner: Owner::Compiler,
        auto: true,
    },
    Kind {
        folder: "store",
        about: "the content store: rain check's records and saved bodies, by what they cover",
        names: &[
            "store.db",
            "store.db-wal",
            "store.db-shm",
            "store.db-journal",
        ],
        owner: Owner::Compiler,
        auto: true,
    },
    Kind {
        folder: "interfaces",
        about: "drops' interface files (declarations and checked bodies)",
        names: &["{name}-{hex}.json", "{name}-{hex}.bin"],
        owner: Owner::Compiler,
        auto: true,
    },
    Kind {
        folder: "units",
        about: "what each unit's pre-key compiled to (units known without IR)",
        names: &["{hex}.json"],
        owner: Owner::Compiler,
        auto: true,
    },
    Kind {
        folder: "run",
        about: "rain run's binaries",
        names: &["{hex}/"],
        owner: Owner::Shared,
        auto: true,
    },
    Kind {
        folder: "test",
        about: "rain test's binaries and results",
        names: &["{hex}/", "{hex}.json"],
        owner: Owner::Shared,
        auto: true,
    },
    Kind {
        folder: "index",
        about: "definition indexes and test results cached by hash (docs/index.md)",
        names: &["{hex}/"],
        owner: Owner::Shared,
        auto: true,
    },
    Kind {
        folder: "ripple",
        about: "rain ripple's lists: where each starts and its review marks (docs/ripple.md)",
        names: &["{hex}/"],
        owner: Owner::Shared,
        auto: false,
    },
    Kind {
        folder: "links",
        about: "the last link of each output",
        names: &["{hex}"],
        owner: Owner::Shared,
        auto: true,
    },
    Kind {
        folder: "builds",
        about: "the last build of each output",
        names: &["{hex}.json"],
        owner: Owner::Shared,
        auto: true,
    },
    Kind {
        folder: "triples",
        about: "C compilers' target triples",
        names: &["{hex}"],
        owner: Owner::Shared,
        auto: true,
    },
    Kind {
        folder: "ids",
        about: "compiler builds and when each last ran",
        names: &["{hex}"],
        owner: Owner::Shared,
        auto: true,
    },
    Kind {
        folder: "dev",
        about: "running rain dev sessions' builds",
        names: &["{n}/", "{hex}/"],
        owner: Owner::Process,
        auto: true,
    },
    Kind {
        folder: "",
        about: "running rain setup's programs",
        names: &["setup-{n}/"],
        owner: Owner::Process,
        auto: true,
    },
    Kind {
        folder: "git/repos",
        about: "git dependencies' clones",
        names: &["{any}/"],
        owner: Owner::Shared,
        auto: false,
    },
    Kind {
        folder: "git/checkouts",
        about: "git dependencies' files, per commit",
        names: &["{any}/"],
        owner: Owner::Shared,
        auto: false,
    },
    Kind {
        folder: "trash",
        about: "entries a trim is removing",
        names: &["{any}", "{any}/"],
        owner: Owner::Trash,
        auto: true,
    },
];

/// Partial writes, in any of [`KINDS`]' folders: a temporary file is only
/// in use while it's written, so one older than [`MIN_AGE`] was left by a
/// process that stopped.
const PARTIAL: &[&str] = &[
    ".{any}.tmp",
    ".rt-{hex}.{n}.o",
    "{hex}.tmp{n}",
    "{any}.{n}.tmp",
    "{any}.tmp/",
    ".rain-link-{n}/",
];

/// The housekeeping files in the cache directory itself.
const MARKER: &str = "last-trim";
const LOCK: &str = "trim.lock";

/// Whether `name` matches `pat` (see [`Kind::names`]).
fn matches(pat: &str, name: &str) -> bool {
    fn m(p: &[u8], s: &[u8]) -> bool {
        let Some((&first, rest)) = p.split_first() else {
            return s.is_empty();
        };
        if first != b'{' {
            return s.first() == Some(&first) && m(rest, &s[1..]);
        }
        let end = p.iter().position(|&c| c == b'}').expect("closed pattern");
        let class = &p[1..end];
        let rest = &p[end + 1..];
        let ok = |c: u8| match class {
            b"hex" => c.is_ascii_digit() || (b'a'..=b'f').contains(&c),
            b"n" => c.is_ascii_digit(),
            b"name" => c.is_ascii_alphanumeric() || c == b'_',
            _ => c != b'/',
        };
        let mut i = 0;
        while i < s.len() && ok(s[i]) {
            i += 1;
            if m(rest, &s[i..]) {
                return true;
            }
        }
        false
    }
    m(pat.as_bytes(), name.as_bytes())
}

/// Whether `name` (a folder when `dir`) matches one of `pats`.
fn matches_any(pats: &[&str], name: &str, dir: bool) -> bool {
    pats.iter().any(|p| match p.strip_suffix('/') {
        Some(p) => dir && matches(p, name),
        None => !dir && matches(p, name),
    })
}

// ---------------------------------------------------------------------------
// Last used, and compiler identities.

/// Set by `rain cache` (status and `trim`): no entry is marked used, no
/// identity recorded and no automatic trim started, so reporting on a
/// cache never changes it.
static READ_ONLY: AtomicBool = AtomicBool::new(false);

/// Makes this process leave the cache as it is (see [`READ_ONLY`]).
pub fn read_only() {
    READ_ONLY.store(true, Ordering::Relaxed);
}

fn age(now: SystemTime, t: SystemTime) -> Duration {
    now.duration_since(t).unwrap_or(Duration::ZERO)
}

/// Whether `path` is in the cache, marking it used if so: a lookup that
/// finds an entry calls this instead of `exists`.
pub fn hit(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(m) => {
            mark(path, &m);
            true
        }
        Err(_) => false,
    }
}

/// Marks `path` (a file or a folder) used, if it's there.
pub fn used(path: &Path) {
    if let Ok(m) = std::fs::metadata(path) {
        mark(path, &m);
    }
}

/// Sets `path`'s modification time to now if it was last set longer ago
/// than [`REFRESH`]. A file is opened read-only for it (a binary that's
/// running can't be opened for writing on Linux); errors are ignored, since
/// a missed mark only makes the entry look older.
fn mark(path: &Path, m: &std::fs::Metadata) {
    if READ_ONLY.load(Ordering::Relaxed) {
        return;
    }
    let now = SystemTime::now();
    if m.modified().is_ok_and(|t| age(now, t) < REFRESH) {
        return;
    }
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.set_modified(now);
    }
}

/// Which compiler wrote a cache entry: its version and a hash of what it
/// was built from (its sources, the standard library and runtime it
/// embeds, `Cargo.lock`, the toolchain, target and profile; build.rs). A
/// compiler built from other code never trusts another's records; the
/// same source built again, or on another machine, has the same id and
/// keeps its caches (phase 1 of the plan for Rain and agents; before, the
/// binary's size and modification time, which every rebuild changed).
pub fn compiler_id() -> &'static str {
    concat!(env!("CARGO_PKG_VERSION"), " ", env!("RAIN_COMPILER_SOURCE"))
}

/// This compiler build's identity: a short hash of [`compiler_id`], the
/// folder its own entries go in (`libs/ID/`, `check/ID/`) and the name of
/// its record in `ids/`.
pub fn identity() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| hex(&Sha256::digest(compiler_id().as_bytes()))[..16].to_string())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// When this process last recorded that its compiler build ran (seconds
/// since the epoch).
static BEAT: AtomicU64 = AtomicU64::new(0);

/// Records, at most once an hour per process, that this compiler build ran:
/// `ids/ID` holds its id and path, and its modification time is when it
/// last ran. Called on every use of the cache directory (it's one clock
/// read when not due).
pub fn beat(cache: &Path) {
    if READ_ONLY.load(Ordering::Relaxed) {
        return;
    }
    let now = SystemTime::now();
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let last = BEAT.load(Ordering::Relaxed);
    if last != 0 && secs.saturating_sub(last) < REFRESH.as_secs() {
        return;
    }
    if BEAT
        .compare_exchange(last, secs, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let file = cache.join("ids").join(identity());
    match std::fs::metadata(&file) {
        Ok(m) => mark(&file, &m),
        Err(_) => {
            let exe = std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_default();
            let _ = write_atomic(&file, format!("{}\n{exe}\n", compiler_id()).as_bytes());
        }
    }
}

/// Writes `path` atomically (a temporary file, then a rename), making its
/// folder if needed, and once more if a trim removed the folder meanwhile.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().expect("cache paths have a parent");
    // Unique per process and per write: several threads may write.
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let mut tries = 0;
    loop {
        let n = WRITES.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(
            ".{}.{}.{n}.tmp",
            path.file_name().and_then(|n| n.to_str()).unwrap_or("out"),
            std::process::id()
        ));
        let r = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&tmp, bytes))
            .and_then(|()| std::fs::rename(&tmp, path));
        match r {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && tries < 2 => tries += 1,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            Ok(()) => return Ok(()),
        }
    }
}

/// Called once per process when it first uses the cache directory: records
/// the compiler build, and starts an automatic trim when one is due.
pub fn started(cache: &Path) {
    if READ_ONLY.load(Ordering::Relaxed) {
        return;
    }
    beat(cache);
    if auto_enabled() {
        auto_trim(cache);
    }
}

/// Whether automatic trims are on ([`AUTO_VAR`] isn't `0`, `off`, `false`
/// or `no`).
pub fn auto_enabled() -> bool {
    !std::env::var(AUTO_VAR).is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// Starts a trim in the background when the last one was more than
/// [`AUTO_EVERY`] ago: one stat of the marker when it isn't due. A cache
/// without a marker gets one, and its first automatic trim a day later.
/// The marker is set to now before the trim starts, so the other commands
/// running at the same time don't start one too.
fn auto_trim(cache: &Path) {
    let marker = cache.join(MARKER);
    let m = match std::fs::metadata(&marker) {
        Ok(m) => m,
        Err(_) => {
            let _ = write_atomic(&marker, b"{\"version\":1,\"trimmed\":false}\n");
            return;
        }
    };
    let now = SystemTime::now();
    if m.modified().is_ok_and(|t| age(now, t) < AUTO_EVERY) {
        return;
    }
    let Ok(f) = std::fs::File::open(&marker) else {
        return;
    };
    if f.set_modified(now).is_err() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    // Through `sh … &`, so the trim isn't this process's child: `rain run`
    // becomes the program, which may wait for any child of its own.
    let _ = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("\"$0\" cache trim --auto </dev/null >/dev/null 2>&1 &")
        .arg(exe)
        .env("RAIN_CACHE_DIR", cache)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

// ---------------------------------------------------------------------------
// Finding entries.

/// Why a trim removes an entry.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Rule {
    /// A partial write, a process's folder after it ended, or trash.
    Leftover,
    /// Only a compiler build that hasn't run for [`GONE_AFTER`] could use it.
    Compiler,
    /// Unused for the age.
    Age,
    /// The oldest, to bring the cache under `--max-size`.
    Size,
}

impl Rule {
    pub const ALL: [Rule; 4] = [Rule::Leftover, Rule::Compiler, Rule::Age, Rule::Size];

    pub fn name(self) -> &'static str {
        match self {
            Rule::Leftover => "leftover",
            Rule::Compiler => "compiler",
            Rule::Age => "age",
            Rule::Size => "size",
        }
    }
}

/// One entry of the cache.
#[derive(Debug)]
pub struct Entry {
    /// Its kind (an index into [`KINDS`]).
    pub kind: usize,
    pub path: PathBuf,
    /// Bytes on disk (a folder's, all of it).
    pub size: u64,
    pub modified: SystemTime,
    /// A partial write.
    pub partial: bool,
    /// The compiler build it belongs to, for [`Owner::Compiler`] entries
    /// under `FOLDER/ID/`.
    pub owner: Option<String>,
    /// The rule that removes it, once decided.
    pub rule: Option<Rule>,
}

/// What's in a cache directory.
pub struct Scan {
    pub entries: Vec<Entry>,
    /// Things Rain didn't write, at the top or in its folders (path
    /// relative to the cache, size), left alone.
    pub other: Vec<(String, u64)>,
    /// Compiler builds with a record in `ids/`: identity and when it last ran.
    pub ids: BTreeMap<String, SystemTime>,
    /// Identity folders (`libs/ID/`, `check/ID/`).
    pub id_dirs: Vec<PathBuf>,
}

/// Bytes on disk under `path`, not following links.
fn disk_size(path: &Path, m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut n = m.blocks() * 512;
    if m.is_dir()
        && let Ok(rd) = std::fs::read_dir(path)
    {
        for e in rd.flatten() {
            if let Ok(em) = e.metadata() {
                n += disk_size(&e.path(), &em);
            }
        }
    }
    n
}

/// Lists every entry of the cache at `cache`. Only reads.
pub fn scan(cache: &Path) -> Scan {
    let mut s = Scan {
        entries: Vec::new(),
        other: Vec::new(),
        ids: BTreeMap::new(),
        id_dirs: Vec::new(),
    };
    for (k, kind) in KINDS.iter().enumerate() {
        let dir = cache.join(kind.folder);
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut names: Vec<(String, std::fs::Metadata)> = rd
            .flatten()
            .filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?)))
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, m) in names {
            let path = dir.join(&name);
            if kind.folder.is_empty() {
                // The cache directory itself: only `setup-PID` folders are
                // this kind's; the rest are other kinds' folders, the
                // housekeeping files, or not Rain's.
                if matches_any(kind.names, &name, m.is_dir()) {
                    s.add(k, path, &m, false, None);
                } else if !is_known_top(&name) {
                    let size = disk_size(&path, &m);
                    s.other.push((name, size));
                }
                continue;
            }
            if kind.owner == Owner::Compiler
                && m.is_dir()
                && name.len() == 16
                && matches("{hex}", &name)
            {
                s.id_dirs.push(path.clone());
                scan_id_dir(&mut s, k, &path, &name);
                continue;
            }
            s.classify(k, &path, &name, &m, None, cache);
        }
    }
    if let Ok(rd) = std::fs::read_dir(cache.join("ids")) {
        for e in rd.flatten() {
            if let (Ok(name), Ok(m)) = (e.file_name().into_string(), e.metadata())
                && matches("{hex}", &name)
                && let Ok(t) = m.modified()
            {
                s.ids.insert(name, t);
            }
        }
    }
    s.other.sort();
    s
}

fn scan_id_dir(s: &mut Scan, k: usize, dir: &Path, id: &str) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<(String, std::fs::Metadata)> = rd
        .flatten()
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?)))
        .collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    let base = dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(dir)
        .to_path_buf();
    for (name, m) in names {
        s.classify(k, &dir.join(&name), &name, &m, Some(id), &base);
    }
}

/// The top-level names that belong to Rain: the kinds' folders and the
/// housekeeping files.
fn is_known_top(name: &str) -> bool {
    name == MARKER
        || name == LOCK
        || name == "git"
        || KINDS
            .iter()
            .any(|k| !k.folder.is_empty() && k.folder.split('/').next() == Some(name))
}

impl Scan {
    fn classify(
        &mut self,
        k: usize,
        path: &Path,
        name: &str,
        m: &std::fs::Metadata,
        owner: Option<&str>,
        cache: &Path,
    ) {
        let kind = &KINDS[k];
        let dir = m.is_dir();
        if kind.owner != Owner::Trash && matches_any(PARTIAL, name, dir) {
            self.add(k, path.to_path_buf(), m, true, owner);
        } else if matches_any(kind.names, name, dir) {
            self.add(k, path.to_path_buf(), m, false, owner);
        } else {
            let rel = path.strip_prefix(cache).unwrap_or(path);
            self.other
                .push((rel.display().to_string(), disk_size(path, m)));
        }
    }

    fn add(
        &mut self,
        k: usize,
        path: PathBuf,
        m: &std::fs::Metadata,
        partial: bool,
        owner: Option<&str>,
    ) {
        self.entries.push(Entry {
            kind: k,
            size: disk_size(&path, m),
            modified: m.modified().unwrap_or(UNIX_EPOCH),
            path,
            partial,
            owner: owner.map(str::to_string),
            rule: None,
        });
    }
}

// ---------------------------------------------------------------------------
// Deciding.

/// How a trim decides.
#[derive(Clone, Debug)]
pub struct Rules {
    /// Entries unused for this long go (the age rule).
    pub max_age: Duration,
    /// Then the least recently used, until the managed entries total at most
    /// this many bytes.
    pub max_size: Option<u64>,
    /// Also `git/`'s clones and checkouts (never in automatic trims).
    pub git: bool,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            max_age: days(MAX_AGE_DAYS),
            max_size: None,
            git: false,
        }
    }
}

/// A number of days as a duration (0 for a negative or odd number).
pub fn days(d: f64) -> Duration {
    Duration::try_from_secs_f64(d * DAY as f64).unwrap_or(Duration::ZERO)
}

/// Whether a compiler build is gone: it hasn't run for [`GONE_AFTER`], or
/// it has no record.
fn gone(ids: &BTreeMap<String, SystemTime>, id: &str, now: SystemTime) -> bool {
    ids.get(id).is_none_or(|&t| age(now, t) >= GONE_AFTER)
}

/// Whether the process a [`Owner::Process`] folder is named after still
/// runs. Folders named otherwise (a hash, from an older `rain dev`) belong
/// to none.
fn process_runs(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let digits = name.trim_start_matches("setup-");
    match digits.parse::<i32>() {
        Ok(pid) if pid as u32 == std::process::id() => true,
        Ok(pid) => crate::sys::process_exists(pid),
        Err(_) => false,
    }
}

/// Sets each entry's rule: what a trim with `rules` would remove at `now`.
pub fn decide(scan: &mut Scan, rules: &Rules, now: SystemTime) {
    let ids = scan.ids.clone();
    let mut kept = 0u64;
    for e in &mut scan.entries {
        let kind = &KINDS[e.kind];
        let a = age(now, e.modified);
        if kind.owner == Owner::Trash {
            e.rule = Some(Rule::Leftover);
            continue;
        }
        if !kind.auto && !rules.git {
            continue;
        }
        if a < MIN_AGE {
            kept += e.size;
            continue;
        }
        e.rule = if e.partial {
            Some(Rule::Leftover)
        } else if kind.owner == Owner::Process {
            (!process_runs(&e.path)).then_some(Rule::Leftover)
        } else if e.owner.as_deref().is_some_and(|id| gone(&ids, id, now)) {
            Some(Rule::Compiler)
        } else if a >= rules.max_age {
            Some(Rule::Age)
        } else {
            None
        };
        if e.rule.is_none() {
            kept += e.size;
        }
    }
    let Some(max) = rules.max_size else {
        return;
    };
    // The least recently used first, until what's left fits.
    let mut order: Vec<usize> = (0..scan.entries.len())
        .filter(|&i| {
            let e = &scan.entries[i];
            let kind = &KINDS[e.kind];
            e.rule.is_none()
                && (kind.auto || rules.git)
                && kind.owner != Owner::Process
                && age(now, e.modified) >= MIN_AGE
        })
        .collect();
    order.sort_by_key(|&i| (scan.entries[i].modified, scan.entries[i].path.clone()));
    for i in order {
        if kept <= max {
            break;
        }
        let e = &mut scan.entries[i];
        e.rule = Some(Rule::Size);
        kept -= e.size;
    }
}

/// Entries and bytes, per rule.
#[derive(Default, Clone, Copy)]
pub struct Tally {
    pub entries: u64,
    pub bytes: u64,
}

/// What a trim removes (or would), per rule.
pub fn tally(scan: &Scan) -> BTreeMap<Rule, Tally> {
    let mut t: BTreeMap<Rule, Tally> = Rule::ALL.iter().map(|&r| (r, Tally::default())).collect();
    for e in &scan.entries {
        if let Some(r) = e.rule {
            let x = t.get_mut(&r).expect("every rule");
            x.entries += 1;
            x.bytes += e.size;
        }
    }
    t
}

// ---------------------------------------------------------------------------
// Removing.

/// The trim lock: held while a trim removes entries, so two never race.
pub struct TrimLock(#[allow(dead_code)] std::fs::File);

impl TrimLock {
    /// Takes the lock, waiting for another trim when `wait`; `None` when
    /// it's held and not waiting, or the lock file can't be made.
    pub fn take(cache: &Path, wait: bool) -> Option<TrimLock> {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(cache.join(LOCK))
            .ok()?;
        let locked = if wait {
            f.lock().is_ok()
        } else {
            f.try_lock().is_ok()
        };
        locked.then_some(TrimLock(f))
    }
}

/// Removes the entries `decide` chose, holding the trim lock: each is
/// renamed into `trash/` (so a reader sees it either whole or gone), then
/// deleted. One modified since the scan (a build used it meanwhile) stays.
/// Returns what was removed, per rule.
pub fn remove(cache: &Path, scan: &mut Scan, _lock: &TrimLock) -> BTreeMap<Rule, Tally> {
    let trash = cache.join("trash");
    let _ = std::fs::create_dir_all(&trash);
    let mut n = 0u64;
    for e in &mut scan.entries {
        if e.rule.is_none() {
            continue;
        }
        if KINDS[e.kind].owner == Owner::Trash {
            delete(&e.path);
            continue;
        }
        let same = std::fs::symlink_metadata(&e.path)
            .ok()
            .and_then(|m| m.modified().ok())
            .is_some_and(|t| t == e.modified);
        if !same {
            e.rule = None;
            continue;
        }
        n += 1;
        let name = e.path.file_name().and_then(|s| s.to_str()).unwrap_or("x");
        let to = trash.join(format!("{}-{n}-{name}", std::process::id()));
        if std::fs::rename(&e.path, &to).is_err() {
            e.rule = None;
            continue;
        }
        delete(&to);
    }
    // Identity folders left empty by a build that's gone.
    let now = SystemTime::now();
    for d in &scan.id_dirs {
        let id = d.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if gone(&scan.ids, id, now) {
            let _ = std::fs::remove_dir(d);
        }
    }
    let _ = std::fs::remove_dir(&trash);
    tally(scan)
}

fn delete(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => {
            let _ = std::fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = std::fs::remove_file(path);
        }
        Err(_) => {}
    }
}

/// Records a finished trim in the marker (its modification time is when).
pub fn record_trim(cache: &Path, removed: &BTreeMap<Rule, Tally>, auto: bool) {
    let entries: u64 = removed.values().map(|t| t.entries).sum();
    let bytes: u64 = removed.values().map(|t| t.bytes).sum();
    let v = serde_json::json!({
        "version": 1,
        "trimmed": true,
        "auto": auto,
        "entries": entries,
        "bytes": bytes,
    });
    let _ = write_atomic(&cache.join(MARKER), format!("{v}\n").as_bytes());
}

/// The last trim: when the marker was set, and what it says (`None` when
/// there's no marker).
pub fn last_trim(cache: &Path) -> Option<(SystemTime, serde_json::Value)> {
    let file = cache.join(MARKER);
    let t = std::fs::metadata(&file).ok()?.modified().ok()?;
    let v = std::fs::read_to_string(&file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::Value::Null);
    Some((t, v))
}

// ---------------------------------------------------------------------------
// For tests of the readers: entries removed in the middle of a build.

/// In debug builds, `RAIN_TEST_CACHE_VANISH=WHAT,...` makes the step named
/// WHAT remove what it just looked up, once per process, as a trim running
/// at that moment would: `objects` (every object a link is about to use),
/// `run` (`rain run`'s binary before it starts), `test` (`rain test`'s
/// binary before it's pinned), `latest` (`rain test`'s binary replaced by
/// another file before its test servers start, as another run's build
/// would), `bodies` (the saved bodies, after the records were read).
/// Release builds ignore it.
pub fn vanish(what: &str) -> bool {
    if !cfg!(debug_assertions) {
        return false;
    }
    static DONE: std::sync::Mutex<BTreeSet<String>> = std::sync::Mutex::new(BTreeSet::new());
    let Ok(v) = std::env::var("RAIN_TEST_CACHE_VANISH") else {
        return false;
    };
    if !v.split(',').any(|w| w.trim() == what) {
        return false;
    }
    DONE.lock().expect("vanish set").insert(what.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The compiler's id is its version and a hash of what it was built
    /// from: nothing about its binary file, which every rebuild changes.
    #[test]
    fn compiler_id_is_what_it_was_built_from() {
        let (version, source) = compiler_id().split_once(' ').unwrap();
        assert_eq!(version, env!("CARGO_PKG_VERSION"));
        assert_eq!(source.len(), 32, "{source}");
        assert!(source.bytes().all(|b| b.is_ascii_hexdigit()), "{source}");
        assert_eq!(identity().len(), 16);
    }

    #[test]
    fn names_match_their_patterns() {
        assert!(matches("{hex}.o", "00ab12.o"));
        assert!(!matches("{hex}.o", "00AB12.o"));
        assert!(!matches("{hex}.o", "x.o"));
        assert!(matches("rt-{hex}.o", "rt-0a.o"));
        assert!(matches("{name}-{hex}.json", "option_parser-00ff.json"));
        assert!(!matches("{name}-{hex}.json", "-00ff.json"));
        assert!(matches(".{any}.tmp", ".abc.o.123.4.tmp"));
        assert!(matches("{any}.{n}.tmp", "0a.json.77.tmp"));
        assert!(matches("{hex}.tmp{n}", "0a.tmp77"));
        assert!(matches("setup-{n}", "setup-123"));
        assert!(!matches("setup-{n}", "setup-"));
        assert!(matches_any(&["{hex}/"], "0a", true));
        assert!(!matches_any(&["{hex}/"], "0a", false));
        assert!(!matches_any(&["{hex}"], "0a", true));
    }

    #[test]
    fn every_kind_is_registered_once() {
        let mut seen = BTreeSet::new();
        for k in KINDS {
            assert!(seen.insert(k.folder), "{} twice", k.folder);
            assert!(!k.names.is_empty());
        }
    }
}
