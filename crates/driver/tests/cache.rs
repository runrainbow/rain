//! The cache's housekeeping (docs/cache.md): last-used marks, `rain cache`,
//! trimming by each rule, automatic trims, and builds that keep working
//! while entries they use are removed.

mod tmp;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;

/// Runs `rain` in `dir` with its own cache and extra environment.
fn rain_env(args: &[&str], dir: &Path, cache: &Path, env: &[(&str, &str)]) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", cache)
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn rain(args: &[&str], dir: &Path, cache: &Path) -> Output {
    rain_env(args, dir, cache, &[])
}

/// A fresh directory with the given files (path, contents).
fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tmp::fresh(format!("cache/{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    no_group_write(&dir);
    dir
}

/// Takes group and other write off every folder under `dir`: `rain`
/// refuses a cache folder others may write to, and under a
/// umask of 002 (Ubuntu's default) the folders made here would be.
fn no_group_write(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(dir).unwrap().permissions().mode();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode & !0o022)).unwrap();
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            no_group_write(&e.path());
        }
    }
}

fn ok(out: &Output) {
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn json(out: &Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("not JSON: {}", String::from_utf8_lossy(&out.stdout)))
}

/// Sets `path`'s modification time to `secs` seconds ago.
fn age(path: &Path, secs: u64) {
    let t = SystemTime::now() - Duration::from_secs(secs);
    std::fs::File::open(path).unwrap().set_modified(t).unwrap();
}

/// [`age`] for `path` and everything under it.
fn age_all(path: &Path, secs: u64) {
    if path.is_dir() {
        for e in std::fs::read_dir(path).unwrap() {
            age_all(&e.unwrap().path(), secs);
        }
    }
    if path.exists() {
        age(path, secs);
    }
}

fn write(path: &Path, bytes: &[u8]) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // The folders up to this test's own, without group or other write
    // whatever the umask (see `no_group_write`).
    let root = tmp::root().join("cache");
    for a in path.parent().unwrap().ancestors() {
        if a == root || !a.starts_with(&root) {
            break;
        }
        let mode = std::fs::metadata(a).unwrap().permissions().mode();
        std::fs::set_permissions(a, std::fs::Permissions::from_mode(mode & !0o022)).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

/// Every path under `dir` with what a write would change: whether it's a
/// folder, its size and its modification time.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (bool, u64, SystemTime)> {
    let mut out = BTreeMap::new();
    fn walk(d: &Path, out: &mut BTreeMap<PathBuf, (bool, u64, SystemTime)>) {
        for e in std::fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            out.insert(p.clone(), (m.is_dir(), m.len(), m.modified().unwrap()));
            if m.is_dir() {
                walk(&p, out);
            }
        }
    }
    let m = std::fs::metadata(dir).unwrap();
    out.insert(dir.to_path_buf(), (true, 0, m.modified().unwrap()));
    walk(dir, &mut out);
    out
}

/// Every file under `dir`.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    snapshot(dir)
        .into_iter()
        .filter(|(_, (d, _, _))| !d)
        .map(|(p, _)| p)
        .collect()
}

fn modified(p: &Path) -> SystemTime {
    std::fs::metadata(p).unwrap().modified().unwrap()
}

const PROGRAM: &str = "def double(n : Int64) : Int64 = n * 2\n\nputs double(21)\n\n\
                       test \"double\" do\n  assert_eq(double(2), 4)\nend\n";

