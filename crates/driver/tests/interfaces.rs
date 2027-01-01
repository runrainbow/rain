//! Interface-only builds (docs/interfaces.md): a program whose
//! dependencies have up-to-date interface files reports what a full build
//! from source reports, and builds the same binary, byte for byte.
//!
//! The project is tests/fixtures/interfaces: `app` requires `shapes`,
//! which requires `geo` (a dependency of a dependency), and both require
//! the standard drop `json`. Each step edits it, then builds and checks it
//! twice: with a cache kept across steps (interface files, check records),
//! and with one holding only compiled objects (a full check from source).

mod tmp;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn rain(args: &[&str], dir: &Path, cache: &Path) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", cache)
        .env("RAIN_CACHE_AUTO_TRIM", "0")
        .env("RAIN_TIMINGS", "1")
        .output()
        .unwrap()
}

/// A copy of tests/fixtures/interfaces in a fresh directory.
fn project(name: &str) -> PathBuf {
    let dir = tmp::fresh(format!("interfaces/{name}"));
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/interfaces");
    copy_dir(&fixture, &dir);
    dir
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = e.path();
        if e.file_type().unwrap().is_dir() {
            copy_dir(&p, &to.join(e.file_name()));
        } else {
            std::fs::copy(&p, to.join(e.file_name())).unwrap();
        }
    }
}

/// Every file under `dir`.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out.sort();
    out
}

/// A cache holding only compiled code: objects and libraries, and the C
/// compiler's triple. Checking with it starts from source.
fn objects_only(cache: &Path) {
    let Ok(rd) = std::fs::read_dir(cache) else {
        return;
    };
    for e in rd {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        if !["objects", "libs", "triples", "ids"].contains(&name.as_str()) {
            if p.is_dir() {
                std::fs::remove_dir_all(&p).unwrap();
            } else {
                std::fs::remove_file(&p).unwrap();
            }
        }
    }
}

/// A replacement in one of the project's files: `from` becomes `to`.
#[derive(Clone, Copy, Debug)]
struct Edit {
    what: &'static str,
    file: &'static str,
    from: &'static str,
    to: &'static str,
}

const fn edit(
    what: &'static str,
    file: &'static str,
    from: &'static str,
    to: &'static str,
) -> Edit {
    Edit {
        what,
        file,
        from,
        to,
    }
}

const GEO: &str = "geo/src/geo.rn";
const PAIR: &str = "geo/src/pair.rn";
const SHAPES: &str = "shapes/src/shapes.rn";
const HELPERS: &str = "geo/src/helpers.rn";