/// `rain cache` and `rain cache trim --dry-run` only read: nothing in the
/// cache changes, not even with entries to remove, an automatic trim due
/// and a compiler record missing.
#[test]
fn status_and_dry_runs_only_read() {
    let dir = scratch("read_only", &[("p.rn", PROGRAM)]);
    let cache = dir.join("cache");
    ok(&rain(&["run", "p.rn"], &dir, &cache));
    ok(&rain(&["test", "p.rn"], &dir, &cache));
    age_all(&cache.join("objects"), 6 * DAY);
    age_all(&cache.join("run"), 3 * HOUR);
    age(&cache.join("last-trim"), 2 * DAY);
    for f in files_under(&cache.join("ids")) {
        std::fs::remove_file(f).unwrap();
    }
    write(&cache.join("objects/.x.o.1.0.tmp"), b"partial");
    age(&cache.join("objects/.x.o.1.0.tmp"), 3 * HOUR);
    let before = snapshot(&cache);
    for args in [
        &["cache"][..],
        &["cache", "status"],
        &["cache", "--format=json"],
        &["cache", "status", "--format=json"],
        &["cache", "trim", "--dry-run"],
        &["cache", "trim", "--dry-run", "--format=json"],
        &["cache", "trim", "--dry-run", "--older-than", "0", "--git"],
        &["cache", "trim", "--dry-run", "--max-size", "1"],
    ] {
        let out = rain(args, &dir, &cache);
        ok(&out);
        assert_eq!(
            before,
            snapshot(&cache),
            "`rain {}` changed the cache",
            args.join(" ")
        );
    }
    // No automatic trim started in the background either.
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(before, snapshot(&cache));
    let v = json(&rain(
        &["cache", "trim", "--dry-run", "--format=json"],
        &dir,
        &cache,
    ));
    assert_eq!(v["dry_run"], true);
    assert!(v["would_free"]["rules"]["age"]["entries"].as_u64().unwrap() > 0);
    assert_eq!(v["would_free"]["rules"]["leftover"]["entries"], 1);
    let s = json(&rain(&["cache", "--format=json"], &dir, &cache));
    assert_eq!(s["version"], 1);
    assert_eq!(
        s["auto_trim_would_free"]["entries"],
        v["would_free"]["entries"]
    );
    let objects = s["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["folder"] == "objects")
        .unwrap();
    assert!(objects["entries"].as_u64().unwrap() > 10);
    let human = stdout(&rain(&["cache"], &dir, &cache));
    assert!(
        human.contains("an automatic trim now would free"),
        "{human}"
    );
}

/// A cache hit marks the entry used only when it was last marked over an
/// hour ago, so most hits only read.
#[test]
fn hits_mark_entries_at_most_hourly() {
    let dir = scratch("marks", &[("p.rn", PROGRAM)]);
    let cache = dir.join("cache");
    ok(&rain(&["build", "p.rn", "-o", "one/p"], &dir, &cache));
    let objects = files_under(&cache.join("objects"));
    let libs = files_under(&cache.join("libs"));
    assert!(!libs.is_empty());
    let marks: Vec<SystemTime> = objects.iter().map(|p| modified(p)).collect();
    // A second output: every unit and library is a hit.
    ok(&rain(&["build", "p.rn", "-o", "two/p"], &dir, &cache));
    let again: Vec<SystemTime> = objects.iter().map(|p| modified(p)).collect();
    assert_eq!(marks, again, "fresh entries were marked again");
    // Marked two hours ago: the next hit marks them now.
    for p in objects.iter().chain(&libs) {
        age(p, 2 * HOUR);
    }
    ok(&rain(&["build", "p.rn", "-o", "three/p"], &dir, &cache));
    let recent = SystemTime::now() - Duration::from_secs(600);
    let used = objects.iter().filter(|p| modified(p) > recent).count();
    assert!(
        used * 2 > objects.len(),
        "{used} of {} marked",
        objects.len()
    );
    assert!(libs.iter().all(|p| modified(p) > recent));
    // Each compiler build records when it ran.
    let ids = files_under(&cache.join("ids"));
    assert_eq!(ids.len(), 1);
    let id = std::fs::read_to_string(&ids[0]).unwrap();
    assert!(id.lines().nth(1).unwrap().ends_with("rain"), "{id}");
}

/// Each rule removes what it should, and nothing else: entries changed in
/// the last two hours, things Rain didn't write, running processes'
/// folders and `git/` (unless asked) stay.
#[test]
fn trims_follow_their_rules() {
    let dir = scratch("rules", &[]);
    let cache = dir.join("cache");
    std::fs::create_dir_all(&cache).unwrap();
    let hex = |n: u8| format!("{n:02x}").repeat(16);
    let gone_id = "0123456789abcdef";
    let live_id = "fedcba9876543210";
    let files: &[(&str, u64)] = &[
        // (path, age in seconds)
        ("objects/OLD.o", 6 * DAY),
        ("objects/RECENT.o", 3 * HOUR),
        ("objects/YOUNG.o", 10 * 60),
        ("objects/notes.txt", 30 * DAY),
        ("objects/.half.o.1.0.tmp", 3 * HOUR),
        ("objects/.new.o.1.0.tmp", 60),
        ("libs/core-00.json", 6 * DAY),
        ("libs/GONE/core-11.json", 3 * HOUR),
        ("libs/LIVE/core-22.json", 3 * HOUR),
        ("check/GONE/aa.json", 3 * HOUR),
        ("check/GONE/aa.bodies", 3 * HOUR),
        ("ids/GONE", 2 * DAY),
        ("ids/LIVE", 10 * 60),
        ("run/RUNSLOT/app", 6 * DAY),
        ("test/TESTSLOT.json", 6 * DAY),
        ("dev/99999999/app", 3 * HOUR),
        ("dev/ALIVE/app", 6 * DAY),
        ("setup-99999998/setup.rn", 3 * HOUR),
        ("git/checkouts/dep-abc/rain.yml", 30 * DAY),
        ("git/repos/dep-abc/HEAD", 30 * DAY),
        ("sources/other/README", 30 * DAY),
        ("mine.txt", 30 * DAY),
        ("trash/1-1-left", 0),
    ];
    let me = std::process::id().to_string();
    let path = |p: &str| {
        cache.join(
            p.replace("OLD", &hex(1))
                .replace("RECENT", &hex(2))
                .replace("YOUNG", &hex(3))
                .replace("RUNSLOT", &hex(4))
                .replace("TESTSLOT", &hex(5)[..20])
                .replace("GONE", gone_id)
                .replace("LIVE", live_id)
                .replace("ALIVE", &me),
        )
    };
    for (p, secs) in files {
        let p = path(p);
        write(&p, &[0u8; 5000]);
        age(&p, *secs);
        // A folder entry's time is its folder's.
        let mut d = p.parent().unwrap().to_path_buf();
        while d != cache {
            age(&d, *secs);
            d = d.parent().unwrap().to_path_buf();
        }
    }
    let dry = json(&rain(
        &["cache", "trim", "--dry-run", "--format=json"],
        &dir,
        &cache,
    ));
    let n = |v: &serde_json::Value, r: &str| v["rules"][r]["entries"].as_u64().unwrap();
    let w = &dry["would_free"];
    // OLD.o, libs/core-00.json, the run slot, test results.
    assert_eq!(n(w, "age"), 4, "{dry}");
    // The gone build's library and check records.
    assert_eq!(n(w, "compiler"), 3, "{dry}");
    // The old partial write, the ended rain dev and rain setup, the trash.
    assert_eq!(n(w, "leftover"), 4, "{dry}");
    let out = rain(&["cache", "trim", "--format=json"], &dir, &cache);
    ok(&out);
    assert_eq!(json(&out)["freed"], dry["would_free"]);
    let gone = [
        "objects/OLD.o",
        "objects/.half.o.1.0.tmp",
        "libs/core-00.json",
        "libs/GONE/core-11.json",
        "check/GONE/aa.json",
        "check/GONE/aa.bodies",
        "run/RUNSLOT",
        "test/TESTSLOT.json",
        "dev/99999999",
        "setup-99999998",
        "trash",
    ];
    for p in gone {
        assert!(!path(p).exists(), "{p} is still there");
    }
    for (p, _) in files {
        if !gone.iter().any(|g| p.starts_with(g)) {
            assert!(path(p).exists(), "{p} was removed");
        }
    }
    assert!(!path("libs/GONE").exists(), "the gone build's folder stays");
    // `git/` only when asked.
    ok(&rain(&["cache", "trim", "--git"], &dir, &cache));
    assert!(!path("git/checkouts/dep-abc").exists());
    assert!(!path("git/repos/dep-abc").exists());
    assert!(path("sources/other/README").exists());
    // --older-than 0: everything not changed in the last two hours, except
    // what isn't Rain's and running processes' folders.
    ok(&rain(&["cache", "trim", "--older-than", "0"], &dir, &cache));
    assert!(!path("objects/RECENT.o").exists());
    assert!(!path("libs/LIVE/core-22.json").exists());
    assert!(path("objects/YOUNG.o").exists());
    assert!(path("objects/.new.o.1.0.tmp").exists());
    assert!(path("objects/notes.txt").exists());
    assert!(path("dev/ALIVE/app").exists());
    assert!(path("mine.txt").exists());
    assert!(path("ids/LIVE").exists());
    let last = std::fs::read_to_string(cache.join("last-trim")).unwrap();
    assert!(last.contains("\"trimmed\":true"), "{last}");
}

/// `--max-size` removes the least recently used entries until the rest fit.
#[test]
fn max_size_removes_the_least_recently_used() {
    let dir = scratch("max_size", &[]);
    let cache = dir.join("cache");
    let mut paths = Vec::new();
    for (i, hours) in [7u64, 3, 6, 4, 5].iter().enumerate() {
        let p = cache.join(format!("objects/{:032x}.o", i));
        write(&p, &vec![1u8; 100 * 1024]);
        age(&p, hours * HOUR);
        paths.push((p, *hours));
    }
    let out = rain(
        &["cache", "trim", "--max-size", "250K", "--format=json"],
        &dir,
        &cache,
    );
    ok(&out);
    assert_eq!(
        json(&out)["freed"]["rules"]["size"]["entries"],
        3,
        "{}",
        stdout(&out)
    );
    for (p, hours) in &paths {
        assert_eq!(p.exists(), *hours <= 4, "{} ({hours} h)", p.display());
    }
}

/// A build whose cache entries are removed between finding them and using
/// them (a trim at that moment) makes them again and succeeds, with the
/// same binary.
#[test]
fn entries_removed_mid_build_are_made_again() {
    let dir = scratch("vanish", &[("p.rn", PROGRAM)]);
    let cache = dir.join("cache");
    ok(&rain(&["build", "p.rn", "-o", "one/p"], &dir, &cache));
    // Every object removed just before the link.
    let out = rain_env(
        &["build", "p.rn", "-o", "two/p"],
        &dir,
        &cache,
        &[("RAIN_TEST_CACHE_VANISH", "objects"), ("RAIN_TIMINGS", "1")],
    );
    ok(&out);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("building again"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(std::fs::read(dir.join("one/p")).unwrap() == std::fs::read(dir.join("two/p")).unwrap());
    // `rain run`'s binary removed before it starts, also when nothing
    // changed since the last run.
    for flavor in [&["run"][..], &["run", "--release"]] {
        let args: Vec<&str> = flavor.iter().copied().chain(["p.rn"]).collect();
        ok(&rain(&args, &dir, &cache));
        let out = rain_env(&args, &dir, &cache, &[("RAIN_TEST_CACHE_VANISH", "run")]);
        ok(&out);
        assert_eq!(stdout(&out), "42\n");
    }
    // `rain test`'s whole folder removed before its binary is pinned.
    ok(&rain(&["test", "p.rn"], &dir, &cache));
    let out = rain_env(
        &["test", "p.rn"],
        &dir,
        &cache,
        &[("RAIN_TEST_CACHE_VANISH", "test")],
    );
    ok(&out);
    assert!(stdout(&out).contains("1 passed"), "{}", stdout(&out));
    // Another run's binary in its place before the test servers start:
    // they start from this run's pin.
    let out = rain_env(
        &["test", "p.rn", "--jobs", "3"],
        &dir,
        &cache,
        &[("RAIN_TEST_CACHE_VANISH", "latest")],
    );
    ok(&out);
    assert!(stdout(&out).contains("1 passed"), "{}", stdout(&out));
    // Saved bodies removed after their records were read.
    std::fs::write(dir.join("p.rn"), format!("# moved\n{PROGRAM}")).unwrap();
    let out = rain_env(
        &["run", "p.rn"],
        &dir,
        &cache,
        &[("RAIN_TEST_CACHE_VANISH", "bodies")],
    );
    ok(&out);
    assert_eq!(stdout(&out), "42\n");
    // All at once, with objects of every library gone too.
    std::fs::write(dir.join("p.rn"), format!("# again\n{PROGRAM}")).unwrap();
    let out = rain_env(
        &["test", "p.rn"],
        &dir,
        &cache,
        &[("RAIN_TEST_CACHE_VANISH", "objects,test,bodies")],
    );
    ok(&out);
}

/// Real trims running while builds run: every entry is made to look
/// unused, then `rain cache trim --older-than 0` races `rain run`,
/// `rain test` and `rain build`. Every build succeeds.
#[test]
fn trims_during_builds() {
    let dir = scratch("race", &[("p.rn", PROGRAM)]);
    let cache = dir.join("cache");
    ok(&rain(&["run", "p.rn"], &dir, &cache));
    for round in 0..4 {
        age_all(&cache, 3 * HOUR + 6 * DAY);
        let trims: Vec<_> = (0..2)
            .map(|_| {
                let (dir, cache) = (dir.clone(), cache.clone());
                std::thread::spawn(move || {
                    rain(&["cache", "trim", "--older-than", "0"], &dir, &cache)
                })
            })
            .collect();
        let builds: Vec<_> = [
            vec!["run", "p.rn"],
            vec!["run", "--release", "p.rn"],
            vec!["test", "p.rn"],
            vec!["build", "p.rn", "-o", "out/p"],
        ]
        .into_iter()
        .map(|args| {
            let (dir, cache) = (dir.clone(), cache.clone());
            std::thread::spawn(move || (args.join(" "), rain(&args, &dir, &cache)))
        })
        .collect();
        for b in builds {
            let (what, out) = b.join().unwrap();
            assert!(
                out.status.success(),
                "round {round}, {what}: {}{}",
                stdout(&out),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        for t in trims {
            ok(&t.join().unwrap());
        }
    }
}

/// An automatic trim starts in the background from any command that uses
/// the cache, once the last one is a day old; `RAIN_CACHE_AUTO_TRIM=0`
/// turns it off. A new cache's first one is a day after its first use.
#[test]
fn automatic_trims_run_daily() {
    let dir = scratch("auto", &[("p.rn", PROGRAM)]);
    let cache = dir.join("cache");
    ok(&rain(&["check", "p.rn"], &dir, &cache));
    let marker = cache.join("last-trim");
    assert!(marker.exists(), "the first use starts the clock");
    let old = cache.join(format!("objects/{:032x}.o", 7));
    write(&old, b"old");
    age(&old, 6 * DAY);
    // Not due yet.
    ok(&rain(&["check", "p.rn"], &dir, &cache));
    std::thread::sleep(Duration::from_millis(500));
    assert!(old.exists());
    // Due, but turned off.
    age(&marker, 2 * DAY);
    ok(&rain_env(
        &["check", "p.rn"],
        &dir,
        &cache,
        &[("RAIN_CACHE_AUTO_TRIM", "0")],
    ));
    std::thread::sleep(Duration::from_millis(500));
    assert!(old.exists());
    assert!(modified(&marker) < SystemTime::now() - Duration::from_secs(DAY));
    // Due.
    let started = std::time::Instant::now();
    ok(&rain(&["check", "p.rn"], &dir, &cache));
    while old.exists() && started.elapsed() < Duration::from_secs(30) {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!old.exists(), "no automatic trim");
    while !std::fs::read_to_string(&marker)
        .unwrap()
        .contains("\"trimmed\":true")
        && started.elapsed() < Duration::from_secs(30)
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&marker).unwrap()).unwrap();
    assert_eq!(v["auto"], true);
    assert_eq!(v["entries"], 1);
}

/// `rain run` and `rain test` keep one binary per program and flavor: a
/// rebuild replaces it (and a running one keeps working), and concurrent
/// `rain test` runs of one project don't break each other.
#[test]
fn rebuilds_replace_binaries() {
    let dir = scratch("replace", &[("p.rn", PROGRAM)]);
    let cache = dir.join("cache");
    for i in 0..3 {
        std::fs::write(dir.join("p.rn"), PROGRAM.replace("21", &format!("2{i}"))).unwrap();
        let out = rain(&["run", "p.rn"], &dir, &cache);
        ok(&out);
        assert_eq!(stdout(&out), format!("{}\n", 2 * (20 + i)));
        ok(&rain(&["test", "p.rn"], &dir, &cache));
    }
    let run = files_under(&cache.join("run"));
    assert_eq!(run.len(), 1, "{run:?}");
    let tests: Vec<_> = files_under(&cache.join("test"))
        .into_iter()
        .filter(|p| p.extension().is_none())
        .collect();
    assert_eq!(tests.len(), 1, "{tests:?}");
    // A binary that's running while it's replaced.
    let slow = "_ = sleep(1.seconds)\nputs \"slow\"\n";
    std::fs::write(dir.join("s.rn"), slow).unwrap();
    ok(&rain(&["run", "s.rn"], &dir, &cache));
    let running = {
        let (dir, cache) = (dir.clone(), cache.clone());
        std::thread::spawn(move || rain(&["run", "s.rn"], &dir, &cache))
    };
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(dir.join("s.rn"), slow.replace("\"slow\"", "\"fast\"")).unwrap();
    assert_eq!(stdout(&rain(&["run", "s.rn"], &dir, &cache)), "fast\n");
    assert_eq!(stdout(&running.join().unwrap()), "slow\n");
    // Several `rain test` runs of one project at once, while its tests
    // change: each run's binary replaces the others'.
    let proj = dir.join("proj");
    write(&proj.join("rain.yml"), b"name: proj\nedition: \"2026\"\n");
    write(&proj.join("src/proj.rn"), PROGRAM.as_bytes());
    let many: Vec<_> = (0..4)
        .map(|_| {
            let (proj, cache) = (proj.clone(), cache.clone());
            std::thread::spawn(move || {
                (0..3)
                    .map(|_| rain(&["test", "--jobs", "3"], &proj, &cache))
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut src = PROGRAM.to_string();
    for i in 0..6 {
        std::thread::sleep(Duration::from_millis(150));
        src.push_str(&format!(
            "\ntest \"more {i}\" do\n  assert_eq(double({i}), {})\nend\n",
            2 * i
        ));
        std::fs::write(proj.join("src/proj.rn"), &src).unwrap();
    }
    for m in many {
        for out in m.join().unwrap() {
            assert!(
                out.status.success() && stdout(&out).contains(" 0 failed"),
                "{}{}",
                stdout(&out),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }
    // No pins left behind.
    let pins = files_under(&cache.join("test"))
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "pin"))
        .count();
    assert_eq!(pins, 0);
}

/// The cache folder must be the user's and writable by no one else: one
/// its group can write to is refused too, as `.rain` is, and
/// the message gives the chmod that fixes it.
#[test]
fn group_or_world_writable_caches_are_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("writable_cache", &[("a.rn", "puts 1\n")]);
    for (mode, fix) in [
        (0o770, "its group can write to"),
        (0o707, "anyone can write to"),
        (0o777, "its group and anyone can write to"),
    ] {
        let cache = dir.join(format!("cache-{mode:o}"));
        std::fs::create_dir(&cache).unwrap();
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(mode)).unwrap();
        let out = rain(&["check", "a.rn"], &dir, &cache);
        assert!(!out.status.success(), "{mode:o}");
        let err = String::from_utf8_lossy(&out.stderr);
        let chmod = match mode {
            0o770 => "g-w",
            0o707 => "o-w",
            _ => "go-w",
        };
        assert!(
            err.contains(&format!(
                "{fix} {}; `chmod {chmod} {}`",
                cache.display(),
                cache.display()
            )),
            "{mode:o}: {err}"
        );
        // Fixed as it says, the cache is used.
        std::fs::set_permissions(&cache, std::fs::Permissions::from_mode(mode & !0o022)).unwrap();
        ok(&rain(&["check", "a.rn"], &dir, &cache));
    }
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}