/// Edits the steps make, each undone by swapping `from` and `to`.
const EDITS: &[Edit] = &[
    edit("a body edit in geo", GEO, "\"n=#{n}\"", "\"n = #{n}\""),
    edit(
        "a doc comment edit in geo",
        GEO,
        "# A label for `n`.",
        "# A label for the number `n`.",
    ),
    edit(
        "a public signature change in geo",
        GEO,
        "def label(n : Int64) : String\n  \"n=#{n}\"",
        "def label(n : Int64, sep : String = \"=\") : String\n  \"n#{sep}#{n}\"",
    ),
    edit(
        "a generic body edit in geo",
        PAIR,
        "  items.size\n",
        "  items.size + 1\n",
    ),
    edit(
        "a yielding body edit in geo",
        GEO,
        "    yield @x\n    yield @y\n",
        "    yield @x * 10\n    yield @y\n",
    ),
    edit(
        "a type gains a field",
        GEO,
        "  getter y : Int64\n",
        "  getter y : Int64\n  getter z : Int64 = 0\n",
    ),
    edit(
        "a type gains finalize",
        GEO,
        "  # The sum of its coordinates.\n",
        "  def finalize\n  end\n\n  # The sum of its coordinates.\n",
    ),
    edit(
        "a type stops being copied",
        GEO,
        "  getter y : Int64\n",
        "  getter y : Int64\n  getter tag : String = \"\"\n",
    ),
    edit(
        "a constant's inferred type changes",
        GEO,
        "NAME = \"geo\"",
        "NAME = 3",
    ),
    edit(
        "a capability newly used by geo",
        GEO,
        "def home_size : Int64\n  0\n",
        "def home_size : Int64\n  Os.env_get(\"HOME\").size\n",
    ),
    edit(
        "a drop-private function's signature in geo",
        HELPERS,
        "private def scale_by(n : Int64, k : Int64) : Int64\n  n * k\n",
        "private def scale_by(n : Int64, k : Int64, extra : Int64 = 0) : Int64\n  n * k + extra\n",
    ),
    edit(
        "a drop-private method's signature in geo",
        HELPERS,
        "private(drop) def bump(n : Int64) : Int64\n    capped(n + STEP)\n",
        "private(drop) def bump(n : Int64, by : Int64 = STEP) : Int64\n    capped(n + by)\n",
    ),
    edit(
        "a type-private method's signature in geo",
        HELPERS,
        "private def capped(n : Int64) : Int64\n    n\n",
        "private def capped(n : Int64, top : Int64 = 100) : Int64\n    n < top ? n : top\n",
    ),
    edit(
        "a private constant's value in geo",
        HELPERS,
        "private STEP = 1\n",
        "private STEP = 2\n",
    ),
    edit(
        "a drop-private method a yielding body names",
        HELPERS,
        "private(drop) def shown(n : Int64) : Int64\n    n\n",
        "private(drop) def shown(n : Int64, k : Int64 = 10) : Int64\n    n * k\n",
    ),
    edit(
        "a drop-private function a generic body names",
        HELPERS,
        "private def count_of(n : Int64) : Int64\n  n\n",
        "private def count_of(n : Int64, k : Int64 = 1) : Int64\n  n * k\n",
    ),
    edit(
        "a public method made drop-private",
        HELPERS,
        "  # One more tick.\n  def tick! : Nil",
        "  # One more tick.\n  private(drop) def tick! : Nil",
    ),
    edit("a broken dependency", GEO, "\"n=#{n}\"", "\"n=#{n}\" + 1"),
    edit(
        "a body edit in shapes",
        SHAPES,
        "\"#{@name} at #{@at.x},#{@at.y}\"",
        "\"#{@name} @ #{@at.x},#{@at.y}\"",
    ),
    edit(
        "a public signature change in shapes",
        SHAPES,
        "def name_json(s : Shape) : String\n  Json.quote(s.name)",
        "def name_json(s : Shape, pad : String = \"\") : String\n  pad + Json.quote(s.name)",
    ),
    edit(
        "a capability no one grants",
        SHAPES,
        "  Json.quote(s.name)\n",
        "  Json.quote(s.name) + Os.env_get(\"PATH\").size.to_s\n",
    ),
];

/// Applies `e` to the project (or undoes it): whether it was applied.
fn apply(dir: &Path, e: &Edit, undo: bool) -> bool {
    let p = dir.join(e.file);
    let text = std::fs::read_to_string(&p).unwrap();
    let (from, to) = if undo { (e.to, e.from) } else { (e.from, e.to) };
    if !text.contains(from) {
        return false;
    }
    std::fs::write(&p, text.replacen(from, to, 1)).unwrap();
    true
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// A command's diagnostics from its JSON report (stdout, or the last JSON
/// line of stderr when a build stopped before building).
fn diagnostics(out: &Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let err = stderr(out);
    let text = if stdout.trim().is_empty() {
        match err.lines().rfind(|l| l.starts_with('{')) {
            Some(l) => l.to_string(),
            None => return serde_json::Value::Null,
        }
    } else {
        stdout.into_owned()
    };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{text}"));
    v["diagnostics"].clone()
}

/// What a step compares: exit codes, diagnostics, binaries and their output.
struct Twin {
    kept: PathBuf,
    full: PathBuf,
}

impl Twin {
    fn new(dir: &Path) -> Twin {
        Twin {
            kept: dir.join("cache-kept"),
            full: dir.join("cache-full"),
        }
    }

    /// Checks and builds the app with both caches and compares them.
    /// Returns the kept cache's check and build.
    fn step(&self, dir: &Path, what: &str) -> (Output, Output) {
        let app = dir.join("app");
        objects_only(&self.full);
        let ck = rain(&["check", "--format=json"], &app, &self.kept);
        let cf = rain(&["check", "--format=json"], &app, &self.full);
        assert_eq!(
            ck.status.code(),
            cf.status.code(),
            "{what}: check exit codes"
        );
        assert_eq!(
            diagnostics(&ck),
            diagnostics(&cf),
            "{what}: check diagnostics\n{}",
            stderr(&ck)
        );
        objects_only(&self.full);
        let bk = rain(
            &["build", "--format=json", "-o", "kept/app"],
            &app,
            &self.kept,
        );
        let bf = rain(
            &["build", "--format=json", "-o", "full/app"],
            &app,
            &self.full,
        );
        assert_eq!(
            bk.status.code(),
            bf.status.code(),
            "{what}: build exit codes\n{}",
            stderr(&bk)
        );
        assert_eq!(
            diagnostics(&bk),
            diagnostics(&bf),
            "{what}: build diagnostics"
        );
        if bk.status.success() {
            let a = std::fs::read(app.join("kept/app")).unwrap();
            let b = std::fs::read(app.join("full/app")).unwrap();
            assert!(a == b, "{what}: the binaries differ");
            let ra = Command::new(app.join("kept/app")).output().unwrap();
            let rb = Command::new(app.join("full/app")).output().unwrap();
            assert_eq!(ra.stdout, rb.stdout, "{what}: outputs differ");
        }
        (ck, bk)
    }
}

#[test]
fn interface_builds_match_full_builds() {
    let dir = project("steps");
    let twin = Twin::new(&dir);
    let (_, first) = twin.step(&dir, "first build");
    assert!(first.status.success(), "{}", stderr(&first));
    for e in EDITS {
        assert!(apply(&dir, e, false), "{}: no such text", e.what);
        twin.step(&dir, e.what);
        assert!(apply(&dir, e, true), "{}: can't undo", e.what);
        twin.step(&dir, &format!("{} undone", e.what));
    }
}

#[test]
fn random_edits_match_full_builds() {
    let dir = project("random");
    let twin = Twin::new(&dir);
    twin.step(&dir, "first build");
    // A small linear congruential generator: the same edits every run.
    let mut seed: u64 = 0x5eed_2026_1103;
    let mut next = |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % n
    };
    let mut applied = vec![false; EDITS.len()];
    for step in 0..16 {
        let i = next(EDITS.len());
        let e = &EDITS[i];
        // Edits of the same text can't both be applied: undo or skip.
        let done = apply(&dir, e, applied[i]);
        if !done {
            continue;
        }
        applied[i] = !applied[i];
        let what = format!(
            "random step {step}: {} {}",
            if applied[i] { "apply" } else { "undo" },
            e.what
        );
        twin.step(&dir, &what);
    }
}

/// The interface files in a cache.
fn interface_files(cache: &Path) -> Vec<PathBuf> {
    files_under(&cache.join("interfaces"))
}

/// A way to damage a file.
type Damage = fn(&mut Vec<u8>);

#[test]
fn damaged_interface_files_fall_back_to_source() {
    let dir = project("damaged");
    let twin = Twin::new(&dir);
    twin.step(&dir, "first build");
    let damages: [(&str, Damage); 4] = [
        ("a corrupted byte", |b| {
            let i = b.len() / 2;
            b[i] ^= 0x55;
        }),
        ("a truncated file", |b| b.truncate(b.len() / 2)),
        ("another format version", |b| {
            if b.len() > 8 {
                b[7] = b[7].wrapping_add(1);
            }
        }),
        ("an empty file", |b| b.clear()),
    ];
    for (what, damage) in damages {
        for f in interface_files(&twin.kept) {
            let mut bytes = std::fs::read(&f).unwrap();
            damage(&mut bytes);
            std::fs::write(&f, bytes).unwrap();
        }
        twin.step(&dir, what);
        // An edit with the damaged files: still the same.
        let e = &EDITS[0];
        apply(&dir, e, false);
        twin.step(&dir, &format!("{what}, then an edit"));
        apply(&dir, e, true);
    }
}

/// The drops a command read from interface files, from its timings.
fn from_interfaces(out: &Output) -> Vec<String> {
    stderr(out)
        .lines()
        .find_map(|l| l.strip_prefix("timing: interfaces: "))
        .and_then(|l| {
            let open = l.find('(')?;
            let close = l.find(')')?;
            Some(
                l[open + 1..close]
                    .split_whitespace()
                    .map(String::from)
                    .collect(),
            )
        })
        .unwrap_or_default()
}

/// How many bodies a command checked in each drop, from its timings.
fn checked(out: &Output) -> std::collections::BTreeMap<String, usize> {
    stderr(out)
        .lines()
        .find_map(|l| l.strip_prefix("timing: bodies checked: "))
        .map(|l| {
            l.split(';')
                .next()
                .unwrap_or("")
                .split(", ")
                .filter_map(|p| {
                    let (n, c) = p.rsplit_once(' ')?;
                    Some((n.to_string(), c.parse().ok()?))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn edits_reach_only_what_depends_on_them() {
    let dir = project("reach");
    let twin = Twin::new(&dir);
    let (_, first) = twin.step(&dir, "first build");
    assert!(first.status.success(), "{}", stderr(&first));
    // Interface files for every dependency, none for the app.
    let names: Vec<String> = interface_files(&twin.kept)
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    for d in ["core", "json", "geo", "shapes"] {
        assert!(
            names
                .iter()
                .any(|n| n.starts_with(&format!("{d}-")) && n.ends_with(".bin")),
            "no interface file for {d}: {names:?}"
        );
    }
    assert!(!names.iter().any(|n| n.starts_with("app-")), "{names:?}");
    let (check, build) = twin.step(&dir, "nothing changed");
    for out in [&check, &build] {
        let from = from_interfaces(out);
        assert_eq!(from, ["json", "shapes", "geo", "core"], "{}", stderr(out));
    }
    let geo_json = |twin: &Twin| -> serde_json::Value {
        let f = interface_files(&twin.kept)
            .into_iter()
            .find(|p| {
                let n = p.file_name().unwrap().to_string_lossy();
                n.starts_with("geo-") && n.ends_with(".json")
            })
            .unwrap();
        serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap()
    };
    let before = geo_json(&twin);
    // A body edit in geo: geo is read from source, and only its edited
    // body checked; shapes and the app aren't checked again.
    apply(&dir, &EDITS[0], false);
    let (check, build) = twin.step(&dir, "a body edit in geo");
    assert_eq!(
        from_interfaces(&check),
        ["json", "shapes", "core"],
        "{}",
        stderr(&check)
    );
    let c = checked(&check);
    assert_eq!((c["app"], c["shapes"], c["geo"]), (0, 0, 1), "{c:?}");
    // The check wrote geo's new interface file; the build reads it.
    assert_eq!(from_interfaces(&build), ["json", "shapes", "geo", "core"]);
    let c = checked(&build);
    assert_eq!((c["app"], c["shapes"], c["geo"]), (0, 0, 0), "{c:?}");
    let after = geo_json(&twin);
    assert_eq!(before["interface_hash"], after["interface_hash"]);
    assert_ne!(before["body_hash"], after["body_hash"]);
    apply(&dir, &EDITS[0], true);
    twin.step(&dir, "undone");
    // A doc comment: the interface hash stays, nothing is checked again.
    apply(&dir, &EDITS[1], false);
    let (check, _) = twin.step(&dir, "a doc comment edit in geo");
    let c = checked(&check);
    assert_eq!((c["app"], c["shapes"], c["geo"]), (0, 0, 0), "{c:?}");
    let docs = geo_json(&twin);
    assert_eq!(before["interface_hash"], docs["interface_hash"]);
    assert_eq!(before["body_hash"], docs["body_hash"]);
    assert_ne!(before["source_hash"], docs["source_hash"]);
    apply(&dir, &EDITS[1], true);
    twin.step(&dir, "undone");
    // A public signature: geo's dependents are checked again, json and
    // core aren't.
    apply(&dir, &EDITS[2], false);
    let (check, _) = twin.step(&dir, "a public signature change in geo");
    assert_eq!(from_interfaces(&check), ["json", "core"]);
    let c = checked(&check);
    assert!(c["app"] > 0 && c["shapes"] > 0, "{c:?}");
    assert!(c["json"] < 10 && c["core"] < 40, "{c:?}");
    apply(&dir, &EDITS[2], true);
    twin.step(&dir, "undone");
    // A body edit in shapes: geo stays read from its interface file.
    let e = EDITS
        .iter()
        .find(|e| e.what == "a body edit in shapes")
        .unwrap();
    apply(&dir, e, false);
    let (check, _) = twin.step(&dir, e.what);
    assert_eq!(from_interfaces(&check), ["json", "geo", "core"]);
    let c = checked(&check);
    assert_eq!((c["app"], c["geo"], c["shapes"]), (0, 0, 1), "{c:?}");
}

#[test]
fn programs_numbering_drops_differently_share_interface_files() {
    // `d`'s body tells apart the members of a union of two other drops'
    // types; `app2` loads those drops in the other order, so the union's
    // members come out swapped: its interface file, written by `app1`'s
    // build, loads with the members renumbered.
    let dir = tmp::fresh("interfaces/order");
    let files: &[(&str, &str)] = &[
        ("e1/rain.yml", "name: e1\nedition: \"2026\"\n"),
        ("e1/src/e1.rn", "struct A\n  getter v : Int64\nend\n"),
        ("e2/rain.yml", "name: e2\nedition: \"2026\"\n"),
        ("e2/src/e2.rn", "struct B\n  getter w : String\nend\n"),
        (
            "d/rain.yml",
            "name: d\nedition: \"2026\"\ndependencies:\n  e1:\n    path: ../e1\n  e2:\n    path: ../e2\n",
        ),
        (
            "d/src/d.rn",
            "require \"e1\"\nrequire \"e2\"\n\n# Which one it is.\ndef which(x : E1::A | E2::B) : String\n  case x\n  in E1::A then \"a #{x.v}\"\n  in E2::B then \"b #{x.w}\"\n  end\nend\n\n# One of each.\ndef pick(first : Bool) : E1::A | E2::B\n  if first\n    E1::A.new(1)\n  else\n    E2::B.new(\"two\")\n  end\nend\n",
        ),
        (
            "app1/rain.yml",
            "name: app1\nedition: \"2026\"\ndependencies:\n  d:\n    path: ../d\n",
        ),
        (
            "app1/src/main.rn",
            "require \"d\"\n\nputs D.which(D.pick(true))\nputs D.which(D.pick(false))\n",
        ),
        (
            "app2/rain.yml",
            "name: app2\nedition: \"2026\"\ndependencies:\n  e2:\n    path: ../e2\n  d:\n    path: ../d\n",
        ),
        (
            "app2/src/main.rn",
            "require \"e2\"\nrequire \"d\"\n\nputs D.which(D.pick(true))\nputs D.which(D.pick(false))\nputs E2::B.new(\"x\").w\n",
        ),
    ];
    for (p, text) in files {
        let p = dir.join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let cache = dir.join("cache");
    let one = rain(&["build", "-o", "out/app"], &dir.join("app1"), &cache);
    assert!(one.status.success(), "{}", stderr(&one));
    let two = rain(&["build", "-o", "out/app"], &dir.join("app2"), &cache);
    assert!(two.status.success(), "{}", stderr(&two));
    assert!(
        from_interfaces(&two).contains(&"d".to_string()),
        "{}",
        stderr(&two)
    );
    let run = Command::new(dir.join("app2/out/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "a 1\nb two\nx\n");
    // The same binary as a build from source.
    let full = dir.join("cache-full");
    let three = rain(&["build", "-o", "full/app"], &dir.join("app2"), &full);
    assert!(three.status.success(), "{}", stderr(&three));
    let a = std::fs::read(dir.join("app2/out/app")).unwrap();
    let b = std::fs::read(dir.join("app2/full/app")).unwrap();
    assert!(a == b, "the binaries differ");
}

#[test]
fn drops_in_a_cycle_are_refused() {
    // `b` and `c` require each other. Builds crashed on such drops before
    // 2026-11-03 (a library key following the cycle forever), then read
    // both from source together; since 2026-11-04 a cycle is E0810
    // (cli.rs `drop_cycles`), and nothing is built or written for it.
    let dir = tmp::fresh("interfaces/cycle");
    let dep = |name: &str, on: &str| {
        format!("name: {name}\nedition: \"2026\"\ndependencies:\n  {on}:\n    path: ../{on}\n")
    };
    let files: Vec<(&str, String)> = vec![
        ("a/rain.yml", dep("a", "b")),
        ("a/src/main.rn", "require \"b\"\n\nputs B.f(3)\n".into()),
        ("b/rain.yml", dep("b", "c")),
        (
            "b/src/b.rn",
            "require \"c\"\n\ndef f(n : Int64) : Int64\n  n > 0 ? C.g(n - 1) : 0\nend\n".into(),
        ),
        ("c/rain.yml", dep("c", "b")),
        (
            "c/src/c.rn",
            "require \"b\"\n\ndef g(n : Int64) : Int64\n  1 + B.f(n)\nend\n".into(),
        ),
    ];
    for (p, text) in &files {
        let p = dir.join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let cache = dir.join("cache");
    let app = dir.join("a");
    let out = rain(&["build", "-o", "out/a"], &app, &cache);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("E0810"), "{}", stderr(&out));
    assert!(!app.join("out/a").exists());
    assert!(
        !interface_files(&cache).iter().any(|p| {
            let n = p.file_name().unwrap().to_string_lossy().into_owned();
            n.starts_with("b-") || n.starts_with("c-")
        }),
        "an interface file for a drop in a cycle"
    );
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn rain_interface_prints_files() {
    let dir = project("command");
    let app = dir.join("app");
    let cache = dir.join("cache");
    // Before any check: none yet.
    let out = rain(&["interface"], &app, &cache);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("geo: none yet"), "{}", stdout(&out));
    let missing = rain(&["interface", "geo"], &app, &cache);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("no interface file yet"));
    assert!(rain(&["check"], &app, &cache).status.success());
    let out = rain(&["interface"], &app, &cache);
    let list = stdout(&out);
    assert!(list.contains("geo: up to date"), "{list}");
    assert!(list.contains("app: no interface file"), "{list}");
    // As text.
    let out = rain(&["interface", "geo"], &app, &cache);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    for want in [
        "drop geo (Geo)",
        "checksums ok",
        "  src/geo.rn ",
        "  src/pair.rn ",
        "  struct Point  [copied]",
        "    getter x : Int64",
        "  # The point scaled by SCALE.",
        "  def double(p : Point) : Point",
        "  def Point#sum : Int64",
        "  def Point#each_coord(& : Int64 -> Nil) : Nil",
        "  def total(items : Array(T)) : Int64 forall T",
        "  NAME : String",
    ] {
        assert!(text.contains(want), "no {want:?} in:\n{text}");
    }
    // As JSON, which is the file itself.
    let out = rain(&["interface", "geo", "--format=json"], &app, &cache);
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["drop"], "geo");
    assert_eq!(v["format"], 2);
    assert!(v["decl_hash"].is_string());
    let f = v["functions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "label")
        .unwrap();
    assert_eq!(f["params"][0]["type"], "Int64");
    assert_eq!(f["doc"], "A label for `n`.");
    // A file named directly, and a damaged section's checksum.
    let json = interface_files(&cache)
        .into_iter()
        .find(|p| {
            p.file_name().unwrap().to_string_lossy().starts_with("geo-")
                && p.extension().unwrap() == "json"
        })
        .unwrap();
    let out = rain(&["interface", json.to_str().unwrap()], &app, &cache);
    assert!(stdout(&out).starts_with("drop geo (Geo)"));
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json).unwrap()).unwrap();
    v["constants"][0]["type"] = "Float64".into();
    std::fs::write(&json, v.to_string()).unwrap();
    let out = rain(&["interface", json.to_str().unwrap()], &app, &cache);
    assert!(
        stdout(&out).contains("checksums WRONG for: constants"),
        "{}",
        stdout(&out)
    );
    // A JSON half that went wrong doesn't matter to builds (they read the
    // binary half).
    assert!(
        rain(&["build", "-o", "out/app"], &app, &cache)
            .status
            .success()
    );
    assert!(rain(&["interface", "nope"], &app, &cache).status.code() == Some(1));
}

#[test]
fn interface_files_are_trimmed_and_made_again() {
    let dir = project("trim");
    let app = dir.join("app");
    let cache = dir.join("cache");
    assert!(
        rain(&["build", "-o", "out/app"], &app, &cache)
            .status
            .success()
    );
    let status = rain(&["cache"], &app, &cache);
    assert!(
        stdout(&status).contains("interfaces"),
        "{}",
        stdout(&status)
    );
    assert!(!interface_files(&cache).is_empty());
    // Removed by a trim once unused for long enough.
    let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(6 * 24 * 3600);
    for f in interface_files(&cache) {
        std::fs::File::open(&f).unwrap().set_modified(aged).unwrap();
    }
    let t = rain(&["cache", "trim"], &app, &cache);
    assert!(t.status.success(), "{}", stderr(&t));
    assert!(
        interface_files(&cache).is_empty(),
        "{:?}",
        interface_files(&cache)
    );
    // The next build reads every drop from source and writes them again.
    let e = &EDITS[0];
    apply(&dir, e, false);
    let b = rain(&["build", "-o", "out/app"], &app, &cache);
    assert!(b.status.success(), "{}", stderr(&b));
    assert!(from_interfaces(&b).is_empty(), "{}", stderr(&b));
    assert!(!interface_files(&cache).is_empty());
    // An interface file removed just before it's read (a trim at the worst
    // moment): the build reads that drop from source and succeeds.
    apply(&dir, e, true);
    let out = Command::new(rain_bin())
        .args(["build", "-o", "out/app"])
        .current_dir(&app)
        .env("RAIN_CACHE_DIR", &cache)
        .env("RAIN_TIMINGS", "1")
        .env("RAIN_TEST_CACHE_VANISH", "interfaces")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let run = Command::new(app.join("out/app")).output().unwrap();
    assert!(String::from_utf8_lossy(&run.stdout).starts_with("box at 2,4\n"));
}

/// geo's interface file's JSON half.
fn geo_json(twin: &Twin) -> serde_json::Value {
    let f = interface_files(&twin.kept)
        .into_iter()
        .find(|p| {
            let n = p.file_name().unwrap().to_string_lossy();
            n.starts_with("geo-") && n.ends_with(".json")
        })
        .unwrap();
    serde_json::from_str(&std::fs::read_to_string(f).unwrap()).unwrap()
}

#[test]
fn private_edits_reach_only_their_drop() {
    // SPEC §3, drop-private: editing a private declaration, even its
    // signature, leaves geo's interface hash as it was, so shapes and the
    // app aren't checked again; geo's own declarations' hash changes, so
    // geo is. A private declaration a yielding body names is part of the
    // interface after all.
    let dir = project("private");
    let twin = Twin::new(&dir);
    let (_, first) = twin.step(&dir, "first build");
    assert!(first.status.success(), "{}", stderr(&first));
    twin.step(&dir, "nothing changed");
    let before = geo_json(&twin);
    for what in [
        "a drop-private function's signature in geo",
        "a drop-private method's signature in geo",
        "a type-private method's signature in geo",
        "a private constant's value in geo",
        "a drop-private method a yielding body names",
        "a drop-private function a generic body names",
    ] {
        let e = EDITS.iter().find(|e| e.what == what).unwrap();
        assert!(apply(&dir, e, false), "{what}");
        let (check, build) = twin.step(&dir, what);
        let c = checked(&check);
        let after = geo_json(&twin);
        assert_ne!(before["decl_hash"], after["decl_hash"], "{what}");
        assert!(c["geo"] > 0, "{what}: {c:?}");
        if what.contains("yielding") || what.contains("generic body") {
            assert_ne!(before["interface_hash"], after["interface_hash"], "{what}");
            assert!(c["app"] > 0 && c["shapes"] > 0, "{what}: {c:?}");
        } else {
            assert_eq!(before["interface_hash"], after["interface_hash"], "{what}");
            // shapes stays read from its interface file. The app's `main`
            // is checked again: it inlines geo's generic and yielding
            // code, whose records went with geo's (they're keyed by all of
            // geo's declarations).
            assert_eq!(c["shapes"], 0, "{what}: {c:?}");
            assert!(
                from_interfaces(&check).contains(&"shapes".to_string()),
                "{what}: {}",
                stderr(&check)
            );
            // The build reads geo's new interface file; nothing is checked.
            let b = checked(&build);
            assert_eq!(
                (b["app"], b["shapes"], b["geo"]),
                (0, 0, 0),
                "{what}: {b:?}"
            );
        }
        assert!(apply(&dir, e, true), "{what}");
        twin.step(&dir, &format!("{what} undone"));
    }
    // Private declarations aren't in what other drops read.
    let names: Vec<&str> = before["functions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Meter#tick!"), "{names:?}");
    for hidden in ["scale_by", "Meter#bump", "Meter#capped", "Meter#shown"] {
        assert!(!names.contains(&hidden), "{hidden}: {names:?}");
    }
    let consts: Vec<&str> = before["constants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert!(!consts.contains(&"STEP"), "{consts:?}");
}

#[test]
fn private_declarations_are_refused_from_other_drops() {
    let dir = project("refused");
    let main = dir.join("app/src/main.rn");
    let text = std::fs::read_to_string(&main).unwrap();
    std::fs::write(
        &main,
        format!(
            "{text}m = Geo::Meter.new\nputs m.bump(1)\nputs Geo.scale_by(1, 2)\nputs Geo::STEP\n"
        ),
    )
    .unwrap();
    let out = rain(
        &["check", "--format=json"],
        &dir.join("app"),
        &dir.join("cache"),
    );
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let d = diagnostics(&out);
    let msgs: Vec<(String, String)> = d
        .as_array()
        .unwrap()
        .iter()
        .map(|x| {
            (
                x["code"].as_str().unwrap_or("").to_string(),
                x["message"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    assert_eq!(
        msgs,
        [
            (
                "E0412".to_string(),
                "`Geo::Meter#bump` is private to drop `geo`".to_string()
            ),
            (
                "E0412".to_string(),
                "`Geo.scale_by` is private to drop `geo`".to_string()
            ),
            (
                "E0412".to_string(),
                "`STEP` is private to drop `geo`".to_string()
            ),
        ],
        "{}",
        stderr(&out)
    );
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}
