//! Native builds: reproducible output, incremental rebuilds, panic reports.

mod tmp;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Runs `rain` in `dir` with its own cache directory.
fn rain(args: &[&str], dir: &Path, cache: &Path) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", cache)
        .output()
        .unwrap()
}

/// A fresh directory with the given files (path, contents).
fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tmp::fresh(format!("native/{name}"));
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    dir
}

const MANIFEST: &str = "name: app\nedition: \"2026\"\n";
const MAIN: &str = "require \"./shapes\"\n\nputs area(3)\nputs greet(\"Rain\")\n";
const SHAPES: &str =
    "def area(n : Int64) : Int64 = n * n\n\ndef greet(name : String) : String = \"Hi #{name}\"\n";

/// Sets the modification time of everything under `dir` (and `dir`) to
/// `secs` seconds ago, as if unused since.
fn age_all(dir: &Path, secs: u64) {
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd {
            let p = e.unwrap().path();
            if p.is_dir() {
                age_all(&p, secs);
            } else if let Ok(f) = std::fs::File::open(&p) {
                let _ = f.set_modified(t);
            }
        }
    }
    if let Ok(f) = std::fs::File::open(dir) {
        let _ = f.set_modified(t);
    }
}

/// Every file under `dir`, in its subfolders too.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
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

fn ok(out: &Output) {
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Units compiled by a build, from `--format json`.
fn compiled(out: &Output) -> Vec<String> {
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    v["units"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|u| u["compiled"] == true)
        .map(|u| u["name"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn builds_are_byte_identical() {
    let dir = scratch(
        "repro",
        &[
            ("rain.yml", MANIFEST),
            ("src/main.rn", MAIN),
            ("src/shapes.rn", SHAPES),
        ],
    );
    // Two separate caches and output directories, so the second build
    // compiles everything again. (The file name stays the same: on macOS the
    // code signature records it.)
    ok(&rain(
        &["build", "-o", "one/app"],
        &dir,
        &dir.join("cache1"),
    ));
    ok(&rain(
        &["build", "-o", "two/app"],
        &dir,
        &dir.join("cache2"),
    ));
    let one = std::fs::read(dir.join("one/app")).unwrap();
    let two = std::fs::read(dir.join("two/app")).unwrap();
    assert!(one == two, "the two builds differ");
    let out = Command::new(dir.join("one/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "9\nHi Rain\n");
}

#[test]
fn editing_one_function_rebuilds_only_its_unit() {
    let dir = scratch(
        "incremental",
        &[
            ("rain.yml", MANIFEST),
            ("src/main.rn", MAIN),
            ("src/shapes.rn", SHAPES),
        ],
    );
    let cache = dir.join("cache");
    let first = rain(&["build", "--format=json"], &dir, &cache);
    ok(&first);
    let all = compiled(&first);
    assert!(all.contains(&"src/main.rn".to_string()), "{all:?}");
    assert!(all.contains(&"src/shapes.rn".to_string()), "{all:?}");

    // Nothing changed: nothing is compiled.
    let again = rain(&["build", "--format=json"], &dir, &cache);
    ok(&again);
    assert!(compiled(&again).is_empty(), "{:?}", compiled(&again));

    // Change one function's body: only its file's unit is compiled.
    std::fs::write(
        dir.join("src/shapes.rn"),
        SHAPES.replace("n * n", "n * n + 1"),
    )
    .unwrap();
    let edited = rain(&["build", "--format=json"], &dir, &cache);
    ok(&edited);
    assert_eq!(compiled(&edited), vec!["src/shapes.rn".to_string()]);
    let out = Command::new(dir.join("bin/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "10\nHi Rain\n");
}

/// Runs `rain` in `dir` with its own cache directory and phase timings,
/// which say when a build took the no-op fast path.
fn rain_timed(args: &[&str], dir: &Path, cache: &Path) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", cache)
        .env("RAIN_TIMINGS", "1")
        .output()
        .unwrap()
}

/// Whether a build kept its output because nothing had changed.
fn kept(out: &Output) -> bool {
    String::from_utf8_lossy(&out.stderr).contains("timing: nothing changed since the last build")
}

/// What a build reports, apart from what it compiled and where objects
/// came from (a build from an empty cache compiles everything): the
/// diagnostics and each unit's name.
fn report(out: &Output) -> (serde_json::Value, Vec<String>) {
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stdout)));
    let names = v["units"]
        .as_array()
        .map(|us| {
            us.iter()
                .map(|u| u["name"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    (v["diagnostics"].clone(), names)
}

/// A step of `cached_builds_match_full_builds`: what it does, the change
/// it makes to the project, and whether the kept cache should skip the build.
type Step = (&'static str, Box<dyn Fn(&Path)>, bool);

/// How many units a build knew without generating their IR, from its
/// units line.
fn known_without_ir(out: &Output) -> usize {
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .find_map(|l| l.split(" cached (").nth(1))
        .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// How many function bodies a build loaded from the check cache.
fn loaded(out: &Output) -> usize {
    String::from_utf8_lossy(&out.stderr)
        .lines()
        .find_map(|l| l.strip_prefix("timing: build loaded "))
        .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

/// Code with types the check cache interns while checking bodies (unions,
/// generic instances, proc types) and a kept regex literal (copied with
/// the `clone` its checking records), for `cached_builds_match_full_builds`.
const MORE: &str = r#"struct Point
  getter x : Int64
  getter y : Int64
end

def describe(v : Int64 | String | Nil) : String
  case v
  in Int64 then "int #{v}"
  in String then "str #{v}"
  in nil then "nothing"
  end
end

def total(items : Array(T)) : Int64 forall T
  items.size
end

def adder(n : Int64) : Int64 -> Int64
  ->(x : Int64) { x + n }
end

def tally(words : Array(String)) : Hash(String, Int64)
  h = {} of String => Int64
  words.each do |w|
    if c = h[w]?
      h[w] = c + 1
    else
      h[w] = 1
    end
  end
  h
end

def first_word(s : String) : String?
  words = s.split
  return nil if words.empty?
  words[0].clone
end

def word_pattern : Regex
  /\w+/
end
"#;

/// The entry file of `cached_builds_match_full_builds`.
const MAIN_MORE: &str = r#"require "./shapes"
require "./more"

puts area(3)
puts greet("Rain")
puts describe(1)
puts describe("a")
puts describe(nil)
puts total([1, 2, 3])
puts total(["x"])
puts adder(2).call(3)
puts tally(["a", "b", "a"]).size
puts Point.new(1, 2).x
if w = first_word("hello there")
  puts w
end
puts word_pattern.matches?("hi")
"#;

#[test]
fn cached_builds_match_full_builds() {
    // Each step changes the project (or not), then builds it twice: once
    // with a cache kept across steps, once from an empty cache. The two
    // must report the same and make the same binary, byte for byte; the
    // kept cache skips the build only when nothing changed.
    let dir = scratch(
        "cached_builds",
        &[
            ("rain.yml", MANIFEST),
            ("src/main.rn", MAIN_MORE),
            ("src/shapes.rn", SHAPES),
            ("src/more.rn", MORE),
        ],
    );
    let warn = "def copy(from : String, to : String, overwrite : Bool) : Bool = overwrite\n";
    let steps: Vec<Step> = vec![
        ("first build", Box::new(|_: &Path| {}), false),
        ("nothing changed", Box::new(|_: &Path| {}), true),
        (
            "a body changed",
            Box::new(|d: &Path| {
                std::fs::write(
                    d.join("src/shapes.rn"),
                    SHAPES.replace("n * n", "n * n + 1"),
                )
                .unwrap()
            }),
            false,
        ),
        ("nothing changed again", Box::new(|_: &Path| {}), true),
        (
            "only a comment added",
            Box::new(|d: &Path| {
                let p = d.join("src/main.rn");
                let t = std::fs::read_to_string(&p).unwrap();
                std::fs::write(p, format!("# a note\n{t}")).unwrap()
            }),
            false,
        ),
        (
            "a warning",
            Box::new(move |d: &Path| {
                let p = d.join("src/main.rn");
                let t = std::fs::read_to_string(&p).unwrap();
                std::fs::write(p, format!("{t}{warn}puts copy(\"a\", \"b\", true)\n")).unwrap()
            }),
            false,
        ),
        // A build with warnings shows them again, so it isn't skipped.
        ("the warning still there", Box::new(|_: &Path| {}), false),
        (
            "back to an earlier state",
            Box::new(|d: &Path| std::fs::write(d.join("src/main.rn"), MAIN_MORE).unwrap()),
            false,
        ),
        (
            "code moved down a file",
            Box::new(|d: &Path| {
                std::fs::write(d.join("src/more.rn"), format!("# moved\n\n\n{MORE}")).unwrap()
            }),
            false,
        ),
        (
            "one of several bodies changed",
            Box::new(|d: &Path| {
                let p = d.join("src/more.rn");
                let t = std::fs::read_to_string(&p).unwrap();
                std::fs::write(p, t.replace("\"int #{v}\"", "\"integer #{v}\"")).unwrap()
            }),
            false,
        ),
        (
            "the output deleted",
            Box::new(|d: &Path| std::fs::remove_file(d.join("kept/app")).unwrap()),
            false,
        ),
        (
            "the output overwritten",
            Box::new(|d: &Path| std::fs::write(d.join("kept/app"), "not a program").unwrap()),
            false,
        ),
        ("nothing changed at the end", Box::new(|_: &Path| {}), true),
    ];
    const LOADS: [&str; 3] = [
        "only a comment added",
        "code moved down a file",
        "one of several bodies changed",
    ];
    let kept_cache = dir.join("cache-kept");
    for (i, (what, change, expect_kept)) in steps.iter().enumerate() {
        change(&dir);
        // Every other step, the kept cache's objects and libraries are
        // trimmed first (made to look unused for six days): the build makes
        // them again, or keeps its output, with the same result.
        if i % 2 == 1 {
            age_all(&kept_cache.join("objects"), 6 * 24 * 3600);
            age_all(&kept_cache.join("libs"), 6 * 24 * 3600);
            let t = rain(&["cache", "trim", "--format=json"], &dir, &kept_cache);
            ok(&t);
            let v: serde_json::Value = serde_json::from_slice(&t.stdout).unwrap();
            assert!(
                v["freed"]["rules"]["age"]["entries"].as_u64().unwrap() > 0,
                "{what}: the trim removed nothing"
            );
        }
        let a = rain_timed(
            &["build", "--format=json", "-o", "kept/app"],
            &dir,
            &kept_cache,
        );
        let fresh_cache = dir.join(format!("cache-fresh-{i}"));
        let b = rain_timed(
            &["build", "--format=json", "-o", &format!("fresh-{i}/app")],
            &dir,
            &fresh_cache,
        );
        let _ = std::fs::remove_dir_all(&fresh_cache);
        assert_eq!(
            a.status.code(),
            b.status.code(),
            "{what}: exit codes differ"
        );
        assert_eq!(report(&a), report(&b), "{what}: reports differ");
        assert_eq!(
            kept(&a),
            *expect_kept,
            "{what}: fast path {}",
            if *expect_kept { "not taken" } else { "taken" }
        );
        assert!(
            !kept(&b),
            "{what}: a build from an empty cache took the fast path"
        );
        assert_eq!(
            loaded(&b),
            0,
            "{what}: a build from an empty cache loaded bodies"
        );
        // Edits that leave every declaration as it was: the kept cache
        // loads the clean functions' saved bodies.
        if LOADS.contains(what) {
            assert!(loaded(&a) > 0, "{what}: the kept cache loaded no bodies");
        }
        // Units an edit changed nothing in are known without their IR
        // (debug builds of the compiler check each against its IR), unless
        // a trim removed their objects since they were last built: here
        // after a step that built them, without a trim.
        if *what == "code moved down a file" {
            assert!(
                known_without_ir(&a) > 0,
                "{what}: no unit known without IR\n{}",
                String::from_utf8_lossy(&a.stderr)
            );
        }
        ok(&a);
        let bin_a = std::fs::read(dir.join("kept/app")).unwrap();
        let bin_b = std::fs::read(dir.join(format!("fresh-{i}/app"))).unwrap();
        assert!(bin_a == bin_b, "{what}: the binaries differ");
        let run_a = Command::new(dir.join("kept/app")).output().unwrap();
        let run_b = Command::new(dir.join(format!("fresh-{i}/app")))
            .output()
            .unwrap();
        assert_eq!(run_a.stdout, run_b.stdout, "{what}: outputs differ");
    }
}

/// The same drop in two folders sharing one cache, as two copies
/// on one machine are, through body and signature edits (phase 0 of the
/// plan for Rain and agents): each folder's build reports what a build
/// from an empty cache does and makes the same binary, and nothing the
/// cache saves about the code names either folder (records must be
/// shareable: phase 2 files them by content, so the second folder loads
/// what the first saved).
#[test]
fn cached_builds_in_two_folders_match_full_builds() {
    let files: [(&str, &str); 4] = [
        ("rain.yml", MANIFEST),
        ("src/main.rn", MAIN_MORE),
        ("src/shapes.rn", SHAPES),
        ("src/more.rn", MORE),
    ];
    let a = scratch("two_folders_a", &files);
    let b = scratch("two_folders_b", &files);
    let shared = a.join("../two_folders_cache");
    let _ = std::fs::remove_dir_all(&shared);
    let both = |f: &dyn Fn(&Path)| {
        f(&a);
        f(&b);
    };
    let edit = |file: &'static str, from: &'static str, to: &'static str| {
        move |d: &Path| {
            let p = d.join(file);
            let t = std::fs::read_to_string(&p).unwrap();
            assert_eq!(t.matches(from).count(), 1, "`{from}` in {file}");
            std::fs::write(p, t.replace(from, to)).unwrap()
        }
    };
    type Change = Box<dyn Fn(&Path)>;
    let steps: Vec<(&str, Change)> = vec![
        ("first build", Box::new(|_: &Path| {})),
        (
            "a body changed",
            Box::new(edit("src/shapes.rn", "n * n", "n * n + 1")),
        ),
        (
            "a signature changed",
            Box::new(edit(
                "src/shapes.rn",
                "def area(n : Int64) : Int64",
                "def area(n : Int64, by : Int64 = 1) : Int64",
            )),
        ),
        (
            "a signature its callers use changed",
            Box::new(edit(
                "src/shapes.rn",
                "def greet(name : String) : String",
                "def greet(name : String, mark : String = \"!\") : String",
            )),
        ),
        (
            "a type's declaration changed",
            Box::new(edit(
                "src/more.rn",
                "  getter y : Int64\n",
                "  getter y : Int64\n  getter label : String = \"p\"\n",
            )),
        ),
        (
            "back to the start",
            Box::new(move |d: &Path| {
                for (p, t) in files {
                    std::fs::write(d.join(p), t).unwrap();
                }
            }),
        ),
    ];
    for (i, (what, change)) in steps.iter().enumerate() {
        both(&|d: &Path| change(d));
        let in_a = rain_timed(&["build", "--format=json", "-o", "out/app"], &a, &shared);
        let in_b = rain_timed(&["build", "--format=json", "-o", "out/app"], &b, &shared);
        let fresh_cache = a.join(format!("../two_folders_fresh_{i}"));
        let fresh = rain_timed(
            &["build", "--format=json", "-o", "fresh/app"],
            &a,
            &fresh_cache,
        );
        let _ = std::fs::remove_dir_all(&fresh_cache);
        for (which, x) in [("first folder", &in_a), ("second folder", &in_b)] {
            assert_eq!(
                x.status.code(),
                fresh.status.code(),
                "{what}: {which}: exit codes differ"
            );
            assert_eq!(report(x), report(&fresh), "{what}: {which}: reports differ");
            ok(x);
        }
        // The second folder finds the work the first just did (the
        // content store): from its first build on, it loads saved bodies.
        assert!(
            loaded(&in_b) > 0,
            "{what}: the second folder loaded nothing the first saved"
        );
        // A binary names nothing of its folder: all three are the same.
        let bin = |d: &Path, n: &str| std::fs::read(d.join(n).join("app")).unwrap();
        assert!(
            bin(&a, "out") == bin(&a, "fresh"),
            "{what}: the first folder's binary differs"
        );
        assert!(
            bin(&b, "out") == bin(&a, "fresh"),
            "{what}: the second folder's binary differs"
        );
    }
    // What the cache keeps about checked code (the content store, and
    // what the last check in each folder saw): nothing names a folder.
    let names: Vec<String> = [&a, &b]
        .iter()
        .map(|d| d.canonicalize().unwrap().to_string_lossy().into_owned())
        .collect();
    let mut seen = 0;
    let kept: Vec<PathBuf> = files_under(&shared.join("check"))
        .into_iter()
        .chain(files_under(&shared.join("store")))
        .collect();
    assert!(
        kept.iter().any(|f| f.ends_with("store.db")),
        "the build saved nothing in the store"
    );
    for f in kept {
        let bytes = std::fs::read(&f).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        seen += 1;
        for n in &names {
            assert!(
                !text.contains(n.as_str()),
                "{} names the folder {n}",
                f.display()
            );
        }
    }
    assert!(seen > 0, "the build saved no check records");
}

/// Edits that make ownership errors appear and go (in the edited code, or
/// in unedited code through a declaration, an inlined callee, generic code
/// compiled for it, or a field's default): a build with the kept cache
/// reports what a build from an empty one does, and when it succeeds makes
/// the same binary. The "empty" cache keeps the compiled objects, without
/// the check cache.
#[test]
fn cached_builds_match_full_builds_with_ownership_errors() {
    let dir = scratch(
        "cached_builds_ownership",
        &[
            ("rain.yml", MANIFEST),
            (
                "src/main.rn",
                "require \"./own\"\n\nmoves\nputs show_box + show_crate + shelf_size\n",
            ),
            (
                "src/own.rn",
                include_str!("../../../tests/fixtures/ownership_cache.rn"),
            ),
        ],
    );
    let own_path = dir.join("src/own.rn");
    let edit = |from: &str, to: &str| {
        let text = std::fs::read_to_string(&own_path).unwrap();
        assert!(text.contains(from), "{from}");
        std::fs::write(&own_path, text.replacen(from, to, 1)).unwrap();
    };
    let steps: [(&str, &str, &str, &str); 10] = [
        (
            "use after move",
            "  puts other.size\n",
            "  puts name.size\n",
            "E0301",
        ),
        (
            "mut alias",
            "swap!(mut p, mut q)",
            "swap!(mut p, mut p)",
            "E0308",
        ),
        (
            "arena escape",
            "    puts label\n",
            "    names << label\n",
            "E0701",
        ),
        (
            "field no longer copy",
            "  property left : Int64\n",
            "  property left : String\n",
            "E0301",
        ),
        (
            "parameter now own",
            "def consume(s : Array(String))",
            "def consume(own s : Array(String))",
            "E0301",
        ),
        (
            "type gains finalize",
            "struct Ticket\n  property number : Int64\n",
            "struct Ticket\n  property number : Int64\n\n  def finalize\n    puts \"done\"\n  end\n",
            "E0301",
        ),
        (
            "yield lends",
            "  yield list[0].clone\n",
            "  yield list[0]\n",
            "E0313",
        ),
        (
            "boxed instance",
            "show(Carton.new(1))",
            "show(Carton.new(\"a\".clone))",
            "E0314",
        ),
        (
            "instance body",
            "    a.clear!\n",
            "    a.resize!(2, v)\n",
            "E0314",
        ),
        (
            "field default",
            "    [1]\n  ]",
            "    TAG.marks\n  ]",
            "E0306",
        ),
    ];
    let kept_cache = dir.join("cache-kept");
    let objects = dir.join("cache-objects");
    let build = |what: &str, n: usize| {
        let a = rain_timed(
            &["build", "--format=json", "-o", "kept/app"],
            &dir,
            &kept_cache,
        );
        // A cache with every object but no check cache.
        let fresh = dir.join(format!("cache-fresh-{n}"));
        let _ = std::fs::remove_dir_all(&fresh);
        if objects.exists() {
            copy_dir(&objects, &fresh);
            let _ = std::fs::remove_dir_all(fresh.join("check"));
        }
        let out = format!("fresh-{n}/app");
        let b = rain_timed(&["build", "--format=json", "-o", &out], &dir, &fresh);
        if !objects.exists() && b.status.success() {
            copy_dir(&fresh, &objects);
        }
        let _ = std::fs::remove_dir_all(&fresh);
        assert_eq!(
            a.status.code(),
            b.status.code(),
            "{what}: exit codes differ"
        );
        assert_eq!(diagnostics(&a), diagnostics(&b), "{what}: reports differ");
        if a.status.success() {
            let bin_a = std::fs::read(dir.join("kept/app")).unwrap();
            let bin_b = std::fs::read(dir.join(&out)).unwrap();
            assert!(bin_a == bin_b, "{what}: the binaries differ");
        }
        (a, b)
    };
    let (first, _) = build("first build", 0);
    ok(&first);
    let mut n = 1;
    for (what, from, to, code) in steps {
        edit(from, to);
        let (a, _) = build(what, n);
        let v = diagnostics(&a);
        let codes: Vec<&str> = v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d["code"].as_str())
            .collect();
        assert!(codes.contains(&code), "{what}: no {code} in {codes:?}");
        edit(to, from);
        let (a, _) = build(&format!("{what} fixed"), n + 1);
        ok(&a);
        n += 2;
    }
}

/// A warning is reported by every check, with a kept cache that builds
/// use too: a function with one gets no record, so its body and its
/// ownership are checked each time.
#[test]
fn warnings_are_reported_every_run() {
    let main = "def once : Int64\n  a = Arena.new\n  a.use do\n    name = \"a\" * 2\n    other = name\n    other.size\n  end\nend\n\nputs once\n";
    let dir = scratch(
        "warnings_every_run",
        &[("rain.yml", MANIFEST), ("src/main.rn", main)],
    );
    let cache = dir.join("cache");
    for (i, cmd) in ["check", "check", "build", "check", "build", "check"]
        .iter()
        .enumerate()
    {
        let out = rain_timed(&[cmd, "--format=json"], &dir, &cache);
        ok(&out);
        // Builds don't show lints; they mustn't make the next check lose
        // them either.
        if *cmd == "build" {
            continue;
        }
        let v = diagnostics(&out);
        let codes: Vec<&str> = v
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d["code"].as_str())
            .collect();
        assert_eq!(codes, ["L0003"], "run {i} ({cmd})");
        let stderr = String::from_utf8_lossy(&out.stderr);
        if i > 0 {
            // Its `main` is checked again too, but other code is reused.
            assert!(
                stderr.contains("timing: ownership reused"),
                "run {i}: {stderr}"
            );
        }
    }
}

/// A build's diagnostics, from its JSON report: on stdout, or the last
/// line of stderr when it failed before building.
fn diagnostics(out: &Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let text = if stdout.trim().is_empty() {
        stderr
            .lines()
            .rfind(|l| l.starts_with('{'))
            .unwrap_or_else(|| panic!("no report: {stderr}"))
            .to_string()
    } else {
        stdout.into_owned()
    };
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    v["diagnostics"].clone()
}

/// Copies a directory tree.
/// Copies a folder; the copies are made without group or other write
/// whatever the umask, since `rain` refuses such a cache folder (audit
/// T-12) and Ubuntu's default umask is 002.
fn copy_dir(from: &Path, to: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(to).unwrap();
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755)).unwrap();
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

#[test]
fn moved_code_reads_where_it_is_now() {
    // `__LINE__`, `__FILE__` and `__DIR__` take their values where the
    // code is, which a function's text doesn't say: a body that uses them
    // is checked again rather than loaded from the cache after it moved
    // (it printed the old line until 2026-11-03).
    let lines =
        "def line_of_it : Int64\n  __LINE__\nend\n\ndef dir_of_it : String\n  __DIR__\nend\n";
    let dir = scratch(
        "moved_lines",
        &[
            ("rain.yml", MANIFEST),
            (
                "src/main.rn",
                "require \"./lines\"\n\nputs line_of_it\nputs dir_of_it\n",
            ),
            ("src/lines.rn", lines),
        ],
    );
    let cache = dir.join("cache");
    let first = rain(&["run", "--release"], &dir, &cache);
    ok(&first);
    assert_eq!(String::from_utf8_lossy(&first.stdout), "2\nsrc\n");
    std::fs::write(dir.join("src/lines.rn"), format!("# moved\n\n{lines}")).unwrap();
    for args in [&["run", "--release"][..], &["run"][..]] {
        let moved = rain(args, &dir, &cache);
        ok(&moved);
        assert_eq!(
            String::from_utf8_lossy(&moved.stdout),
            "4\nsrc\n",
            "{args:?}"
        );
    }
}

/// `RAIN_ALLOC_STATS=1` makes a program say how many allocations it made
/// (bench/iter_*.rn use it): an array grown to 1,000 elements by
/// doubling from 4 takes 9 buffers, and `puts` one string. A range's
/// iterator allocates nothing.
#[test]
fn alloc_stats_counts_allocations() {
    let dir = scratch(
        "alloc_stats",
        &[(
            "main.rn",
            "xs = [] of Int64\nit = (0...1000).each\nwhile x = it.next!\n  xs << x\nend\nputs xs.size\n",
        )],
    );
    let cache = dir.join("cache");
    ok(&rain(&["build", "main.rn", "-o", "app"], &dir, &cache));
    for stats in [true, false] {
        let mut cmd = Command::new(dir.join("app"));
        if stats {
            cmd.env("RAIN_ALLOC_STATS", "1");
        }
        let out = cmd.output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "1000\n");
        let want = if stats {
            "rain: 10 allocation(s)\n"
        } else {
            ""
        };
        assert_eq!(String::from_utf8_lossy(&out.stderr), want);
    }
}

#[test]
fn release_runs_reuse_their_build() {
    // `rain run --release` builds into the cache; running again with
    // nothing changed reuses that build and prints the same.
    let dir = scratch(
        "release_reuse",
        &[
            ("rain.yml", MANIFEST),
            ("src/main.rn", MAIN),
            ("src/shapes.rn", SHAPES),
        ],
    );
    let cache = dir.join("cache");
    let first = rain_timed(&["run", "--release"], &dir, &cache);
    ok(&first);
    assert!(!kept(&first));
    let again = rain_timed(&["run", "--release"], &dir, &cache);
    ok(&again);
    assert!(kept(&again), "{}", String::from_utf8_lossy(&again.stderr));
    assert_eq!(first.stdout, again.stdout);
    assert_eq!(String::from_utf8_lossy(&again.stdout), "9\nHi Rain\n");
    std::fs::write(
        dir.join("src/shapes.rn"),
        SHAPES.replace("n * n", "n * n + 1"),
    )
    .unwrap();
    let edited = rain_timed(&["run", "--release"], &dir, &cache);
    ok(&edited);
    assert!(!kept(&edited));
    assert_eq!(String::from_utf8_lossy(&edited.stdout), "10\nHi Rain\n");
}

#[test]
fn single_file_builds_next_to_the_current_directory() {
    let dir = scratch("single", &[("hello.rn", "puts \"hello\"\n")]);
    ok(&rain(&["build", "hello.rn"], &dir, &dir.join("cache")));
    let out = Command::new(dir.join("hello")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");
}

/// Arguments that aren't UTF-8 arrive with U+FFFD in place of bad bytes,
/// as every other text from outside does. Before the 2026-10-30 security
/// review they were kept as they were, and the decoders read past the end
/// of a string ending in a lead byte.
#[test]
#[cfg(unix)]
fn invalid_utf8_arguments_are_replaced() {
    use std::os::unix::ffi::OsStrExt;
    let src = "s = ARGV[0].clone\nputs s.bytesize\nputs s.chars.size\nputs String.from_bytes(s.bytes) == s\n";
    let dir = scratch("args_utf8", &[("args.rn", src)]);
    ok(&rain(&["build", "args.rn"], &dir, &dir.join("cache")));
    let arg = std::ffi::OsStr::from_bytes(b"aaa\xf0");
    let out = Command::new(dir.join("args")).arg(arg).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "6\n4\ntrue\n");
}

#[test]
fn json_panics_match_dev_mode() {
    let dir = scratch(
        "json_panic",
        &[(
            "boom.rn",
            "def half(n : Int64) : Int64 = 10 // n\n\nputs half(0)\n",
        )],
    );
    let cache = dir.join("cache");
    let dev = rain(&["run", "--format=json", "boom.rn"], &dir, &cache);
    let release = rain(
        &["run", "--release", "--format=json", "boom.rn"],
        &dir,
        &cache,
    );
    assert_eq!(dev.status.code(), Some(101));
    assert_eq!(release.status.code(), Some(101));
    let d: serde_json::Value = serde_json::from_slice(&dev.stderr).unwrap();
    let r: serde_json::Value = serde_json::from_slice(&release.stderr).unwrap();
    assert_eq!(d, r);
    assert_eq!(d["diagnostics"][0]["code"], "R0103");
}

/// How many units a build compiled, from `RAIN_TIMINGS`'s units line.
fn units_compiled(out: &Output) -> usize {
    units_both(out).0
}

/// `rain test`'s dev builds keep panic sites relative to their functions
/// and render reports from the source (docs/dev.md, "Panic positions"):
/// lines added above every function, or a changed top-level statement
/// (a test binary has no `main`), compile nothing again, and the
/// reports (a panic in a called function, a drop's two locations, a
/// failed `assert_eq`, a shrunk property, in both formats) point at the
/// lines as they are now, as a build from an empty cache does. Clean
/// bodies are loaded from `rain test`'s check cache.
#[test]
fn test_builds_reuse_moved_functions() {
    let src = "struct Fragile\n  @n : Int64\n\n  def finalize\n    x = 10 // @n\n  end\nend\n\n\
               def half(n : Int64) : Int64 = 10 // n\n\n\
               def work : Nil\n  f = Fragile.new(n: 0)\n  puts \"working\"\nend\n\n\
               test \"half\" do\n  assert_eq(half(0), 1)\nend\n\n\
               test \"drop\" do\n  work\nend\n\n\
               test \"eq\" do\n  assert_eq(half(5), 3)\nend\n\n\
               test \"ok\" do\n  assert_eq(half(5), 2)\nend\n\n\
               property \"small\" do |n : Int64|\n  n < 3\nend\n";
    let dir = scratch("test_moved", &[("t.rn", &format!("{src}\nputs half(5)\n"))]);
    let cache = dir.join("cache");
    let first = rain_timed(&["test", "t.rn"], &dir, &cache);
    assert_eq!(first.status.code(), Some(1));
    // And a changed top-level statement: a test binary leaves `main` out.
    std::fs::write(
        dir.join("t.rn"),
        format!("# one\n# two\n\n{src}\nputs half(2)\nputs 1\n"),
    )
    .unwrap();
    for format in ["--format=human", "--format=json"] {
        let moved = rain_timed(&["test", format, "t.rn"], &dir, &cache);
        let fresh = rain(
            &["test", format, "t.rn"],
            &dir,
            &dir.join(format!("cache{format}")),
        );
        assert_eq!(
            String::from_utf8_lossy(&moved.stdout),
            String::from_utf8_lossy(&fresh.stdout)
        );
        assert_eq!(units_compiled(&moved), 0);
        // Clean bodies came from the check cache of the last `rain test`.
        assert!(
            loaded(&moved) > 0,
            "{}",
            String::from_utf8_lossy(&moved.stderr)
        );
    }
    let out = String::from_utf8_lossy(&first.stdout).into_owned();
    let moved = rain(&["test", "t.rn"], &dir, &cache);
    let now = String::from_utf8_lossy(&moved.stdout).into_owned();
    assert!(out.contains("t.rn:9:31"), "{out}");
    assert!(now.contains("t.rn:12:31"), "{now}");
    assert!(now.contains("t.rn:17:1"), "{now}");
    assert!(now.contains("t.rn:15:3"), "{now}");
    assert!(now.contains("n = 3"), "{now}");
}

/// How many units a build compiled and found in the cache, from
/// `RAIN_TIMINGS`'s units line.
fn units_both(out: &Output) -> (usize, usize) {
    let err = String::from_utf8_lossy(&out.stderr);
    let line = err
        .lines()
        .find(|l| l.starts_with("timing: units ") && l.contains(" compiled, "))
        .unwrap_or_else(|| panic!("no units line in {err}"));
    let words: Vec<&str> = line.split(' ').collect();
    (words[2].parse().unwrap(), words[4].parse().unwrap())
}

/// A dev test build cuts a file into parts of a few functions, and where
/// a part ends depends only on the function there: making one function
/// much longer (and moving every function down) compiles just its part.
#[test]
fn test_builds_recompile_one_part() {
    let funcs: String = (0..300)
        .map(|i| format!("def f{i}(n : Int64) : Int64\n  n + {i}\nend\n\ntest \"f{i}\" do\n  assert_eq(f{i}(1), {})\nend\n\n", i + 1))
        .collect();
    let dir = scratch("one_part", &[("p.rn", &funcs)]);
    let cache = dir.join("cache");
    let first = rain_timed(&["test", "p.rn"], &dir, &cache);
    ok(&first);
    let (compiled, _) = units_both(&first);
    assert!(compiled > 20, "{compiled} units");
    let longer = funcs.replacen("  n + 0\n", &format!("  n + 0{}\n", " + 0".repeat(200)), 1);
    std::fs::write(dir.join("p.rn"), format!("# moved\n{longer}")).unwrap();
    let edited = rain_timed(&["test", "p.rn"], &dir, &cache);
    ok(&edited);
    assert_eq!(units_both(&edited).0, 1);
}

/// `rain test --jobs N` runs tests at once in N test servers, and reports
/// exactly what one at a time does: each test's output, panics, a shrunk
/// property and a fuzz test's corpus run, in both formats, and what tests
/// print to stderr, in the tests' order.
#[test]
fn test_jobs_report_the_same() {
    let tests: String = (0..24)
        .map(|i| {
            format!(
                "test \"t{i}\" do\n  puts \"out {i}\"\n  STDERR.print(\"err {i}\\n\")\n  assert_eq(half({i} % 5), {i})\nend\n\n"
            )
        })
        .collect();
    let src = format!(
        "def half(n : Int64) : Int64 = 10 // n\n\n{tests}\
         property \"small\" do |n : Int64|\n  n < 7\nend\n\n\
         fuzz \"short\" do |data : Array(UInt8)|\n  assert(data.size < 2)\n  nil\nend\n"
    );
    let dir = scratch("jobs", &[("j.rn", &src), ("test/corpus/short/a", "abc")]);
    let cache = dir.join("cache");
    for format in ["--format=human", "--format=json"] {
        let one = rain(&["test", "--jobs", "1", format, "j.rn"], &dir, &cache);
        let four = rain(&["test", "--jobs", "4", format, "j.rn"], &dir, &cache);
        assert_eq!(one.status.code(), Some(1));
        assert_eq!(four.status.code(), Some(1));
        assert_eq!(
            String::from_utf8_lossy(&one.stdout),
            String::from_utf8_lossy(&four.stdout)
        );
        assert_eq!(
            String::from_utf8_lossy(&one.stderr),
            String::from_utf8_lossy(&four.stderr)
        );
    }
    let out = String::from_utf8_lossy(&rain(&["test", "--jobs", "3", "j.rn"], &dir, &cache).stdout)
        .into_owned();
    assert!(out.contains("n = 7"), "{out}");
    assert!(out.contains("26 tests: 1 passed, 25 failed"), "{out}");
}

/// `rain test` runs tests at once by default (one per core); rain.yml's
/// `test: jobs: 1` runs them one at a time, and `--jobs` overrides it.
/// Each test waits for the other's file, so they pass only when they run
/// at the same time.
#[test]
fn test_jobs_default_rain_yml_and_flag() {
    if std::thread::available_parallelism().map_or(1, |n| n.get()) < 2 {
        return;
    }
    // Two tests that meet through real files (a test's own are in memory,
    // and no other test sees them).
    let meet = |me: &str, other: &str| {
        format!(
            "test \"{me}\" do\n  File.use_real\n  _ = File.write(\"{me}.here\", \"\")\n  i = 0\n  until File.exists?(\"{other}.here\") || i >= 500\n    _ = sleep(10.milliseconds)\n    i += 1\n  end\n  assert(File.exists?(\"{other}.here\"))\nend\n"
        )
    };
    let src = format!("{}\n{}", meet("a", "b"), meet("b", "a"));
    let manifest = "name: meet\nedition: \"2026\"\ncapabilities: [fs.read, fs.write]\n";
    let dir = scratch(
        "jobs_default",
        &[("rain.yml", manifest), ("src/meet.rn", &src)],
    );
    let cache = dir.join("cache");
    let run = |args: &[&str]| {
        for f in ["a.here", "b.here"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        let mut all = vec!["test"];
        all.extend(args);
        rain(&all, &dir, &cache)
    };
    ok(&run(&[]));
    std::fs::write(
        dir.join("rain.yml"),
        format!("{manifest}test:\n  jobs: 1\n"),
    )
    .unwrap();
    let one = run(&[]);
    assert_eq!(one.status.code(), Some(1));
    let out = String::from_utf8_lossy(&one.stdout);
    assert!(out.contains("2 tests: 1 passed, 1 failed"), "{out}");
    ok(&run(&["--jobs", "2"]));
}

/// Saved bodies are kept in the content store per fingerprint, function
/// key and text hash, each beside its own record (docs/check-cache.md,
/// "The store"): going back to an earlier version of the code loads that
/// version's bodies, and the program runs as it should, though another
/// version numbers its functions differently. (Before the store, records
/// and bodies were two files a reader could get from two saves.)
#[test]
fn check_cache_bodies_match_their_records() {
    let v1 =
        "def a(x : Int64) : Int64 = x * 10\n\ndef b(x : Int64) : Int64 = a(x) + 1\n\nputs b(2)\n";
    let v2 = format!("def z(n : Int64) : Int64 = n\n\n{v1}puts z(0)\n");
    let dir = scratch("torn_cache", &[("p.rn", v1)]);
    let cache = dir.join("cache");
    // The project's own records, without interface files (whose bodies,
    // the core library's, load either way: docs/interfaces.md).
    let rain_timed = |args: &[&str], dir: &Path, cache: &Path| {
        Command::new(rain_bin())
            .args(args)
            .current_dir(dir)
            .env("RAIN_CACHE_DIR", cache)
            .env("RAIN_INTERFACES", "0")
            .env("RAIN_TIMINGS", "1")
            .output()
            .unwrap()
    };
    let run = |text: &str| {
        std::fs::write(dir.join("p.rn"), text).unwrap();
        let out = rain_timed(&["run", "p.rn"], &dir, &cache);
        ok(&out);
        out
    };
    run(v1);
    // (The same text again would skip the build: nothing changed.)
    assert!(loaded(&run(&format!("# note\n{v1}"))) > 0);
    // A function added first: every other one is numbered one more.
    run(&v2);
    let out = run(&v2.replace("z(0)", "z(1)"));
    assert!(loaded(&out) > 0);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "21\n1\n");
    // Back to the first version, and forth again: each loads its own.
    let out = run(v1);
    assert!(loaded(&out) > 0, "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "21\n");
    let out = run(&v2.replace("z(0)", "z(2)"));
    assert!(loaded(&out) > 0);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "21\n2\n");
}

/// A link whose command (objects, flags, output name) is the same as the
/// one that wrote the output, while the output is as it left it, is
/// skipped; a changed or missing output is linked again.
#[test]
fn unchanged_links_are_skipped() {
    let src = "def double(n : Int64) : Int64 = n * 2\n\n\
               test \"double\" do\n  assert_eq(double(2), 4)\nend\n";
    let dir = scratch("link_skip", &[("d.rn", src)]);
    let cache = dir.join("cache");
    let skipped = |out: &Output| {
        ok(out);
        String::from_utf8_lossy(&out.stderr).contains("timing: link skipped")
    };
    assert!(!skipped(&rain_timed(&["test", "d.rn"], &dir, &cache)));
    // Moved: nothing compiled, nothing linked.
    std::fs::write(dir.join("d.rn"), format!("# moved\n{src}")).unwrap();
    assert!(skipped(&rain_timed(&["test", "d.rn"], &dir, &cache)));
    let bins: Vec<PathBuf> = std::fs::read_dir(cache.join("test"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .map(|p| p.join("d"))
        .collect();
    assert_eq!(bins.len(), 1);
    // A binary that changed since, or is gone, is linked again.
    let bytes = std::fs::read(&bins[0]).unwrap();
    std::fs::write(&bins[0], &bytes[..bytes.len() / 2]).unwrap();
    assert!(!skipped(&rain_timed(&["test", "d.rn"], &dir, &cache)));
    assert_eq!(std::fs::read(&bins[0]).unwrap(), bytes);
    std::fs::remove_file(&bins[0]).unwrap();
    assert!(!skipped(&rain_timed(&["test", "d.rn"], &dir, &cache)));
    assert!(skipped(&rain_timed(&["test", "d.rn"], &dir, &cache)));
}

/// Library drops (the standard library) are built the same way whichever
/// command builds them first: a test binary is byte for byte the same from
/// an empty cache as from one `rain run` filled, though `rain test`'s own
/// units have relative panic sites and `rain run`'s don't.
#[test]
fn test_binaries_do_not_depend_on_the_cache() {
    let src = "def double(n : Int64) : Int64 = n * 2\n\nputs double(2)\n\n\
               test \"double\" do\n  assert_eq(double(2), 4)\nend\n";
    let dir = scratch("test_repro", &[("d.rn", src)]);
    let binary = |cache: &Path| -> Vec<u8> {
        let dirs: Vec<_> = std::fs::read_dir(cache.join("test"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(dirs.len(), 1, "{dirs:?}");
        std::fs::read(dirs[0].join("d")).unwrap()
    };
    let one = dir.join("cache1");
    ok(&rain(&["test", "d.rn"], &dir, &one));
    let two = dir.join("cache2");
    ok(&rain(&["run", "d.rn"], &dir, &two));
    ok(&rain(&["test", "d.rn"], &dir, &two));
    assert!(binary(&one) == binary(&two), "the test binaries differ");
}

/// A release test build gives internal linkage to the drop's functions
/// that only their own unit calls (`codegen::internalize`), and a test in
/// `test/` calling one counts: `big` isn't copied into the test, whose
/// body is too big to copy into the test list's unit either, so it links
/// to `big` by name. (No doc example calls it: doc tests are drop 0's.)
#[test]
fn test_folder_calls_keep_functions_external() {
    let body: String = (0..60)
        .map(|i| format!("  if x > {i}\n    t += x * {i}\n  end\n"))
        .collect();
    let checks: String = (0..80)
        .map(|i| format!("  assert(Calc.big({i}) >= 0)\n"))
        .collect();
    let dir = scratch(
        "test_folder_external",
        &[
            ("rain.yml", "name: calc\nedition: \"2026\"\n"),
            (
                "src/calc.rn",
                &format!("def big(x : Int64) : Int64\n  t = 0_i64\n{body}  t\nend\n"),
            ),
            (
                "test/calc_test.rn",
                &format!("test \"big\" do\n{checks}end\n"),
            ),
        ],
    );
    ok(&rain(&["test", "--release"], &dir, &dir.join("cache")));
}

/// C functions take any number of arguments (the interpreter, which
/// called C through registers only, took at most 8 integer and 8 float
/// ones): ten integers and nine floats, some of them on the stack.
#[test]
fn c_calls_with_many_arguments() {
    let dir = scratch(
        "many_c_args",
        &[(
            "many.c",
            "long many(long a, long b, long c, long d, long e, long f, long g, long h, long i, long j) {\n  return a + 2*b + 3*c + 4*d + 5*e + 6*f + 7*g + 8*h + 9*i + 10*j;\n}\ndouble fsum(double a, double b, double c, double d, double e, double f, double g, double h, double i) {\n  return a + b + c + d + e + f + g + h + 10 * i;\n}\n",
        )],
    );
    let lib = dir.join("libmany.a");
    let obj = dir.join("many.o");
    let cc = Command::new("cc")
        .args(["-c", "-fPIC", "-o"])
        .arg(&obj)
        .arg(dir.join("many.c"))
        .output()
        .unwrap();
    assert!(
        cc.status.success(),
        "{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    let ar = Command::new("ar")
        .arg("rcs")
        .arg(&lib)
        .arg(&obj)
        .output()
        .unwrap();
    assert!(
        ar.status.success(),
        "{}",
        String::from_utf8_lossy(&ar.stderr)
    );
    let src = format!(
        "@[Link(\"many\", ldflags: \"-L{}\")]\nlib LibMany\n  fun many(a : Int64, b : Int64, c : Int64, d : Int64, e : Int64, f : Int64, g : Int64, h : Int64, i : Int64, j : Int64) : Int64\n  fun fsum(a : Float64, b : Float64, c : Float64, d : Float64, e : Float64, f : Float64, g : Float64, h : Float64, i : Float64) : Float64\nend\n\nunsafe do\n  puts LibMany.many(1, 1, 1, 1, 1, 1, 1, 1, 1, 1)\n  puts LibMany.many(0, 0, 0, 0, 0, 0, 0, 0, 0, 2)\n  puts LibMany.fsum(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.5)\nend\n",
        dir.display()
    );
    std::fs::write(dir.join("app.rn"), src).unwrap();
    for mode in [&["run", "app.rn"][..], &["run", "--release", "app.rn"][..]] {
        let out = rain(mode, &dir, &dir.join("cache"));
        ok(&out);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "55\n20\n13.0\n",
            "{mode:?}"
        );
    }
}

#[test]
fn compile_errors_stop_the_build() {
    let dir = scratch("bad", &[("bad.rn", "puts 1 + \"a\"\n")]);
    let out = rain(&["build", "bad.rn"], &dir, &dir.join("cache"));
    assert_eq!(out.status.code(), Some(1));
    assert!(!dir.join("bad").exists());
}

#[test]
fn missing_c_function_is_reported_before_running() {
    let dir = scratch(
        "missing_c",
        &[(
            "app.rn",
            "lib LibM\n  fun cube_root(x : Float64) : Float64\nend\n\nputs \"start\"\nunsafe do\n  puts LibM.cube_root(8.0)\nend\n",
        )],
    );
    let out = rain(
        &["run", "--format=json", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    assert_eq!(out.status.code(), Some(1));
    // Nothing ran.
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(v["diagnostics"][0]["code"], "E0906");
    assert_eq!(v["diagnostics"][0]["span"]["line"], 2);
}

/// Each unit's (name, compiled, from_library), from `--format json`.
fn units(out: &Output) -> Vec<(String, bool, bool)> {
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    v["units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            (
                u["name"].as_str().unwrap().to_string(),
                u["compiled"] == true,
                u["from_library"] == true,
            )
        })
        .collect()
}

/// Two drops' types of the same name stay apart natively: their drop and
/// clone helpers are named after them, so before the names carried their
/// namespaces a `Request` holding an `Http::Request` dropped itself forever
/// (found porting a web framework).
#[test]
fn same_type_names_in_two_drops() {
    let dir = scratch(
        "same_names",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  wrap:\n    path: ../wrap\n",
            ),
            (
                "app/src/main.rn",
                "require \"wrap\"\n\n@[Derive(Clone)]\nstruct Request\n  getter name : String\nend\n\nr = Wrap.make\nmine = Request.new(\"mine\")\nputs r.note\nputs r.http.path\nputs mine.clone.name\n",
            ),
            ("wrap/rain.yml", "name: wrap\nedition: \"2026\"\n"),
            (
                "wrap/src/wrap.rn",
                "require \"http\"\n\nstruct Request\n  getter http : Http::Request\n  getter note : String\nend\n\ndef make : Request = Request.new(Http::Request.new(\"GET\", \"/x\", \"HTTP/1.1\", {\"a\" => \"b\"}, \"body\"), \"note\")\n",
            ),
        ],
    );
    let app = dir.join("app");
    let out = rain(&["build"], &app, &dir.join("cache"));
    ok(&out);
    let run = Command::new(app.join("bin/app")).output().unwrap();
    assert!(run.status.success(), "{run:?}");
    assert_eq!(String::from_utf8_lossy(&run.stdout), "note\n/x\nmine\n");
}

/// A union's members are kept in one order, which numbers their tags and
/// spells the symbols of generic code instantiated with it. It used to be
/// the order of the types' ids, which depends on the order a program loads
/// its drops: here `app_b` requires `dep_m` first, `app_a` doesn't, so
/// `LibL::Good | DepM::Err` came out in opposite orders. A dependency's
/// library is keyed by its own files, so the second app linked the
/// library's objects built for the first: an undefined
/// `Hash(String, LibL::Good | DepM::Err)#[]=` (Reflect's CLI suite on a
/// cold cache, 2026-11-15), and, with no symbol to catch it, a `Good` read
/// back as a `DepM::Err`. Each app built alone was fine. Procs had the
/// same fault: named by their id in the whole program, a library's
/// `rn.lib_l.procN` could also be the name of the other program's proc in
/// an instance of `gen`. So the library must compile to the same objects
/// whichever program builds it.
#[test]
fn libraries_are_the_same_whichever_program_builds_them() {
    let lib = "require \"dep_m\"\n\nstruct Good\n  getter n : Int64\nend\n\nalias Reply = Good | DepM::Err\n\ndef make : Hash(String, Reply)\n  h = {} of String => Reply\n  h[\"a\"] = Good.new(1)\n  h[\"b\"] = DepM::Err.new(\"bad\")\n  h\nend\n\ndef has(h : Hash(String, Reply), k : String) : Bool = h.has_key?(k)\n\ndef describe(h : Hash(String, Reply), k : String) : String = h[k].is_a?(Good) ? \"good\" : \"err\"\n\ndef one(good : Bool) : Reply\n  if good\n    Good.new(7)\n  else\n    DepM::Err.new(\"seven\")\n  end\nend\n\ndef plain : Int64\n  f = ->(x : Int64) { x + 1 }\n  f.call(1)\nend\n\ndef gen(v : T) : Int64 forall T\n  g = ->(x : Int64) { x + 2 }\n  g.call(1)\nend\n";
    let body = "puts LibL.gen(1) + LibL.gen(\"a\") + LibL.plain\nh = LibL.make\nputs LibL.has(h, \"a\")\nputs LibL.describe(h, \"a\")\nputs LibL.describe(h, \"b\")\nr = LibL.one(true)\nputs r.is_a?(LibL::Good) ? \"good\" : \"err\"\n";
    let main_a = format!("require \"lib_l\"\n\n{body}");
    // `base64` numbers more functions before `lib_l`'s.
    let main_b = format!(
        "require \"base64\"\nrequire \"dep_m\"\nrequire \"lib_l\"\n\nputs Base64.strict_encode(\"x\")\nputs DepM::Err.new(\"x\").message\n{body}"
    );
    let dir = scratch(
        "union_order",
        &[
            ("dep_m/rain.yml", "name: dep_m\nedition: \"2026\"\n"),
            (
                "dep_m/src/dep_m.rn",
                "struct Err\n  getter message : String\nend\n",
            ),
            (
                "lib_l/rain.yml",
                "name: lib_l\nedition: \"2026\"\ndependencies:\n  dep_m:\n    path: ../dep_m\n",
            ),
            ("lib_l/src/lib_l.rn", lib),
            (
                "app_a/rain.yml",
                "name: app_a\nedition: \"2026\"\ndependencies:\n  lib_l:\n    path: ../lib_l\n",
            ),
            ("app_a/src/main.rn", &main_a),
            (
                "app_b/rain.yml",
                "name: app_b\nedition: \"2026\"\ndependencies:\n  dep_m:\n    path: ../dep_m\n  lib_l:\n    path: ../lib_l\n",
            ),
            ("app_b/src/main.rn", &main_b),
        ],
    );
    let want = "8\ntrue\ngood\nerr\ngood\n";
    // Each flavor builds `lib_l` once, for the first app; the second
    // links that library's objects.
    let shared = dir.join("cache");
    for flavor in [&["run"][..], &["run", "--release"][..]] {
        for (app, first) in [("app_a", ""), ("app_b", "eA==\nx\n")] {
            let out = rain(flavor, &dir.join(app), &shared);
            ok(&out);
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                format!("{first}{want}"),
                "{app} ({flavor:?})"
            );
        }
    }
    // `app_b` alone builds `lib_l` (its dev flavor) with objects that
    // define and use the same symbols as those `app_a` built (their IR
    // may differ in what stays private, such as a proc's vtable's name).
    let alone = dir.join("cache_b");
    let out = rain(&["run"], &dir.join("app_b"), &alone);
    ok(&out);
    let symbols = |cache: &Path| -> std::collections::BTreeMap<String, Vec<String>> {
        files_under(&cache.join("libs"))
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("lib_l-")
            })
            .map(|p| {
                let v: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
                let mut names = Vec::new();
                for u in v["units"].as_array().unwrap() {
                    let o = cache.join("objects").join(u["object"].as_str().unwrap());
                    let nm = Command::new("nm").arg("-g").arg(&o).output().unwrap();
                    assert!(nm.status.success(), "{nm:?}");
                    for line in String::from_utf8_lossy(&nm.stdout).lines() {
                        let mut parts = line.split_whitespace().rev();
                        if let (Some(name), Some(kind)) = (parts.next(), parts.next()) {
                            names.push(format!("{kind} {name}"));
                        }
                    }
                }
                names.sort();
                (p.file_name().unwrap().to_string_lossy().into_owned(), names)
            })
            .collect()
    };
    let (first, b) = (symbols(&shared), symbols(&alone));
    assert_eq!(b.len(), 1, "{b:?}");
    for (name, syms) in &b {
        // A proc's own symbol is among them (`plain`'s).
        assert!(
            syms.iter()
                .any(|s| s.contains(".proc") || s.contains(".block0.")),
            "{syms:?}"
        );
        assert_eq!(Some(syms), first.get(name), "{name}");
    }
}

#[test]
fn dependencies_compile_once_into_libraries() {
    let dir = scratch(
        "libraries",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  geometry:\n    path: ../geometry\n",
            ),
            (
                "app/src/main.rn",
                "require \"geometry\"\n\nputs Geometry.square(4)\n",
            ),
            ("geometry/rain.yml", "name: geometry\nedition: \"2026\"\n"),
            (
                "geometry/src/geometry.rn",
                "def square(n : Int64) : Int64 = n * n\n",
            ),
        ],
    );
    let app = dir.join("app");
    let cache = dir.join("cache");
    let first = rain(&["build", "--format=json"], &app, &cache);
    ok(&first);
    let all = units(&first);
    assert!(all.iter().all(|u| u.1 && !u.2), "{all:?}");
    // The dependency's library and metadata exist.
    // In the compiler build's own folder (`libs/ID/`, docs/cache.md).
    let libs = files_under(&cache.join("libs"));
    let meta = libs
        .iter()
        .find(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("geometry-"))
        })
        .expect("geometry metadata");
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(meta).unwrap()).unwrap();
    assert_eq!(meta["drop"], "geometry");
    assert_eq!(meta["public"]["functions"][0]["name"], "square");
    assert_eq!(meta["public"]["functions"][0]["returns"], "Int64");

    // Editing the app: geometry and core come from their libraries.
    std::fs::write(
        app.join("src/main.rn"),
        "require \"geometry\"\n\nputs Geometry.square(5)\n",
    )
    .unwrap();
    let second = rain(&["build", "--format=json"], &app, &cache);
    ok(&second);
    for (name, compiled, from_library) in units(&second) {
        if name == "src/main.rn" {
            assert!(compiled && !from_library);
        } else if name.starts_with("<generic instances>") {
            // The app's instances of generic code (core's included, in
            // parts when there are many) come from the object cache when
            // they're unchanged.
            assert!(!compiled && !from_library);
        } else {
            assert!(!compiled && from_library, "{name}");
        }
    }
    let out = Command::new(app.join("bin/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "25\n");

    // Editing the dependency rebuilds its library.
    std::fs::write(
        dir.join("geometry/src/geometry.rn"),
        "def square(n : Int64) : Int64 = n * n * 2\n",
    )
    .unwrap();
    let third = rain(&["build", "--format=json"], &app, &cache);
    ok(&third);
    let geo: Vec<_> = units(&third)
        .into_iter()
        .filter(|u| u.0.contains("geometry"))
        .collect();
    assert!(geo.iter().all(|u| u.1 && !u.2), "{geo:?}");
    let out = Command::new(app.join("bin/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "50\n");
}

#[test]
fn drop_panics_name_the_value_in_json() {
    let dir = scratch(
        "drop_panic_json",
        &[(
            "drop.rn",
            "struct Fragile\n  @name : String\n  @n : Int64\n\n  def finalize\n    x = 10 // @n\n  end\nend\n\ndef work : Nil\n  f = Fragile.new(name: \"f\", n: 0)\nend\n\nwork\n",
        )],
    );
    let cache = dir.join("cache");
    let dev = rain(&["run", "--format=json", "drop.rn"], &dir, &cache);
    let release = rain(
        &["run", "--release", "--format=json", "drop.rn"],
        &dir,
        &cache,
    );
    let d: serde_json::Value = serde_json::from_slice(&dev.stderr).unwrap();
    let r: serde_json::Value = serde_json::from_slice(&release.stderr).unwrap();
    assert_eq!(d, r);
    let p = &d["diagnostics"][0];
    assert_eq!(p["label"], "`f` is dropped here, as `work` ends");
    assert_eq!(p["span"]["line"], 12);
    assert_eq!(p["secondary"][0]["message"], "`f` was created here");
    assert_eq!(p["secondary"][0]["span"]["line"], 11);
}

/// A type that holds itself through a `Hash`, met first as that hash's
/// value, was taken for one with nothing to free, so each such value
/// leaked (2026-12-27).
#[test]
fn a_type_holding_a_hash_of_itself_is_freed() {
    let dir = scratch("hash_of_itself", &[("tree.rn", HASH_OF_ITSELF_RN)]);
    let cache = dir.join("cache");
    ok(&rain(&["build", "tree.rn"], &dir, &cache));
    let out = Command::new(dir.join("tree"))
        .env("RAIN_CHECK_LEAKS", "1")
        .output()
        .unwrap();
    ok(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2\n1\n1\n");
}

const HASH_OF_ITSELF_RN: &str = r#"enum Value
  Int(value : Int64)
  Map(value : Hash(String, Value))
end

enum ByNumber
  Int(value : Int64)
  Map(value : Hash(Int64, ByNumber))
end

struct Node
  getter kids : Hash(String, Node)
end

def inner : Hash(String, Value) = {"b" => Value::Int(1)}

v = {"a" => Value::Map(inner), "c" => Value::Int(2)}
puts v.size
n = ByNumber::Map({1 => ByNumber::Int(1)})
puts n.is_a?(ByNumber::Map) ? 1 : 0
puts Node.new({"k" => Node.new({} of String => Node)}).kids.size
"#;

/// A size too large to allocate ends the program as out of memory in both
/// modes. Before the 2026-10-30 security review, `resize!` with 2^61
/// elements wrapped the byte count and wrote past a 1-byte buffer
/// (ASan: heap-buffer-overflow), and dev mode panicked inside Rust.
/// Out of descriptors (`ulimit -n 64`): pairs,
/// processes, listeners, files and pipes fail with `IoError`s, and work
/// again once some are closed. `Process.run` closed none of the pipes it
/// had made when a later one failed, so they stayed open (2026-11-02).
#[test]
#[cfg(unix)]
fn running_out_of_descriptors_is_an_io_error() {
    let dir = scratch(
        "emfile",
        &[("emfile.rn", EMFILE_RN), ("leak.rn", EMFILE_LEAK_RN)],
    );
    let cache = dir.join("cache");
    ok(&rain(&["build", "emfile.rn"], &dir, &cache));
    ok(&rain(&["build", "leak.rn"], &dir, &cache));
    let run = |prog: &str| {
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!("ulimit -n 64 && RAIN_CHECK_LEAKS=1 ./{prog}"))
            .current_dir(&dir)
            .output()
            .unwrap();
        ok(&out);
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    assert_eq!(
        run("emfile"),
        "pairs failed: 1\nrun: io error\nlisten: io error\nfile: io error\nstart: io error\nrun again: ran 0\npair again: ping\n"
    );
    assert_eq!(run("leak"), "run: io error\npair after: ok\n");
}

const EMFILE_RN: &str = r#"# With few descriptors left: pairs, processes, connections and files
# fail with IoErrors until some are closed, then work again.
def kind(r : ProcessResult | IoError) : String
  case r
  in ProcessResult then "ran #{r.status}"
  in IoError then "io error"
  end
end

held = [] of UnixStream
fails = 0
while true
  p = UnixStream.pair
  case p
  in IoError
    fails += 1
    break
  in {UnixStream, UnixStream}
    a, b = p
    held.push!(a)
    held.push!(b)
  end
end
puts "pairs failed: #{fails}"
puts "run: #{kind(Process.run("true"))}"
# A pair needs two descriptors, so one may be left: take it, if so, with a
# listener (which one is left differs between macOS and Linux).
listeners = [] of TcpListener
listen_failed = false
while !listen_failed
  server = TcpListener.bind("127.0.0.1", 0)
  case server
  in IoError then listen_failed = true
  in TcpListener then listeners.push!(server)
  end
end
puts "listen: #{listeners.size <= 1 ? "io error" : "ok"}"
f = File.read("/etc/hosts")
puts "file: #{f.is_a?(IoError) ? "io error" : "ok"}"
st = Process.start("true", output: :pipe)
puts "start: #{st.is_a?(IoError) ? "io error" : "ok"}"
# Free some, then everything works again.
k = 0
while k < 10
  _ = held.pop!
  k += 1
end
puts "run again: #{kind(Process.run("true"))}"
p2 = UnixStream.pair
case p2
in IoError then puts "pair again: error"
in {UnixStream, UnixStream}
  x, y = p2
  _ = x.write("ping")
  g = y.read(10)
  puts "pair again: #{g.is_a?(String) ? g : "error"}"
end
"#;

const EMFILE_LEAK_RN: &str = r#"held = [] of UnixStream
while true
  p = UnixStream.pair
  case p
  in IoError then break
  in {UnixStream, UnixStream}
    a, b = p
    held.push!(a)
    held.push!(b)
  end
end
_ = held.pop!
_ = held.pop!
r = Process.run("true")
puts r.is_a?(IoError) ? "run: io error" : "run: ran"
p2 = UnixStream.pair
puts p2.is_a?(IoError) ? "pair after: io error" : "pair after: ok"
"#;

/// A program started with standard output and error closed gets /dev/null
/// there: the socket it made first took number 2, so what it wrote to
/// standard error (panic reports too) went to the peer (Go's CVE-2023-29403).
///
#[test]
#[cfg(unix)]
fn closed_standard_streams_are_dev_null() {
    let src = "def run : String | IoError | Cancelled\n  pair = try UnixStream.pair\n  a, b = pair\n  _ = STDERR.print(\"secret\\n\")\n  puts \"out\"\n  got = b.read(100, deadline: 100.milliseconds)\n  got.is_a?(String) ? \"peer read: #{got.strip}\" : \"peer read nothing\"\nend\nr = run\n_ = File.write(\"result.txt\", r.is_a?(String) ? r : \"error\")\n";
    let dir = scratch("closed_fds", &[("fds.rn", src)]);
    ok(&rain(&["build", "fds.rn"], &dir, &dir.join("cache")));
    for closed in ["<&- >&- 2>&-", ">&- 2>&-", "2>&-"] {
        let out = Command::new("sh")
            .arg("-c")
            .arg(format!("./fds {closed}"))
            .current_dir(&dir)
            .output()
            .unwrap();
        ok(&out);
        let got = std::fs::read_to_string(dir.join("result.txt")).unwrap();
        assert_eq!(got, "peer read nothing", "{closed}");
    }
}

#[test]
fn huge_sizes_are_out_of_memory() {
    let cases = [
        (
            "wide.rn",
            "a = [1]\na.resize!(2305843009213693952, 0)\nputs a.size\n",
        ),
        (
            "bytes.rn",
            "a = [1_u8]\na.resize!(9223372036854775807, 0_u8)\nputs a.size\n",
        ),
        ("repeat.rn", "puts (\"abcde\" * 4611686018427387904).size\n"),
    ];
    let files: Vec<(&str, &str)> = cases.to_vec();
    let dir = scratch("huge_sizes", &files);
    let cache = dir.join("cache");
    for (file, _) in cases {
        for args in [
            vec!["run", file],
            vec!["run", "--release", file],
            vec!["run", "--release", "--sanitize", "address", file],
        ] {
            let out = rain(&args, &dir, &cache);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "{args:?}: {stderr}");
            assert!(!stderr.contains("panicked"), "{args:?}: {stderr}");
            assert!(!stderr.contains("buffer-overflow"), "{args:?}: {stderr}");
            // AddressSanitizer's allocator refuses a size that does fit an
            // Int64 itself, before the runtime sees a failed allocation.
            let refused =
                args.contains(&"--sanitize") && stderr.contains("exceeds maximum supported size");
            assert!(
                stderr.contains("rain: out of memory") || refused,
                "{args:?}: {stderr}"
            );
        }
    }
}

/// `rain test --release --sanitize address --fuzz` finds an out-of-bounds
/// write in `unsafe` code, which dev mode can't see, shrinks the input and
/// saves it; the next plain `rain test --release --sanitize address` fails
/// on the saved input.
#[test]
fn release_fuzzing_finds_memory_errors() {
    let dir = scratch(
        "release_fuzz_asan",
        &[(
            "fill.rn",
            r#"lib LibC
  fun strdup(s : String) : UInt8*
  fun strlen(s : UInt8*) : UInt64
  fun free(p : Void*)
end

# Fills a 4-byte copy with `n` bytes and a terminator: past its end when
# n > 3.
def fill(n : Int64) : UInt64
  unsafe do
    p = LibC.strdup("abc")
    i = 0
    while i < n
      p[i] = 65_u8
      i += 1
    end
    p[n] = 0_u8
    size = LibC.strlen(p)
    LibC.free(p)
    size
  end
end

test "in bounds" do
  assert_eq(fill(3), 3_u64)
end

fuzz "fills as many bytes as it's given" do |data : Array(UInt8)|
  assert(fill(data.size.to_i64) == data.size.to_u64) if data.size < 40
end
"#,
        )],
    );
    let cache = dir.join("cache");
    let args = ["test", "--release", "--sanitize", "address", "fill.rn"];
    let mut fuzz = args.to_vec();
    fuzz.extend(["--fuzz", "20"]);
    let out = rain(&fuzz, &dir, &cache);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("in bounds ... ok"), "{stdout}");
    assert!(stdout.contains("heap-buffer-overflow"), "{stdout}");
    assert!(stdout.contains("panic[R0113]"), "{stdout}");
    // Shrunk to the smallest input that writes past the end: 4 bytes.
    assert!(stdout.contains("(4 bytes, saved to"), "{stdout}");
    let saved = std::fs::read_dir(dir.join("test/corpus/fills_as_many_bytes_as_it_s_given"))
        .unwrap()
        .count();
    assert_eq!(saved, 1);
    let again = rain(&args, &dir, &cache);
    let stdout = String::from_utf8_lossy(&again.stdout);
    assert_eq!(again.status.code(), Some(1), "{stdout}");
    assert!(stdout.contains("heap-buffer-overflow"), "{stdout}");
}

/// A C program calls a library's exports from four threads at once: each
/// thread gets a scheduler record, a fiber and an arena stack of its own.
/// They all shared the first thread's, so arenas, `Shared` borrows and
/// scopes corrupted memory or reported a false deadlock (2026-11-02).
#[test]
#[cfg(unix)]
fn exports_from_several_threads() {
    let dir = scratch(
        "export_threads",
        &[
            ("rain.yml", "name: mt\nedition: \"2026\"\n"),
            ("src/mt.rn", MT_RN),
            ("host.c", MT_HOST),
        ],
    );
    let cache = dir.join("cache");
    ok(&rain(&["build", "--lib"], &dir, &cache));
    let cc = Command::new("cc")
        .args(["host.c", "-Llib", "-lmt", "-Wl,-rpath,lib", "-o", "host"])
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&cc);
    for _ in 0..3 {
        let run = Command::new(dir.join("host"))
            .current_dir(&dir)
            .output()
            .unwrap();
        ok(&run);
        assert_eq!(String::from_utf8_lossy(&run.stdout), "bad 0\n");
    }
}

const MT_RN: &str = r#"# Exports a C host calls from several threads at once.
@[Export("mt_arena")]
def work_arena(n : Int64) : Int64
  total = 0_i64
  arena do
    a = [] of String
    i = 0_i64
    while i < n
      a.push!("x#{i}")
      i += 1
    end
    total = a.size
  end
  total
end

@[Export("mt_shared")]
def work_shared(n : Int64) : Int64
  s = Shared.new(Atomic.new(0))
  i = 0_i64
  while i < n
    s.borrow.add(1)
    i += 1
  end
  s.borrow.get
end

@[Export("mt_scope")]
def work_scope(n : Int64) : Int64
  r = scope do |s|
    f = s.spawn { n * 2 }
    g = s.spawn { n * 3 }
    f.wait + g.wait
  end
  r
end

@[Export("mt_parallel")]
def work_parallel(n : Int64) : Int64
  total = Shared.new(Atomic.new(0))
  scope(parallel: true) do |s|
    i = 0
    while i < 8
      s.spawn do
        total.borrow.add(n)
      end
      i += 1
    end
  end
  total.borrow.get
end
"#;

const MT_HOST: &str = r#"#include <pthread.h>
#include <stdio.h>
#include <stdint.h>
int64_t mt_arena(int64_t); int64_t mt_shared(int64_t); int64_t mt_scope(int64_t); int64_t mt_parallel(int64_t);
static void *run(void *arg) {
  long bad = 0;
  for (int i = 0; i < 300; i++) {
    if (mt_arena(50) != 50) bad++;
    if (mt_shared(20) != 20) bad++;
    if (mt_scope(7) != 35) bad++; if (mt_parallel(3) != 24) bad++;
  }
  return (void *)bad;
}
int main(void) {
  pthread_t t[4];
  for (int i = 0; i < 4; i++) pthread_create(&t[i], 0, run, 0);
  long bad = 0;
  for (int i = 0; i < 4; i++) { void *r; pthread_join(t[i], &r); bad += (long)r; }
  printf("bad %ld\n", bad);
  return bad != 0;
}
"#;

/// `rain build --lib`: the example library builds with its
/// header, and a C program and a Python script (through ctypes) call it.
#[test]
fn exported_functions_from_c_and_python() {
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/export");
    let dir = scratch("export_example", &[]);
    for f in ["rain.yml", "src/rainmath.rn", "main.c", "main.py"] {
        let to = dir.join(f);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(example.join(f), to).unwrap();
    }
    let cache = dir.join("cache");
    ok(&rain(&["build", "--lib"], &dir, &cache));
    // Only the exports are public, and code they don't reach is left out.
    //
    let lib = if cfg!(target_os = "macos") {
        "lib/librainmath.dylib"
    } else {
        "lib/librainmath.so"
    };
    let size = std::fs::metadata(dir.join(lib)).unwrap().len();
    assert!(size < 150_000, "the library is {size} bytes");
    let nm_args: &[&str] = if cfg!(target_os = "macos") {
        &["-gU"]
    } else {
        &["-D", "--defined-only"]
    };
    let nm = Command::new("nm")
        .args(nm_args)
        .arg(lib)
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&nm);
    let mut exported: Vec<String> = String::from_utf8_lossy(&nm.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().last())
        .map(|n| n.trim_start_matches('_').to_string())
        .collect();
    exported.sort();
    assert_eq!(
        exported,
        [
            "rainmath_add",
            "rainmath_fib",
            "rainmath_free_string",
            "rainmath_greet",
            "rainmath_is_prime",
            "rainmath_mean"
        ]
    );
    let header = std::fs::read_to_string(dir.join("lib/rainmath.h")).unwrap();
    assert!(
        header.contains("char * rainmath_greet(const char * name);"),
        "{header}"
    );
    assert!(
        header.contains("void rainmath_free_string(char *s);"),
        "{header}"
    );
    let cc = Command::new("cc")
        .args([
            "main.c",
            "-Ilib",
            "-Llib",
            "-lrainmath",
            "-Wl,-rpath,lib",
            "-o",
            "main",
        ])
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&cc);
    let want = "add(2, 3) = 5\nfib(50) = 12586269025\nis_prime(97) = true\nmean = 3.33\nHello, C! (1 letters)\n";
    let run = Command::new(dir.join("main"))
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&run);
    assert_eq!(String::from_utf8_lossy(&run.stdout), want);
    if let Ok(py) = Command::new("python3")
        .arg("main.py")
        .current_dir(&dir)
        .output()
    {
        ok(&py);
        assert_eq!(
            String::from_utf8_lossy(&py.stdout),
            "add(2, 3) = 5\nfib(50) = 12586269025\nis_prime(97) = True\nmean = 3.33\nHello, Python! (6 letters)\n"
        );
    }
}

/// Whether the WASI tools are here (Wasmtime and a WASI sysroot); the WASM
/// tests are skipped without them, as on CI.
fn wasi_tools() -> bool {
    let sysroot = std::env::var_os("RAIN_WASI_SYSROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/opt/homebrew/opt/wasi-libc/share/wasi-sysroot"));
    let wasmtime = Command::new("wasmtime").arg("--version").output();
    if sysroot.is_dir() && wasmtime.is_ok_and(|o| o.status.success()) {
        true
    } else {
        eprintln!("skipped: needs wasmtime and a WASI sysroot (docs/native.md)");
        false
    }
}

/// `rain build --target wasm32-wasi`: the example module
/// prints what dev mode prints under Wasmtime, and its exports can be
/// called.
#[test]
fn wasm_example_runs_in_wasmtime() {
    if !wasi_tools() {
        return;
    }
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/wasm/hello.rn");
    let dir = scratch("wasm_example", &[]);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(example, dir.join("hello.rn")).unwrap();
    let cache = dir.join("cache");
    let dev = rain(&["run", "hello.rn"], &dir, &cache);
    ok(&dev);
    ok(&rain(
        &["build", "--target", "wasm32-wasi", "hello.rn"],
        &dir,
        &cache,
    ));
    let run = Command::new("wasmtime")
        .arg("hello.wasm")
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&run);
    assert_eq!(run.stdout, dev.stdout);
    let fib = Command::new("wasmtime")
        .args(["--invoke", "hello_fib", "hello.wasm", "50"])
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&fib);
    assert_eq!(String::from_utf8_lossy(&fib.stdout).trim(), "12586269025");
}

/// An `Atomic` in a constant is the same one at each read on WASM too.
#[test]
fn wasm_changes_an_atomic_constant_in_place() {
    if !wasi_tools() {
        return;
    }
    let src =
        "COUNT = Atomic.new(0)\n\ndef hit : Nil\n  COUNT.add(1)\nend\n\nhit\nhit\nputs COUNT.get\n";
    let dir = scratch("wasm_atomic_constant", &[("app.rn", src)]);
    let out = rain(
        &["run", "--release", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    ok(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2\n");
}

/// `require "crypto"` on WASM: bcrypt and `Subtle`, written in Rain, run
/// under Wasmtime; AES-GCM, which calls OpenSSL, is E0910 once, where the
/// program calls it.
#[test]
fn wasm_runs_bcrypt_but_not_openssl() {
    if !wasi_tools() {
        return;
    }
    let dir = scratch(
        "wasm_bcrypt",
        &[
            (
                "app.rn",
                "require \"crypto\"\n\np = Crypto::Bcrypt::Password.parse(\"$2a$05$CCCCCCCCCCCCCCCCCCCCC.E5YPO9kmyuRGyh0XouQYb4YMJKvyOeW\")\nputs p.is_a?(Crypto::Bcrypt::Password) && p.verify(\"U*U\")\nputs Crypto::Subtle.constant_time_compare(\"a\", \"b\")\n",
            ),
            (
                "aes.rn",
                "require \"crypto\"\n\nkey = Crypto::Aes256Gcm.from_key(Crypto::Aes256Gcm.random_key)\nputs key.is_a?(Crypto::Aes256Gcm) && key.seal(\"x\".bytes).is_a?(Array(UInt8))\n",
            ),
        ],
    );
    let cache = dir.join("cache");
    ok(&rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &cache,
    ));
    let run = Command::new("wasmtime")
        .arg("app.wasm")
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&run);
    assert_eq!(String::from_utf8_lossy(&run.stdout), "true\nfalse\n");
    let out = rain(
        &["build", "--target", "wasm32-wasi", "aes.rn"],
        &dir,
        &cache,
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[E0910]: encryption (`require \"crypto\"`'s AES-GCM and PBKDF2, OpenSSL) isn't available on WASM"),
        "{stderr}"
    );
    assert!(stderr.contains("aes.rn:4:"), "{stderr}");
    assert_eq!(stderr.matches("error[E0910]").count(), 1, "{stderr}");
}

/// `require "base64"` on WASM: its loops are C, but in Rain's own runtime,
/// so they run there too.
#[test]
fn wasm_runs_base64() {
    if !wasi_tools() {
        return;
    }
    let dir = scratch(
        "wasm_base64",
        &[(
            "app.rn",
            "require \"base64\"\n\ntext = \"Rain and lit \" * 9\nputs Base64.strict_encode(\"Rain!\")\nputs Base64.decode_string(Base64.encode(text)) == text\nputs Base64.decode(\"a!\").is_a?(Base64::DecodeError)\n",
        )],
    );
    let cache = dir.join("cache");
    ok(&rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &cache,
    ));
    let run = Command::new("wasmtime")
        .arg("app.wasm")
        .current_dir(&dir)
        .output()
        .unwrap();
    ok(&run);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "UmFpbiE=\ntrue\ntrue\n"
    );
}

/// On wasm32, where sizes are 32 bits, a buffer near 4 GiB inside an
/// arena is out of memory: the arena's rounding up wrapped it to almost
/// nothing, and the buffer was written past its end until the module
/// trapped at the end of linear memory (2026-11-03).
#[test]
fn wasm_huge_buffer_in_an_arena_is_out_of_memory() {
    if !wasi_tools() {
        return;
    }
    let src =
        "n = 0\narena do\n  a = [0_u8]\n  a.resize!(4294967290, 7_u8)\n  n = a.size\nend\nputs n\n";
    let dir = scratch("wasm_arena_huge", &[("huge.rn", src)]);
    let out = rain(
        &["run", "--release", "--target", "wasm32-wasi", "huge.rn"],
        &dir,
        &dir.join("cache"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(stderr.contains("rain: out of memory"), "{stderr}");
    assert!(!stderr.contains("out of bounds memory access"), "{stderr}");
}

/// Programs from tests/run-pass print the same on WASM, panics included.
#[test]
fn run_pass_programs_on_wasm() {
    if !wasi_tools() {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/run-pass");
    let cache = scratch("wasm_run_pass", &[]).join("cache");
    for name in [
        "hello",
        "strings/methods",
        "strings/bytes",
        "strings/index_parse",
        "ranges_tuples/ranges",
        "ranges_tuples/tuples",
        "m11/json",
        "derives/basics",
        "errors/try",
        "shared/tree",
        "unions/ownership",
        "numbers/widths",
        "numbers/bases",
        "csv/report",
        "string_scanner/lexer",
        "deque/kinds",
        "big/numbers",
        "panics/int_overflow",
        // wasi-libc's math library (musl's) rounds as macOS's and glibc's
        // do at the precision the test prints.
        "math/functions",
        "static_array/basics",
        "static_array/generic",
    ] {
        let file = root.join(format!("{name}.rn"));
        let want = std::fs::read_to_string(root.join(format!("{name}.stdout"))).unwrap();
        let dir = file.parent().unwrap();
        let out = rain(
            &[
                "run",
                "--release",
                "--target",
                "wasm32-wasi",
                file.file_name().unwrap().to_str().unwrap(),
            ],
            dir,
            &cache,
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            stdout,
            want,
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// `rain run --target wasm32-wasi` gives the module only what its code
/// uses (security review finding 29): the current folder with `fs.read`
/// or `fs.write`, the environment with `env`, and neither to a program
/// that uses neither, whatever a single file is allowed.
#[test]
fn wasm_gets_only_what_it_uses() {
    if !wasi_tools() {
        return;
    }
    let dir = scratch(
        "wasm_grants",
        &[
            ("data.txt", "from the folder"),
            (
                "reads.rn",
                "r = File.read(\"data.txt\")\nputs r.is_a?(String) ? r : \"no file\"\n",
            ),
            ("env.rn", "puts ENV.fetch(\"RAIN_WASM_PROBE\", \"unset\")\n"),
            ("plain.rn", "puts \"hi\"\n"),
        ],
    );
    let cache = dir.join("cache");
    let run = |file: &str| {
        let out = Command::new(rain_bin())
            .args(["run", "--release", "--target", "wasm32-wasi", file])
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", &cache)
            .env("RAIN_WASM_PROBE", "from the environment")
            .output()
            .unwrap();
        ok(&out);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    assert_eq!(run("reads.rn"), "from the folder");
    assert_eq!(run("env.rn"), "from the environment");
    assert_eq!(run("plain.rn"), "hi");
    // What each was given, from the list beside its module.
    let mut grants = std::collections::BTreeMap::new();
    for entry in walk(&cache.join("run")) {
        if entry.extension().is_some_and(|e| e == "grants") {
            let name = entry.file_stem().unwrap().to_string_lossy().to_string();
            grants.insert(name, std::fs::read_to_string(&entry).unwrap());
        }
    }
    assert_eq!(
        grants.get("reads").map(String::as_str),
        Some("fs.read"),
        "{grants:?}"
    );
    assert_eq!(
        grants.get("env").map(String::as_str),
        Some("env"),
        "{grants:?}"
    );
    assert_eq!(
        grants.get("plain").map(String::as_str),
        Some(""),
        "{grants:?}"
    );
    // Run again without a rebuild: the list is still what decides.
    assert_eq!(run("env.rn"), "from the environment");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// The MSVC Windows targets check the program
/// with Windows' C sizes, compile every unit to a COFF object for the
/// target's machine, and stop with E0911 before the runtime and the link,
/// which don't exist yet for them. `rain run` stops after checking.
#[test]
fn windows_targets_compile_coff_objects_and_stop() {
    let dir = scratch(
        "windows_objects",
        &[
            (
                "app.rn",
                "names = [\"a\", \"bb\"]\ntotal = 0\nnames.each { |n| total += n.size }\nputs total\n",
            ),
            // `long` is 32 bits on Windows (LLP64): `LibC::Long` is `Int32`.
            (
                "long.rn",
                "lib LibC\n  fun labs(n : LibC::Long) : LibC::Long\nend\n\nsmall : Int32 = -7\nunsafe do\n  puts LibC.labs(small)\nend\n",
            ),
        ],
    );
    for (target, machine) in [
        ("x86_64-pc-windows-msvc", [0x64, 0x86]),
        ("aarch64-pc-windows-msvc", [0x64, 0xaa]),
    ] {
        let cache = dir.join(format!("cache-{target}"));
        let out = rain(&["build", "--target", target, "app.rn"], &dir, &cache);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains(&format!(
                "error[E0911]: linking for {target} isn't available yet: the program compiled to COFF objects"
            )),
            "{stderr}"
        );
        assert_eq!(stderr.matches("error[").count(), 1, "{stderr}");
        assert!(!dir.join("app").exists() && !dir.join("app.exe").exists());
        // Every object in the cache is COFF for the target's machine: the
        // program's, the core library's, and no runtime.
        let objects: Vec<PathBuf> = files_under(&cache.join("objects"))
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "o"))
            .collect();
        assert!(objects.len() > 10, "{objects:?}");
        for o in &objects {
            let bytes = std::fs::read(o).unwrap();
            assert_eq!(bytes[..2], machine, "{target}: {}", o.display());
        }
        assert!(
            !objects
                .iter()
                .any(|o| o.file_name().unwrap().to_string_lossy().starts_with("rt-")),
            "{objects:?}"
        );
        let out = rain(&["build", "--target", target, "long.rn"], &dir, &cache);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("error[E0911]"), "{stderr}");
        assert!(!stderr.contains("E0408"), "{stderr}");
    }
    // The host's `long` is 64 bits, also after a Windows build used the
    // same cache.
    let cache = dir.join("cache-x86_64-pc-windows-msvc");
    let out = rain(&["build", "long.rn"], &dir, &cache);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("error[E0408]: expected Int64 for argument `n` of `labs`, found Int32"),
        "{stderr}"
    );
    ok(&rain(&["build", "app.rn"], &dir, &cache));
    let run = Command::new(dir.join("app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "3\n");
    // `rain run` can't run a Windows program here.
    let out = rain(
        &[
            "run",
            "--release",
            "--target",
            "x86_64-pc-windows-msvc",
            "app.rn",
        ],
        &dir,
        &cache,
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[E0911]: running a program for x86_64-pc-windows-msvc isn't available yet: the program checked"),
        "{stderr}"
    );
}

/// The `*-pc-windows-gnu` targets make a program.
/// Skipped without llvm-mingw; the program also runs where
/// `RAIN_WINDOWS_RUNNER` says how (docs/native.md).
#[test]
fn windows_gnu_targets_make_programs() {
    let home = std::env::var_os("HOME").unwrap_or_default();
    if std::env::var_os("RAIN_WINDOWS_SYSROOT").is_none()
        && !Path::new(&home).join(".local/share/llvm-mingw").is_dir()
    {
        eprintln!("skipped: needs llvm-mingw (docs/native.md)");
        return;
    }
    let dir = scratch(
        "windows_programs",
        &[
            (
                "app.rn",
                "puts \"naïve ☂\"\nOs.args.each { |a| puts a.inspect }\nputs Math.lgamma(0.5) > 0.57\n",
            ),
            // Holds code that calls OpenSSL and zlib, which it never runs,
            // and C's own `malloc` and `free` beside them.
            (
                "http.rn",
                "require \"http\"\n\nputs Http::Response.text(\"hi\").clone.body\n",
            ),
        ],
    );
    let cache = dir.join("cache");
    std::thread::scope(|s| {
        for (target, machine) in [
            ("x86_64-pc-windows-gnu", [0x64, 0x86]),
            ("aarch64-pc-windows-gnu", [0x64, 0xaa]),
        ] {
            let (dir, cache) = (&dir, &cache);
            s.spawn(move || {
                for (name, args, want) in [
                    (
                        "app",
                        &["a b", "*.rn", "q\"u\\\"ö☂", ""][..],
                        "naïve ☂\n\"a b\"\n\"*.rn\"\n\"q\\\"u\\\\\\\"ö☂\"\n\"\"\ntrue\n",
                    ),
                    ("http", &[], "hi\n"),
                ] {
                    let source = format!("{name}.rn");
                    let exe = format!("{name}-{target}.exe");
                    let build = ["build", "--target", target, "-o", &exe, &source];
                    ok(&rain(&build, dir, cache));
                    let exe = dir.join(exe);
                    let bytes = std::fs::read(&exe).unwrap();
                    let pe = u32::from_le_bytes(bytes[0x3c..0x40].try_into().unwrap()) as usize;
                    assert_eq!(bytes[pe..pe + 4], *b"PE\0\0");
                    assert_eq!(bytes[pe + 4..pe + 6], machine, "{target}");
                    let Some(runner) = std::env::var_os("RAIN_WINDOWS_RUNNER") else {
                        continue;
                    };
                    let run = Command::new(runner).arg(&exe).args(args).output().unwrap();
                    ok(&run);
                    assert_eq!(String::from_utf8_lossy(&run.stdout), want, "{target}");
                }
            });
        }
    });
    // Without `-o`, `NAME.exe`.
    ok(&rain(
        &["build", "--target", "x86_64-pc-windows-gnu", "app.rn"],
        &dir,
        &cache,
    ));
    assert!(dir.join("app.exe").is_file() && !dir.join("app").exists());
}

/// What Windows programs can't do yet (E0910), and a build without
/// llvm-mingw, say so.
#[test]
fn windows_gnu_targets_say_what_is_missing() {
    let dir = scratch(
        "windows_missing",
        &[
            ("app.rn", "puts 1\n"),
            (
                "uses.rn",
                "scope { |s| s.spawn { puts 1 } }\nputs Dir.exists?(\"x\")\nputs ENV[\"A\"]?.inspect\nputs Process.run(\"ls\", [] of String).is_a?(IoError)\n",
            ),
        ],
    );
    let cache = dir.join("cache");
    let build = |file: &str| {
        let out = Command::new(rain_bin())
            .args(["build", "--target", "x86_64-pc-windows-gnu", file])
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", &cache)
            .env("RAIN_WINDOWS_SYSROOT", &dir)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let stderr = build("app.rn");
    assert!(stderr.contains("no llvm-mingw in "), "{stderr}");
    assert!(stderr.contains("RAIN_WINDOWS_SYSROOT"), "{stderr}");
    let stderr = build("uses.rn");
    for what in ["`scope`", "spawning a fiber", "running another program"] {
        let want = format!("error[E0910]: {what} isn't available on Windows yet");
        assert!(stderr.contains(&want), "no {what}: {stderr}");
    }
    assert!(!stderr.contains("files"), "{stderr}");
}

/// Files, paths, `ENV` and time zones as Windows has them
/// (tests/windows/files.rn), where `RAIN_WINDOWS_RUNNER` says how to run it.
#[test]
fn windows_files() {
    let Some(runner) = std::env::var_os("RAIN_WINDOWS_RUNNER") else {
        eprintln!("skipped: no RAIN_WINDOWS_RUNNER (docs/native.md)");
        return;
    };
    let dir = scratch(
        "windows_files",
        &[("app.rn", include_str!("windows/files.rn"))],
    );
    for target in ["x86_64-pc-windows-gnu", "aarch64-pc-windows-gnu"] {
        let out = Command::new(rain_bin())
            .args(["run", "--release", "--target", target, "app.rn"])
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", dir.join("cache"))
            .env("RAIN_WINDOWS_RUNNER", &runner)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{target}: {stderr}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            include_str!("windows/files.stdout"),
            "{target}: {stderr}"
        );
    }
}

/// Fibers, sockets, C calls and running programs are compile errors on WASM, wherever the
/// program reaches them (SPEC §13).
#[test]
fn wasm_rejects_what_it_cannot_run() {
    let dir = scratch(
        "wasm_rejects",
        &[(
            "app.rn",
            "def work : Int64\n  scope do |s|\n    f = s.spawn { 1_i64 }\n    f.wait\n  end\nend\n\nputs work\n",
        )],
    );
    let out = rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[E0910]: `scope` isn't available on WASM"),
        "{stderr}"
    );
    assert!(stderr.contains("app.rn:2:3"), "{stderr}");
    assert!(!dir.join("app.wasm").exists());
    // Running another program, through `Process.run`.
    let dir = scratch(
        "wasm_rejects_exec",
        &[(
            "app.rn",
            "r = Process.run(\"echo\")\nputs r.is_a?(ProcessResult)\n",
        )],
    );
    let out = rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[E0910]: running another program isn't available on WASM"),
        "{stderr}"
    );
    // TLS, reported once where the program calls into it.
    let dir = scratch(
        "wasm_rejects_tls",
        &[(
            "app.rn",
            "require \"tls\"\n\nctx = Tls::Context.client\nputs ctx.is_a?(Tls::Context)\n",
        )],
    );
    let out = rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[E0910]: TLS (`require \"tls\"`, OpenSSL) isn't available on WASM"),
        "{stderr}"
    );
    assert!(stderr.contains("app.rn:3:7"), "{stderr}");
    assert_eq!(stderr.matches("error[E0910]").count(), 1, "{stderr}");
    // Unix domain sockets are sockets too.
    let dir = scratch(
        "wasm_rejects_unix",
        &[(
            "app.rn",
            "c = UnixStream.connect(\"/tmp/rain.sock\")\nputs c.is_a?(IoError)\n",
        )],
    );
    let out = rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[E0910]: sockets isn't available on WASM"),
        "{stderr}"
    );
    assert!(stderr.contains("Net.connect_unix"), "{stderr}");
    // A streaming child, and the host name.
    let dir = scratch(
        "wasm_rejects_start",
        &[(
            "app.rn",
            "p = Process.start(\"echo\", output: :pipe)\nputs p.is_a?(Process)\nputs System.hostname\nputs System.cpu_count\nputs Process.executable_path.nil?\n",
        )],
    );
    let out = rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[E0910]: running another program isn't available on WASM"),
        "{stderr}"
    );
    assert!(
        stderr.contains("error[E0910]: the host name isn't available on WASM"),
        "{stderr}"
    );
    assert!(!stderr.contains("sockets isn't available"), "{stderr}");
    // Catching signals: WASI has none.
    let dir = scratch(
        "wasm_rejects_signals",
        &[(
            "app.rn",
            "w = Signal.watch([Signal::TERM])\nputs w.is_a?(IoError)\n",
        )],
    );
    let out = rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("error[E0910]: catching signals isn't available on WASM"),
        "{stderr}"
    );
    assert!(stderr.contains("Os.signal_watch"), "{stderr}");
    // A standard drop over a C library, reported once where it's called.
    let dir = scratch(
        "wasm_rejects_compress",
        &[(
            "app.rn",
            "require \"compress\"\n\nputs Compress::Gzip.compress_string(\"hi\").size\n",
        )],
    );
    let out = rain(
        &["build", "--target", "wasm32-wasi", "app.rn"],
        &dir,
        &dir.join("cache"),
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains(
            "error[E0910]: compression (`require \"compress\"`, zlib) isn't available on WASM"
        ),
        "{stderr}"
    );
    assert!(stderr.contains("app.rn:3:"), "{stderr}");
    assert_eq!(stderr.matches("error[E0910]").count(), 1, "{stderr}");
}

/// Native links drop code nothing calls: a hello world is
/// small.
#[test]
fn hello_world_is_small() {
    let dir = scratch("small_hello", &[("hello.rn", "puts \"Hello world\"\n")]);
    ok(&rain(&["build", "hello.rn"], &dir, &dir.join("cache")));
    let size = std::fs::metadata(dir.join("hello")).unwrap().len();
    // Linux's linker keeps the unwind tables and symbols of functions it drops.
    let most = if cfg!(target_os = "linux") {
        130_000
    } else {
        100_000
    };
    assert!(size < most, "hello world is {size} bytes");
    let out = Command::new(dir.join("hello")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Hello world\n");
}

/// Fibers switch when GCC compiles the runtime, as it does on a Linux
/// machine without the LLVM Rain was built with (`cc()`). GCC ignores
/// `naked` on aarch64 and dropped the parameters of a switch written as a C
/// function, so every program that spawned a fiber crashed.
#[test]
fn fibers_with_gcc() {
    // macOS's `gcc` is clang.
    let gcc = Command::new("gcc").arg("--version").output();
    if !gcc.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("Free Software Foundation")) {
        eprintln!("skipping: no GCC");
        return;
    }
    let dir = scratch("gcc_fibers", &[("fibers.rn", GCC_FIBERS)]);
    for mode in [&["run"][..], &["run", "--release"]] {
        let out = Command::new(rain_bin())
            .args(mode)
            .arg("fibers.rn")
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", dir.join("cache"))
            .env("CC", "gcc")
            .output()
            .unwrap();
        ok(&out);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "42\n450.0\n",
            "{mode:?}"
        );
    }
}

/// Two fibers that finish at once, then ten that each keep a float and a
/// count across 10 switches: 10 * (0 + 1 + ... + 9) = 450.
const GCC_FIBERS: &str = "\
scope do |s|
  f = s.spawn { 20 + 1 }
  g = s.spawn { 21 }
  puts f.wait + g.wait
end

def turns(n : Int64) : Float64
  total = 0.0
  10.times do
    total += n.to_f64
    _ = sleep(0.milliseconds)
  end
  total
end

scope do |s|
  fibers = [] of Fiber(Float64)
  10_i64.times { |n| fibers.push!(s.spawn(n) { |k| turns(k) }) }
  sum = 0.0
  while fibers.size > 0
    sum += fibers.delete_at!(0).wait
  end
  puts sum
end
";

/// The runtime's source is `rain_rt.c` in a folder named by its cache key,
/// so the name an object file records for it (Linux keeps it in the
/// symbol table) doesn't carry the key. The key includes the compiler's
/// identity, so otherwise two compilers that make the same code would
/// make different binaries.
#[test]
fn runtime_file_name_has_no_cache_key() {
    let dir = scratch("runtime_name", &[("hello.rn", "puts \"Hello world\"\n")]);
    let cache = dir.join("cache");
    ok(&rain(&["build", "hello.rn"], &dir, &cache));
    let mut keyed = Vec::new();
    for e in std::fs::read_dir(cache.join("objects")).unwrap() {
        let name = e.unwrap().file_name().into_string().unwrap();
        assert!(!name.ends_with(".c"), "a keyed source file: {name}");
        if name.starts_with("rt-") && !name.ends_with(".o") {
            assert!(
                cache
                    .join("objects")
                    .join(&name)
                    .join("rain_rt.c")
                    .is_file()
            );
            keyed.push(name);
        }
    }
    assert!(!keyed.is_empty(), "no runtime source folder");
    let binary = std::fs::read(dir.join("hello")).unwrap();
    for name in &keyed {
        let found = binary.windows(name.len()).any(|w| w == name.as_bytes());
        assert!(!found, "the binary holds {name}");
    }
}

/// A program using no `Hash`, fibers or sockets contains none of their
/// code: neither the runtime's nor the standard library's.
#[test]
fn unused_std_code_is_left_out() {
    let dir = scratch(
        "unused_std",
        &[(
            "app.rn",
            "words = \"a b c\".split(\" \")\nputs words.size\nputs \"#{words[0]}!\"\n",
        )],
    );
    ok(&rain(&["build", "app.rn"], &dir, &dir.join("cache")));
    let nm = Command::new("nm").arg(dir.join("app")).output().unwrap();
    ok(&nm);
    let symbols = String::from_utf8_lossy(&nm.stdout);
    for name in [
        "rain_spawn",
        "rain_scope_enter",
        "rain_fiber_",
        "rain_net_",
        "rain_sched_park",
        "rain_str_hash",
        "Hash(",
        "Channel",
        "Hasher",
    ] {
        let found: Vec<&str> = symbols.lines().filter(|l| l.contains(name)).collect();
        assert!(found.is_empty(), "{name}: {found:?}");
    }
    let out = Command::new(dir.join("app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "3\na!\n");
}

/// `rain setup` compiles the core library, every standard drop and the
/// runtime into the cache; a program built afterwards takes all of them
/// from there.
#[test]
fn setup_precompiles_the_standard_library() {
    let dir = scratch(
        "setup",
        &[(
            "app.rn",
            "require \"json\"\n\nv = Json.parse(\"[1, 2]\")\nputs v.to_json if v.is_a?(Json::Any)\n",
        )],
    );
    let cache = dir.join("cache");
    let setup = rain(&["setup"], &dir, &cache);
    ok(&setup);
    // A release build and a dev build (what `rain run` and `rain test`
    // make) both find the standard library compiled.
    for flavor in [&[][..], &["--fast"][..]] {
        let mut args = vec!["build", "app.rn", "--format=json"];
        args.extend(flavor);
        let built = rain(&args, &dir, &cache);
        ok(&built);
        for (name, compiled, from_library) in units(&built) {
            if name == "app.rn" || name.starts_with("<generic instances>") {
                continue;
            }
            assert!(
                !compiled && from_library,
                "{name} was compiled again ({flavor:?})"
            );
        }
        let out = Command::new(dir.join("app")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "[1,2]\n");
    }
}

/// Embedded files (SPEC §11): a release build holds their contents, an
/// edit to one or a new file the pattern matches builds again, and a build
/// with nothing changed is kept.
#[test]
fn embedded_files_are_build_inputs() {
    let dir = scratch(
        "embedded_files",
        &[
            ("rain.yml", MANIFEST),
            (
                "src/app.rn",
                "FILES = embed(\"../public/*.txt\")\nputs FILES.paths\nputs FILES.text(\"a.txt\").strip\n",
            ),
            ("public/a.txt", "one\n"),
        ],
    );
    let cache = dir.join("cache");
    let build = || rain_timed(&["build"], &dir, &cache);
    let run = || {
        let out = Command::new(dir.join("bin/app")).output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    ok(&build());
    assert_eq!(run(), "[\"a.txt\"]\none\n");
    assert!(kept(&build()));
    std::fs::write(dir.join("public/a.txt"), "two\n").unwrap();
    let edited = build();
    assert!(!kept(&edited));
    assert_eq!(run(), "[\"a.txt\"]\ntwo\n");
    std::fs::write(dir.join("public/b.txt"), "x\n").unwrap();
    assert!(!kept(&build()));
    assert_eq!(run(), "[\"a.txt\", \"b.txt\"]\ntwo\n");
    // The binary doesn't need the folder.
    std::fs::remove_dir_all(dir.join("public")).unwrap();
    assert_eq!(run(), "[\"a.txt\", \"b.txt\"]\ntwo\n");
}

/// A program for the parallel-scope tests, run with `RAIN_REPORT_THREADS`
/// (the runtime says on how many threads fibers ran): `threads` runs eight
/// busy fibers, `borrow` has a fiber wait for a `Shared` borrow a running
/// fiber on another thread holds, `paused` conflicts with one held across
/// a sleep, and `http` serves concurrent requests.
const PARALLEL: &str = r#"require "http"

class Slow
  property n : Int64 = 0

  def nap!
    _ = sleep(100.milliseconds)
    @n += 1
  end

  # Busy for a while without blocking: the borrow stays with a running
  # fiber.
  def churn!
    i = 0
    while i < 30000000
      @n = (@n + i) % 7
      i += 1
    end
    @n = 1
  end
end

def spin(n : Int64) : Int64
  total = 0
  i = 0
  while i < 2000000
    total = (total + i * n) % 1000003
    i += 1
  end
  total
end

def ask(port : Int64) : Int64 | IoError | Cancelled
  conn = try TcpStream.connect("127.0.0.1", port)
  try conn.write("GET / HTTP/1.1\r\nHost: x\r\n\r\n")
  reply = ""
  while !reply.ends_with?("\r\n\r\nok")
    reply << try conn.read(4096)
  end
  1
end

struct Stop
  include Error

  def message : String = "stop"
end

what = Os.args.size > 0 ? Os.args[0].clone : ""
if what == "threads"
  seen = scope(parallel: true) do |s|
    hs = [] of Fiber(Int64)
    i = 0
    while i < 8
      hs.push!(s.spawn(i) { |n| spin(n) })
      i += 1
    end
    out = [] of Int64
    while hs.size > 0
      out.push!(hs.delete_at!(0).wait)
    end
    out
  end
  puts seen.size
elsif what == "borrow"
  slow = Shared.new(Slow.new)
  scope(parallel: true) do |s|
    s.spawn { slow.borrow_mut.churn! }
    s.spawn do
      _ = sleep(20.milliseconds)
      slow.borrow_mut.n += 10
    end
    nil
  end
  puts slow.borrow.n
elsif what == "paused"
  slow = Shared.new(Slow.new)
  scope(parallel: true) do |s|
    s.spawn { slow.borrow_mut.nap! }
    s.spawn do
      _ = sleep(20.milliseconds)
      puts slow.borrow.n
    end
    nil
  end
elsif what == "http"
  handler = ->(req : Http::Request) {
    _ = sleep(20.milliseconds)
    Http::Response.text("ok")
  }
  server = Http::Server.new(handler)
  listener = TcpListener.bind("127.0.0.1", 0)
  case listener
  in IoError then puts listener.message
  in TcpListener
    port = listener.port
    r = scope(timeout: 30.seconds) do |s|
      s.spawn { server.serve(listener) }
      s.spawn do
        _ = scope(parallel: true) do |c|
          i = 0
          while i < 64
            c.spawn { ask(port) }
            i += 1
          end
          0
        end
        Stop.new
      end
      nil
    end
    puts r.is_a?(Stop)
  end
end
"#;

/// Builds PARALLEL once and runs it with `RAIN_THREADS` and an argument.
/// Its output, and on how many threads fibers ran.
fn parallel_run(threads: &str, what: &str) -> (String, usize) {
    let out = parallel_output(threads, what);
    ok(&out);
    let err = String::from_utf8_lossy(&out.stderr);
    let used = err
        .lines()
        .find_map(|l| l.strip_prefix("rain: fibers ran on "))
        .and_then(|l| l.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("no thread report: {err}"));
    (String::from_utf8_lossy(&out.stdout).into_owned(), used)
}

fn parallel_output(threads: &str, what: &str) -> Output {
    static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let bin = BUILT.get_or_init(|| {
        // Three tests run it, so it mustn't go with the first.
        let dir = tmp::shared("native/parallel");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("par.rn"), PARALLEL).unwrap();
        ok(&rain(
            &["build", "-o", "par", "par.rn"],
            &dir,
            &dir.join("cache"),
        ));
        dir.join("par")
    });
    Command::new(bin)
        .arg(what)
        .env("RAIN_THREADS", threads)
        .env("RAIN_REPORT_THREADS", "1")
        .output()
        .unwrap()
}

#[test]
fn parallel_scopes_use_several_threads() {
    // Eight busy fibers on four threads: each thread gets two (the least
    // loaded, in turn), so every thread runs some.
    assert_eq!(parallel_run("4", "threads"), ("8\n".to_string(), 4));
    // One thread: a plain scope.
    assert_eq!(parallel_run("1", "threads"), ("8\n".to_string(), 1));
}

#[test]
fn shared_borrows_wait_across_threads() {
    // Two fibers on two threads: the second's `borrow_mut` waits for the
    // first's, held by a fiber that's running, instead of panicking.
    assert_eq!(parallel_run("2", "borrow"), ("11\n".to_string(), 2));
}

#[test]
fn shared_borrows_held_while_paused_panic() {
    // A borrow held across a blocking call (`nap!` sleeps inside it) is
    // R0109 for the fiber that conflicts with it, whether the two share a
    // thread or not: here they're on two threads, then on one.
    for threads in ["2", "1"] {
        let out = parallel_output(threads, "paused");
        assert_eq!(out.status.code(), Some(101), "{threads} threads");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("panic[R0109]: can't `borrow`: another fiber is changing the value across a blocking call"),
            "{err}"
        );
    }
}

#[test]
fn http_server_answers_on_several_threads() {
    let (out, used) = parallel_run("4", "http");
    assert_eq!(out, "true\n");
    assert!(used > 1, "fibers ran on one thread only");
}

/// Summing loops get a vectorizable fast path in front of their header
/// (crates/codegen_llvm/src/sum_loop.rs); loops that do anything else
/// stay as written. tests/test-modes/summing_loops.rn checks that their
/// overflows still panic where dev mode's do.
#[test]
fn summing_loops_get_a_fast_path() {
    let src = "def by_index(a : Array(Int64)) : Int64
  total = 0
  j = 0
  while j < a.size
    total += a[j]
    j += 1
  end
  total
end

def by_each(a : Array(Int64)) : Int64
  total = 0
  a.each { |v| total += v }
  total
end

def keeps_last(a : Array(Int64)) : Int64
  total = 0
  last = 0
  j = 0
  while j < a.size
    last = a[j]
    total = last + total
    j += 1
  end
  total + last
end

def doubled(a : Array(Int64)) : Int64
  total = 0
  j = 0
  while j < a.size
    total += a[j] * 2
    j += 1
  end
  total
end

def stepped(a : Array(Int64)) : Int64
  total = 0
  j = 0
  while j < a.size
    total += a[j]
    j += 2
  end
  total
end

def prints(a : Array(Int64)) : Int64
  total = 0
  a.each do |v|
    total += v
    puts total
  end
  total
end

def narrow(a : Array(Int32)) : Int32
  total = 0_i32
  a.each { |v| total += v }
  total
end

a = [1, 2, 3]
puts by_index(a) + by_each(a) + keeps_last(a) + doubled(a) + stepped(a) + prints(a)
puts narrow([1_i32, 2_i32])
";
    let dir = scratch("sum_loops", &[("app.rn", src)]);
    let ir_dir = dir.join("ir");
    let out = Command::new(rain_bin())
        .args(["run", "--release", "app.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join("cache"))
        .env("RAIN_DUMP_IR", &ir_dir)
        .output()
        .unwrap();
    ok(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1\n3\n6\n43\n3\n");
    let mut ir = String::new();
    for e in std::fs::read_dir(&ir_dir).unwrap() {
        ir.push_str(&std::fs::read_to_string(e.unwrap().path()).unwrap());
    }
    let body = |name: &str| -> &str {
        let start = ir
            .find(&format!("@\"rn.app.{name}.1\"("))
            .unwrap_or_else(|| panic!("{name} not found"));
        let rest = &ir[start..];
        &rest[..rest.find("\n}\n").unwrap()]
    };
    for name in ["by_index", "by_each", "keeps_last"] {
        assert!(body(name).contains(".try:"), "{name} has no fast path");
    }
    for name in ["doubled", "stepped", "prints", "narrow"] {
        assert!(!body(name).contains(".try:"), "{name} has a fast path");
    }
}

/// Number elements and array headers carry different alias tags, so a
/// loop writing elements keeps the buffer and length in registers;
/// elements that hold headers themselves (strings, arrays) get none.
#[test]
fn array_accesses_carry_alias_tags() {
    let src = "def bump(mut a : Array(Int64))
  i = 0
  while i < a.size
    a[i] = a[i] + 1
    i += 1
  end
end

def rename(mut a : Array(String))
  i = 0
  while i < a.size
    a[i] = \"x\"
    i += 1
  end
end

a = [1, 2]
bump(mut a)
s = [\"a\"]
rename(mut s)
puts a[1]
puts s[0]
";
    let dir = scratch("alias_tags", &[("app.rn", src)]);
    let ir_dir = dir.join("ir");
    let out = Command::new(rain_bin())
        .args(["run", "--release", "app.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join("cache"))
        .env("RAIN_DUMP_IR", &ir_dir)
        .output()
        .unwrap();
    ok(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "3\nx\n");
    let mut ir = String::new();
    for e in std::fs::read_dir(&ir_dir).unwrap() {
        ir.push_str(&std::fs::read_to_string(e.unwrap().path()).unwrap());
    }
    let body = |name: &str| -> &str {
        let start = ir.find(&format!("@\"rn.app.{name}.1\"(")).unwrap();
        let rest = &ir[start..];
        &rest[..rest.find("\n}\n").unwrap()]
    };
    let bump = body("bump");
    assert!(
        bump.contains("store i64 %") && bump.contains(", !tbaa !9004"),
        "{bump}"
    );
    assert!(bump.contains(", !tbaa !9003"), "{bump}");
    let rename = body("rename");
    assert!(!rename.contains("!9004"), "{rename}");
    assert!(ir.contains("!9004 = !{!9002, !9002, i64 0}"));
}

/// A fiber whose frames are too big for its 8 MiB stack hits the guard
/// page long before the 10,000-call limit: it's reported as R0105, with
/// its frames, in dev and release builds, instead of dying of SIGBUS or
/// SIGSEGV with no report (security review, finding 17). The frame count
/// differs between the two (their frames differ in size).
#[test]
fn stack_overflow_in_a_fiber_is_reported() {
    let dir = scratch(
        "stack_guard",
        &[
            (
                "main.rn",
                r#"require "./big"

scope do |s|
  f = s.spawn do
    u = Block.new
    deep(9000, mut u)
  end
  puts f.wait
end
"#,
            ),
            (
                "big.rn",
                r#"# Each call's frame holds 4 KiB of locals the calls below it can't share,
# so a fiber's 8 MiB stack runs out about 2,000 calls deep, long before
# the 10,000-call limit.
@[Derive(Eq, Clone)]
struct Eight
  property a : Int64 = 0
  property b : Int64 = 0
  property c : Int64 = 0
  property d : Int64 = 0
  property e : Int64 = 0
  property f : Int64 = 0
  property g : Int64 = 0
  property h : Int64 = 0
end

@[Derive(Eq, Clone)]
struct Row
  property a : Eight = Eight.new
  property b : Eight = Eight.new
  property c : Eight = Eight.new
  property d : Eight = Eight.new
  property e : Eight = Eight.new
  property f : Eight = Eight.new
  property g : Eight = Eight.new
  property h : Eight = Eight.new
end

@[Derive(Eq, Clone)]
struct Block
  property a : Row = Row.new
  property b : Row = Row.new
  property c : Row = Row.new
  property d : Row = Row.new
  property e : Row = Row.new
  property f : Row = Row.new
  property g : Row = Row.new
  property h : Row = Row.new
end

# What `deep` keeps across its call: a copy of `u` from before, compared
# with `u` after (the call below changes it).
def deep(n : Int64, mut u : Block) : Int64
  t = u.clone
  u.d.e.a = n
  return 0 if n == 0
  r = deep(n - 1, mut u)
  t == u ? r : r + 1
end
"#,
            ),
        ],
    );
    let cache = dir.join("cache");
    for args in [vec!["run", "main.rn"], vec!["run", "--release", "main.rn"]] {
        let out = rain(&args, &dir, &cache);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "{args:?}: {stderr}");
        assert!(
            stderr.starts_with(
                "panic[R0105]: the stack overflowed: a call needed more stack than was left"
            ),
            "{args:?}: {stderr}"
        );
        assert!(
            stderr.contains("= note: in `deep` at big.rn:"),
            "{args:?}: {stderr}"
        );
        assert!(stderr.contains("more frames"), "{args:?}: {stderr}");
        assert!(
            stderr.contains("= note: in `spawned block` at main.rn:6:5"),
            "{args:?}: {stderr}"
        );
    }
}

/// Every stack of a batch starts on a page boundary, whatever the page
/// size: on Apple Silicon's 16 KB pages three of four once didn't, so they
/// had no guard page and were never given back. Fibers that
/// overflow behind one, two and three others are reported all the same.
#[test]
fn stack_overflow_is_reported_in_every_fiber_of_a_batch() {
    let dir = scratch("stack_guards", &[("main.rn", "")]);
    let cache = dir.join("cache");
    for before in 1..=3 {
        let main = format!(
            r#"@[Derive(Clone)]
struct Row
  property a : {{Int64, Int64, Int64, Int64, Int64, Int64, Int64, Int64}} = {{0, 0, 0, 0, 0, 0, 0, 0}}
  property b : {{Int64, Int64, Int64, Int64, Int64, Int64, Int64, Int64}} = {{0, 0, 0, 0, 0, 0, 0, 0}}
end

@[Derive(Clone)]
struct Block
  property a : {{Row, Row, Row, Row, Row, Row, Row, Row}} = {{Row.new, Row.new, Row.new, Row.new, Row.new, Row.new, Row.new, Row.new}}
  property n : Int64 = 0
end

def deep(n : Int64, mut u : Block) : Int64
  t = u.clone
  u.n = n
  return 0 if n == 0
  r = deep(n - 1, mut u)
  t.n == u.n ? r : r + 1
end

scope do |s|
  {before}.times do
    s.spawn {{ _ = sleep(20.seconds) }}
  end
  f = s.spawn do
    u = Block.new
    deep(9900, mut u)
  end
  puts f.wait
end
"#
        );
        std::fs::write(dir.join("main.rn"), main).unwrap();
        let out = rain(&["run", "main.rn"], &dir, &cache);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "after {before}: {stderr}");
        assert!(
            stderr.starts_with("panic[R0105]: the stack overflowed"),
            "after {before}: {stderr}"
        );
    }
}

/// The stacks of finished fibers go back to the system: 6,400 fibers, 64
/// at a time, need little more memory than the first 64 (about
/// 20 KB was left behind for each on 16 KB pages, so a server grew with
/// every connection).
#[cfg(unix)]
#[test]
fn finished_fibers_give_their_stacks_back() {
    let dir = scratch(
        "stack_release",
        &[(
            "main.rn",
            r#"rounds = (ENV["ROUNDS"]? || "1").to_i64
rounds = 1 unless rounds.is_a?(Int64)
rounds.times do
  scope do |s|
    64.times do
      s.spawn { _ = sleep(1.milliseconds) }
    end
  end
end
puts "done"
STDOUT.flush
_ = sleep(30.seconds)
"#,
        )],
    );
    let cache = dir.join("cache");
    ok(&rain(&["build", "main.rn", "-o", "app"], &dir, &cache));
    // The memory the program holds once its fibers are done, in KB.
    let held = |rounds: &str| -> i64 {
        let mut child = Command::new(dir.join("app"))
            .env("ROUNDS", rounds)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut line,
        )
        .unwrap();
        let ps = Command::new("ps")
            .args(["-o", "rss=", "-p", &child.id().to_string()])
            .output()
            .unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(line, "done\n");
        String::from_utf8_lossy(&ps.stdout).trim().parse().unwrap()
    };
    let (one, many) = (held("1"), held("100"));
    assert!(
        many < one + 20_000,
        "after 64 fibers: {one} KB, after 6400: {many} KB"
    );
}

/// A pattern with a backreference still runs on the backtracking matcher,
/// and a match over 50 million steps panics with R0112 and this message,
/// in dev and release builds (a `b` is in the text, so the search can't
/// stop early).
/// Patterns without a
/// backreference never reach it (finding 12's Pike VM): the second
/// program, with a lookahead and a loop that may match nothing, answers.
/// The limit counts one whole call (H-55, 2026-11-04): `/(\w+)\s\1/` on
/// 30,000 word characters and a space took 7-8 s, because each start
/// position had its own 50 million steps; now it panics at once, and
/// without the space it answers at once (no start can reach a space). A
/// scan shares one count across its matches.
#[test]
fn regex_step_limit_still_panics() {
    let dir = scratch(
        "regex_steps",
        &[
            (
                "backref.rn",
                "re = Regex.compile(\"^(a|a)*\\\\1b$\")\nputs re.matches?(\"a\" * 40 + \"cb\")\n",
            ),
            (
                "pike.rn",
                "re = Regex.compile(\"^(?=a)(a*)*$\")\nputs re.matches?(\"a\" * 5000 + \"b\")\nputs (\"a\" * 5000).matches?(re)\n",
            ),
            (
                "whole.rn",
                "re = Regex.compile(\"(\\\\w+)\\\\s\\\\1\")\nputs re.matches?(\"a\" * 30000)\nputs re.matches?(\"a\" * 30000 + \" b\")\n",
            ),
            (
                "scan.rn",
                "re = Regex.compile(\"(\\\\w+)\\\\s\\\\1\")\nputs re.scan(\"a\" * 3000 + \" x x \").size\nputs re.scan((\"a\" * 3000 + \" x x \") * 20).size\n",
            ),
        ],
    );
    let cache = dir.join("cache");
    for release in [false, true] {
        let mut args = vec!["run"];
        if release {
            args.push("--release");
        }
        let mut a = args.clone();
        a.push("backref.rn");
        let out = rain(&a, &dir, &cache);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "{a:?}: {stderr}");
        assert!(
            stderr.starts_with(
                "panic[R0112]: regex /^(a|a)*\\1b$/ took too many steps on this text\n"
            ),
            "{a:?}: {stderr}"
        );
        for (file, printed) in [("whole.rn", "false\n"), ("scan.rn", "1\n")] {
            let mut a = args.clone();
            a.push(file);
            let started = std::time::Instant::now();
            let out = rain(&a, &dir, &cache);
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(101), "{a:?}: {stderr}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), printed, "{a:?}");
            assert!(
                stderr.starts_with(
                    "panic[R0112]: regex /(\\w+)\\s\\1/ took too many steps on this text\n"
                ),
                "{a:?}: {stderr}"
            );
            // Generous, for loaded machines: it took 7-8 s of CPU before.
            assert!(started.elapsed().as_secs() < 60, "{a:?}");
        }
        args.push("pike.rn");
        let out = rain(&args, &dir, &cache);
        ok(&out);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "false\ntrue\n",
            "{args:?}"
        );
    }
}

/// `Os.zone_name` reads `TZ` without the `env` capability, so it takes
/// only a value shaped like a zone's name; anything else is ignored as if
/// `TZ` were unset (security review finding 28).
#[test]
fn zone_name_takes_only_zone_names_from_tz() {
    let dir = scratch("zone_name", &[("tz.rn", "puts Os.zone_name\n")]);
    let cache = dir.join("cache");
    let run = |tz: Option<&str>, release: bool| {
        let mut args = vec!["run"];
        if release {
            args.push("--release");
        }
        args.push("tz.rn");
        let mut c = Command::new(rain_bin());
        c.args(&args)
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", &cache);
        match tz {
            Some(v) => c.env("TZ", v),
            None => c.env_remove("TZ"),
        };
        let out = c.output().unwrap();
        ok(&out);
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    for release in [false, true] {
        let unset = run(None, release);
        assert_eq!(run(Some(":Europe/Berlin"), release), "Europe/Berlin");
        assert_eq!(run(Some("Etc/GMT+5"), release), "Etc/GMT+5");
        assert_eq!(run(Some("secret value, not a zone"), release), unset);
        assert_eq!(run(Some("../../etc/passwd"), release), unset);
        assert_eq!(run(Some("/etc/passwd"), release), unset);
    }
}

/// The key `Hash` and `Set` start each key's hasher from is chosen at
/// random when a program starts (with a fixed one,
/// keys could be built offline to land in one slot), while `x.hash` keeps
/// the fixed seed, the same on every run (SPEC §4).
#[test]
fn hash_slots_use_a_key_chosen_per_process() {
    let src = "puts String.hash_key\nputs \"abc\".hash\nputs 42.hash\n";
    let dir = scratch("hash_key", &[("key.rn", src)]);
    ok(&rain(&["build", "key.rn"], &dir, &dir.join("cache")));
    let runs: Vec<Vec<String>> = (0..3)
        .map(|_| {
            let out = Command::new(dir.join("key")).output().unwrap();
            ok(&out);
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::to_string)
                .collect()
        })
        .collect();
    assert!(
        runs[0][0] != runs[1][0] && runs[1][0] != runs[2][0],
        "{runs:?}"
    );
    assert!(runs.iter().all(|r| r[1..] == runs[0][1..]), "{runs:?}");
    // Dev builds hash the same as release builds.
    let dev = rain(&["run", "key.rn"], &dir, &dir.join("cache"));
    ok(&dev);
    let dev: Vec<String> = String::from_utf8_lossy(&dev.stdout)
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(dev[1..], runs[0][1..]);
}

/// A fiber that blocks while holding a `Lock`, and an `acquire` of a lock
/// the thread already holds, panic with R0110 in dev builds and builds
/// with AddressSanitizer (SPEC §9). Before, the second
/// `acquire` aborted on macOS ("recursive lock") and deadlocked on Linux.
/// Release builds keep their cost, so they aren't run here: on Linux they
/// would hang.
#[test]
fn a_lock_held_across_a_blocking_call_panics() {
    let dir = scratch(
        "lock_checks",
        &[
            (
                "blocked.rn",
                "l = Lock.new\n_ = scope do |s|\n  s.spawn do\n    l.acquire\n    _ = sleep(10.milliseconds)\n    l.release\n  end\n  s.spawn do\n    l.acquire\n    l.release\n  end\nend\nputs \"done\"\n",
            ),
            (
                "again.rn",
                "def twice(l : Lock)\n  l.acquire\n  l.acquire\n  l.release\n  l.release\nend\n\ntwice(Lock.new)\nputs \"done\"\n",
            ),
            // A host-name lookup waits like a socket;
            // an address doesn't.
            (
                "lookup.rn",
                "l = Lock.new\nl.acquire\nputs Dns.resolve(\"127.0.0.1\").is_a?(Array(IpAddress))\nr = Dns.resolve(\"localhost\")\nl.release\n",
            ),
            (
                "fine.rn",
                "l = Lock.new\n_ = scope do |s|\n  3.times do |i|\n    s.spawn do\n      l.acquire\n      l.release\n      _ = sleep(1.milliseconds)\n      l.acquire\n      puts i\n      l.release\n    end\n  end\nend\n",
            ),
        ],
    );
    let cache = dir.join("cache");
    let modes: [&[&str]; 2] = [&["run"], &["run", "--release", "--sanitize", "address"]];
    for mode in modes {
        let run = |file: &str| {
            let mut a = mode.to_vec();
            a.push(file);
            rain(&a, &dir, &cache)
        };
        let out = run("blocked.rn");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "{mode:?}: {err}");
        assert!(
            err.contains("panic[R0110]: a fiber blocked while holding a `Lock`"),
            "{mode:?}: {err}"
        );
        assert!(err.contains("blocked.rn:5:9"), "{mode:?}: {err}");
        let out = run("again.rn");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "{mode:?}: {err}");
        assert!(
            err.contains("panic[R0110]: `acquire` of a `Lock` this thread already holds"),
            "{mode:?}: {err}"
        );
        assert!(err.contains("again.rn:"), "{mode:?}: {err}");
        let out = run("lookup.rn");
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "{mode:?}: {err}");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "true\n");
        assert!(
            err.contains("panic[R0110]: a fiber blocked while holding a `Lock`"),
            "{mode:?}: {err}"
        );
        assert!(err.contains("lookup.rn:4:5"), "{mode:?}: {err}");
        let out = run("fine.rn");
        assert!(
            out.status.success(),
            "{mode:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "0\n1\n2\n");
    }
}

/// Each function calls each `rain_fail_*` once, its checks branching there
/// with their own sites and values:
/// with and without landing pads (`panic: abort`), in dev and release
/// builds, each check still reports its own line and values.
#[test]
fn merged_panic_paths_report_each_check() {
    let body = "def calc(k : Int64, a : Int64, b : Int64) : Int64\n  name = \"k#{k}\"\n  return a + b if k == 0\n  return a * b if k == 1\n  return [a][b] if k == 2\n  return a // b if k == 3\n  a - b - name.size\nend\n\n";
    let cases: [(&str, &str, &str); 5] = [
        (
            "0, 9223372036854775807, 1",
            "panic[R0101]: integer overflow: 9223372036854775807 + 1",
            ":3:10",
        ),
        (
            "1, 4611686018427387904, 2",
            "panic[R0101]: integer overflow: 4611686018427387904 * 2",
            ":4:10",
        ),
        (
            "2, 5, 3",
            "panic[R0107]: index 3 is out of range for an array of size 1",
            ":5:10",
        ),
        (
            "3, 7, 0",
            "panic[R0103]: 7 // 0: integer division by zero",
            ":6:10",
        ),
        (
            "4, -9223372036854775807, 1",
            "panic[R0101]: integer overflow: -9223372036854775808 - 2",
            ":7:3",
        ),
    ];
    let files: Vec<(String, String)> = cases
        .iter()
        .enumerate()
        .map(|(i, (args, _, _))| (format!("c{i}.rn"), format!("{body}puts calc({args})\n")))
        .collect();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let dir = scratch("merged_panic_paths", &refs);
    let cache = dir.join("cache");
    for (i, (_, message, at)) in cases.iter().enumerate() {
        let file = format!("c{i}.rn");
        let mut first: Option<String> = None;
        for mode in [
            &["run"][..],
            &["run", "--release"],
            &["run", "--panic=abort"],
            &["run", "--release", "--panic=abort"],
        ] {
            let mut a = mode.to_vec();
            a.push(&file);
            let out = rain(&a, &dir, &cache);
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(101), "{mode:?} {file}: {err}");
            assert!(err.contains(message), "{mode:?} {file}: {err}");
            assert!(
                err.contains(&format!("{file}{at}")),
                "{mode:?} {file}: {err}"
            );
            match &first {
                Some(f) => assert_eq!(f, &err, "{mode:?} {file}"),
                None => first = Some(err),
            }
        }
    }
}

/// A small generated program: loops over arrays with bounds that hold and
/// bounds that don't, and arithmetic on narrow and masked numbers, each
/// function called through `call_catching` on several inputs, printing
/// each result or panic.
fn checks_program(seed: u64) -> String {
    let mut x = seed;
    let mut pick = |n: usize| {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((x >> 33) % n as u64) as usize
    };
    let mut src = String::from(
        "def show(r : Int64 | Panic)\n  case r\n  in Panic then puts \"#{r.code} #{r.message}\"\n  in Int64 then puts r\n  end\nend\n\n",
    );
    let mut calls = String::new();
    for k in 0..40 {
        let body = match k % 4 {
            0 => {
                let start = ["0", "1", "-1", "xs.size - 1", "a % 3"][pick(5)];
                let cmp = ["<", "<=", "<", "!="][pick(4)];
                let bound = ["xs.size", "xs.size - 1", "xs.size + 1", "b"][pick(4)];
                let off = ["", " + 1", " - 1", " + a"][pick(4)];
                let op = ["+", "-", "*"][pick(3)];
                let step = [
                    "i += 1",
                    "i += 2",
                    "i += 1\n    xs.push!(i) if xs.size < 6",
                    "i += 1\n    _ = xs.pop!",
                ][pick(4)];
                format!(
                    "  t = a\n  i = {start}\n  while i {cmp} {bound}\n    t = t {op} xs[i{off}]\n    {step}\n  end\n  t\n"
                )
            }
            1 => {
                let start = ["xs.size - 1", "xs.size", "b"][pick(3)];
                let cmp = [">=", ">", ">="][pick(3)];
                let low = ["0", "-1", "a"][pick(3)];
                format!(
                    "  t = 0\n  i = {start}\n  while i {cmp} {low}\n    t = t * 3 + xs[i]\n    i -= 1\n  end\n  t\n"
                )
            }
            2 => {
                let m = ["0xff", "0x7f", "0xffff", "3"][pick(4)];
                let conv = ["to_u8", "to_i8", "to_u16", "to_i16", "to_u32", "to_i32"][pick(6)];
                let op = ["+", "-", "*"][pick(3)];
                format!(
                    "  u = (a & {m}).{conv}\n  v = (b % 256).{conv}\n  (u {op} v).to_i64 + (a & {m}) {op} (b & {m})\n"
                )
            }
            _ => {
                let d = ["(b & 7)", "((b & 7) + 1)", "-1", "(b | 1)"][pick(4)];
                let op = ["//", "%"][pick(2)];
                format!(
                    "  t = a\n  xs.each_with_index {{ |x, j| t = t + x * j }}\n  (t {op} {d}) + xs.size\n"
                )
            }
        };
        src.push_str(&format!(
            "def f{k}(input : Array(Int64), a : Int64, b : Int64) : Int64\n  xs = input.clone\n{body}end\n\n"
        ));
        for (a, b) in [
            ("0", "0"),
            ("1", "2"),
            ("-1", "5"),
            ("9223372036854775807", "1"),
            ("-9223372036854775807 - 1", "-1"),
            ("300", "-300"),
        ] {
            let xs = [
                "[1_i64, 2_i64, 3_i64]",
                "[] of Int64",
                "[9223372036854775807]",
                "[-4_i64, 5_i64]",
            ][pick(4)];
            calls.push_str(&format!(
                "show(->(a : Int64, b : Int64) {{ f{k}({xs}, a, b) }}.call_catching({a}, {b}))\n"
            ));
        }
    }
    src + &calls
}

/// A small generated program of contract clauses over whole numbers: each
/// function's clauses are picked without asking whether they hold, so some
/// are proved, some always hold but aren't proved, and some break. Each is
/// called on every pair of a type's extreme and small values, printing
/// each result or panic.
fn contracts_program(seed: u64) -> String {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut pick = |n: usize| {
        x = x
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((x >> 33) % n as u64) as usize
    };
    let types = [
        (
            "Int64",
            "i64",
            "-9223372036854775808",
            "9223372036854775807",
        ),
        ("UInt64", "u64", "0", "18446744073709551615"),
        ("Int8", "i8", "-128", "127"),
        ("UInt8", "u8", "0", "255"),
        ("Int32", "i32", "-2147483648", "2147483647"),
        ("UInt32", "u32", "0", "4294967295"),
    ];
    let cmps = ["<", "<=", ">", ">=", "==", "!=", "<=", ">="];
    let mut src = String::from(
        "def show(r : String | Panic)\n  case r\n  in Panic then puts \"#{r.code} #{r.message}\"\n  in String then puts r\n  end\nend\n\n",
    );
    let mut calls = String::new();
    for k in 0..30 {
        let (ty, suffix, min, max) = types[pick(types.len())];
        let signed = min != "0";
        let consts: Vec<String> = ["0", "1", "3", "100", min, max]
            .iter()
            .map(|v| format!("{v}_{suffix}"))
            .collect();
        // Half the functions are a struct's, whose fields `a` and `b` are.
        let fields = pick(2) == 0;
        let mut clauses = String::new();
        let clause = |pick: &mut dyn FnMut(usize) -> usize, kind: &str, names: &[&str]| {
            let l = names[pick(names.len())];
            let right: Vec<&str> = names
                .iter()
                .copied()
                .chain(consts[..4].iter().map(String::as_str))
                .chain([consts[pick(6)].as_str()])
                .collect();
            let dev = if pick(5) == 0 { "dev " } else { "" };
            format!(
                "  {dev}{kind} {l} {} {}\n",
                cmps[pick(cmps.len())],
                right[pick(right.len())]
            )
        };
        for _ in 0..pick(3) {
            clauses.push_str(&clause(&mut pick, "expects", &["a", "b"]));
        }
        // Often the pair that makes `b - a` provable.
        match pick(4) {
            0 => clauses.push_str(&format!("  expects a >= 0_{suffix}\n  expects a <= b\n")),
            1 => clauses.push_str("  expects a < b\n"),
            _ => {}
        }
        for _ in 0..1 + pick(4) {
            clauses.push_str(&clause(
                &mut pick,
                "ensures",
                &["result", "result", "a", "b", "old(a)", "old(b)"],
            ));
        }
        let (a, b) = if fields { ("@a", "@b") } else { ("a", "b") };
        let names = [a, b, "r", &consts[1], &consts[2]];
        let expr = |pick: &mut dyn FnMut(usize) -> usize| {
            let op = ["+", "-", "-", "-", "*", "//", "%"][pick(7)];
            format!("{} {op} {}", names[pick(5)], names[pick(5)])
        };
        let one = &consts[1];
        let mut body = format!("  r = {}\n", [a, b, &consts[0], one][pick(4)]);
        for _ in 0..1 + pick(2) {
            let (l, r) = (names[pick(3)], names[pick(5)]);
            let cmp = cmps[pick(cmps.len())];
            match pick(6) {
                0 | 1 => body.push_str(&format!("  r = {}\n", expr(&mut pick))),
                2 => {
                    let (t, f) = (expr(&mut pick), expr(&mut pick));
                    body.push_str(&format!(
                        "  if {l} {cmp} {r}\n    r = {t}\n  else\n    r = {f}\n  end\n"
                    ));
                }
                3 => body.push_str(&format!("  return {} if {l} {cmp} {r}\n", names[pick(5)])),
                4 => {
                    let to = [a, b][pick(2)];
                    body.push_str(&format!("  {to} = {}\n", expr(&mut pick)));
                }
                _ => {
                    let op = ["+=", "-="][pick(2)];
                    let to = [a, "r"][pick(2)];
                    body.push_str(&format!(
                        "  (0...3).each do |_|\n    break if {l} {cmp} {r}\n    {to} {op} {one}\n  end\n"
                    ));
                }
            }
        }
        if pick(2) == 0 {
            body.push_str(&format!("  r = {b} - {a}\n"));
        }
        let make = if fields {
            src.push_str(&format!(
                "struct S{k}\n  property a : {ty}\n  property b : {ty}\n\n  def f{k}! : {ty}\n{clauses}{body}  r\n  end\nend\n\n"
            ));
            format!("  s = S{k}.new(a, b)\n  \"#{{s.f{k}!}} #{{s.a}} #{{s.b}}\"\n")
        } else {
            src.push_str(&format!(
                "def f{k}(own a : {ty}, own b : {ty}) : {ty}\n{clauses}{body}  r\nend\n\n"
            ));
            format!("  \"#{{f{k}(a, b)}}\"\n")
        };
        let mut values = vec![min, "0", "1", "3", "4", "100", max];
        if signed {
            values.extend(["-1", "-100"]);
        }
        let values: Vec<String> = values.iter().map(|v| format!("{v}_{suffix}")).collect();
        let values = values.join(", ");
        calls.push_str(&format!(
            "puts \"f{k}\"\n[{values}].each do |x|\n  [{values}].each do |y|\n    show(->(a : {ty}, b : {ty}) {{\n{make}    }}.call_catching(x, y))\n  end\nend\n"
        ));
    }
    src + &calls
}

/// Leaving out the checks the MIR proves can't fail changes nothing a
/// program does: each of
/// these runs as with every check kept (`RAIN_KEEP_CHECKS=1`, for tests
/// only), in dev and release builds: same output, same panics, same
/// reports. Contract clauses too.
#[test]
fn proven_checks_match_kept_checks() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/run-pass");
    let mut files: Vec<(String, String)> = [
        "panics/proven_checks.rn",
        "panics/unwind_live.rn",
        "panics/merged_paths.rn",
        "contracts/passing.rn",
        "contracts/proved.rn",
    ]
    .iter()
    .map(|f| {
        (
            f.split('/').next_back().unwrap().to_string(),
            std::fs::read_to_string(root.join(f)).unwrap(),
        )
    })
    .collect();
    for seed in 1..=3 {
        files.push((format!("gen{seed}.rn"), checks_program(seed)));
    }
    for seed in 1..=2 {
        files.push((format!("contracts{seed}.rn"), contracts_program(seed)));
    }
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let dir = scratch("proven_checks", &refs);
    let cache = dir.join("cache");
    // The generated clauses are a mix: some proved, some not.
    for (file, _) in files.iter().filter(|f| f.0.starts_with("contracts")) {
        let v = audit_json(file, &dir, &cache);
        let k = &v["drops"][0]["contracts"];
        assert!(k["proved"].as_u64().unwrap() >= 10, "{file}: {k}");
        assert!(k["checked"].as_u64().unwrap() >= 10, "{file}: {k}");
    }
    for (file, _) in &files {
        for mode in [&["run"][..], &["run", "--release"]] {
            let mut a = mode.to_vec();
            a.push(file);
            let run = |keep: bool| {
                let mut c = Command::new(rain_bin());
                c.args(&a).current_dir(&dir).env("RAIN_CACHE_DIR", &cache);
                if keep {
                    c.env("RAIN_KEEP_CHECKS", "1");
                }
                c.output().unwrap()
            };
            let (left, kept) = std::thread::scope(|s| {
                let kept = s.spawn(|| run(true));
                (run(false), kept.join().unwrap())
            });
            let text = |o: &Output| {
                format!(
                    "exit {:?}\n{}\n{}",
                    o.status.code(),
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )
            };
            assert!(kept.status.success(), "{mode:?} {file}: {}", text(&kept));
            assert_eq!(text(&left), text(&kept), "{mode:?} {file}");
        }
    }
}

/// `rain audit --format=json FILE`.
fn audit_json(file: &str, dir: &Path, cache: &Path) -> serde_json::Value {
    let out = rain(&["audit", "--format=json", file], dir, cache);
    ok(&out);
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Which of `messages` the code generated for `file` can still report: the
/// text of a clause's panic is there only when its check is. Builds into a
/// cache of its own, with or without every check kept.
fn clauses_in_ir(
    dir: &Path,
    file: &str,
    release: bool,
    keep: bool,
    messages: &[&str],
) -> Vec<bool> {
    let name = format!("{file}-{release}-{keep}");
    let ir = dir.join(format!("ir-{name}"));
    std::fs::create_dir_all(&ir).unwrap();
    let mut c = Command::new(rain_bin());
    c.arg("run")
        .args(release.then_some("--release"))
        .arg(file)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", dir.join(format!("cache-{name}")))
        .env("RAIN_DUMP_IR", &ir);
    if keep {
        c.env("RAIN_KEEP_CHECKS", "1");
    }
    ok(&c.output().unwrap());
    let mut text = String::new();
    for e in std::fs::read_dir(&ir).unwrap() {
        text += &String::from_utf8_lossy(&std::fs::read(e.unwrap().path()).unwrap());
    }
    messages.iter().map(|m| text.contains(m)).collect()
}

/// The clauses of tests/run-pass/contracts/proved.rn are proved or checked
/// as its comments say, and a check is in the generated code unless its
/// clause is proved. With `RAIN_KEEP_CHECKS=1` every check is.
#[test]
fn proved_clauses_lose_their_check() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/run-pass/contracts");
    let source = std::fs::read_to_string(path.join("proved.rn")).unwrap();
    let dir = scratch("proved_clauses", &[("proved.rn", &source)]);
    let v = audit_json("proved.rn", &dir, &dir.join("cache"));
    let have: std::collections::BTreeMap<u64, &str> = v["drops"][0]["contracts"]["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["line"].as_u64().unwrap(), c["status"].as_str().unwrap()))
        .collect();
    let want: std::collections::BTreeMap<u64, &str> = (1u64..)
        .zip(source.lines())
        .filter_map(|(n, l)| {
            let (clause, status) = l.rsplit_once(" # ")?;
            let clause = clause.trim_start();
            let clause = clause.strip_prefix("dev ").unwrap_or(clause);
            ["expects ", "ensures ", "invariant "]
                .iter()
                .any(|k| clause.starts_with(k))
                .then_some((n, status))
        })
        .collect();
    assert!(want.len() > 60, "{want:?}");
    assert_eq!(have, want);

    // Messages as the IR holds them.
    let messages = [
        "`withdraw` expects `amount >= 0`",
        "`withdraw` expects `amount <= balance`",
        "`withdraw` ensures `result >= 0`",
        "`less` ensures `result >= 1`",
        "`off_by_one` ensures `result >= 1`",
        "`extremes` ensures `result >= 0`",
        "`changed` ensures `a >= 0`",
        "`lent` ensures `c.n >= 0`",
        "`early` ensures `result >= 0`",
        "`dev_only` ensures `result >= 0`",
        "`Wider#run` ensures `a >= -10`",
        "`Wider#run` ensures `a >= 0`",
        "`Account`'s invariant `balance >= 0`",
    ];
    let stays = [
        true, true, false, false, true, false, true, true, true, true, false, true, true,
    ];
    for release in [false, true] {
        let left = clauses_in_ir(&dir, "proved.rn", release, false, &messages);
        assert_eq!(left, stays, "release: {release}");
        let kept = clauses_in_ir(&dir, "proved.rn", release, true, &messages);
        assert_eq!(kept, [true; 13], "release: {release}");
    }
}

/// `withdraw`'s subtraction can't overflow given its `expects`, so its
/// check goes too; where `a <= b` is all that's known, `b - a` still can,
/// and its check stays (SPEC §4).
#[test]
fn expects_prove_what_follows() {
    let dir = scratch(
        "expects_prove",
        &[(
            "f.rn",
            "def withdraw(balance : Int64, amount : Int64) : Int64\n  expects amount >= 0\n  expects amount <= balance\n  ensures result >= 0\n  balance - amount\nend\n\ndef apart(a : Int64, b : Int64) : Int64\n  expects a <= b\n  b - a\nend\n\ndef at(xs : Array(Int64), i : Int64) : Int64\n  expects i >= 0\n  expects i < xs.size\n  xs[i]\nend\n\nputs withdraw(5, 3)\nputs apart(3, 5)\nputs at([1_i64], 0)\n",
        )],
    );
    let cache = dir.join("cache");
    let out = rain(
        &["audit", "--panics", "--format=json", "f.rn"],
        &dir,
        &cache,
    );
    ok(&out);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let main = &v["roots"][0];
    let places: Vec<(u64, &str)> = main["panics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["line"].as_u64().unwrap(), e["codes"][0].as_str().unwrap()))
        .collect();
    assert_eq!(
        places,
        [
            (2, "R0115"),
            (3, "R0115"),
            (9, "R0115"),
            (10, "R0101"),
            (14, "R0115"),
            (15, "R0115"),
        ]
    );
    // The `ensures`, the subtraction's overflow and the index.
    assert_eq!(main["left_out"], 3);
}

/// A `dev` clause isn't in release builds, so nothing that stays there may
/// lean on it: the `ensures` after it still breaks in a release build. The
/// same for a drop whose `rain.yml` makes all its clauses `dev` ones: the
/// index they guard in dev builds is still checked in release builds.
#[test]
fn dev_clauses_prove_nothing_release_builds_keep() {
    let source = "def left(balance : Int64, amount : Int64) : Int64\n  expects balance >= 0\n  dev expects amount >= 0\n  dev expects amount <= balance\n  ensures result >= 0\n  balance - amount\nend\n\nputs left(5, 8)\n";
    let dir = scratch(
        "dev_clauses_prove_nothing",
        &[
            ("f.rn", source),
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ncontracts:\n  release: dev-only\n",
            ),
            (
                "app/src/main.rn",
                "def at(xs : Array(Int64), i : Int64) : Int64\n  expects i >= 0\n  expects i < xs.size\n  xs[i]\nend\n\nputs at([1_i64], 1)\n",
            ),
        ],
    );
    let cache = dir.join("cache");
    let run = |args: &[&str], dir: &Path| {
        let out = rain(args, dir, &cache);
        assert_eq!(out.status.code(), Some(101), "{args:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let dev = run(&["run", "f.rn"], &dir);
    assert!(dev.contains("`left` expects `amount <= balance`"), "{dev}");
    let release = run(&["run", "--release", "f.rn"], &dir);
    assert!(
        release.contains("`left` ensures `result >= 0`"),
        "{release}"
    );
    // The index check stays: in a release build nothing else stops it.
    let app = dir.join("app");
    let dev = run(&["run", "."], &app);
    assert!(dev.contains("`at` expects `i < xs.size`"), "{dev}");
    let release = run(&["run", "--release", "."], &app);
    assert!(release.contains("panic[R0107]"), "{release}");
}

/// A loop of `n` one-line `if`s, which
/// took 17 seconds to prove at 400.
fn big_loop(n: usize) -> String {
    let mut src =
        String::from("def f(n : Int64) : Int64\n  t = 0_i64\n  i = 0_i64\n  while i < n\n");
    for j in 0..n {
        src += &format!("    t = t % 1000 + {j} if i % {} == 0\n", j + 2);
    }
    src + "    i += 1\n  end\n  t\nend\n\nputs f(10)\n"
}

/// What `RAIN_TIMINGS`'s proofs line says: how many functions were looked
/// at, and how many kept every check because proving took too many steps.
fn proof_counts(out: &Output) -> (u64, u64) {
    let err = String::from_utf8_lossy(&out.stderr);
    let line = err
        .lines()
        .find_map(|l| l.strip_prefix("timing: proofs "))
        .unwrap_or_else(|| panic!("no proofs line in {err}"));
    let num = |after: &str| -> u64 {
        let (head, _) = line.split_once(after).unwrap();
        head.rsplit(' ').next().unwrap().parse().unwrap()
    };
    (num(" functions"), num(" past the step limit"))
}

/// Loops of 400 and 1,000 branches are proved within the step limit, so
/// their checks go. Their blocks used to be visited in an order
/// that went around the loop again for each branch, carrying every
/// branch's facts: 17 s for 400, about ten times more each time the loop
/// doubled. The limit counts steps, not time, so this fails the same way
/// on a busy machine as on an idle one if the analysis gets slow again;
/// work growing as the square of the branches would put 1,000 far past it.
#[test]
fn big_loops_are_proved_within_the_step_limit() {
    let dir = scratch(
        "big_loop",
        &[
            ("loop.rn", &big_loop(400)),
            ("loop1000.rn", &big_loop(1000)),
        ],
    );
    let cache = dir.join("cache");
    let started = std::time::Instant::now();
    let out = rain_timed(&["run", "loop.rn"], &dir, &cache);
    ok(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "832\n");
    let (functions, past) = proof_counts(&out);
    assert!(functions > 0);
    assert_eq!(past, 0, "{}", String::from_utf8_lossy(&out.stderr));
    // Only something far off: the step limit is what guards it.
    assert!(started.elapsed().as_secs() < 300, "{:?}", started.elapsed());
    // Each divisor is a constant, so none can be 0, and `i += 1` and each
    // `t % 1000 + j` fit: none of those checks is listed.
    for (file, branches) in [("loop.rn", 400), ("loop1000.rn", 1000)] {
        let audit = rain(&["audit", "--panics", "--format=json", file], &dir, &cache);
        ok(&audit);
        let v: serde_json::Value = serde_json::from_slice(&audit.stdout).unwrap();
        let main = &v["roots"][0];
        assert!(
            main["left_out"].as_u64().unwrap() > 3 * branches,
            "{file}: {main}"
        );
        assert_eq!(
            main["panics"].as_array().unwrap().len(),
            0,
            "{file}: {main}"
        );
    }
}

/// A function past the step limit keeps every check, and `RAIN_TIMINGS`
/// says so: here 1,000 bounded values stay known through a loop of 400
/// branches, so each step looks through over 1,000 facts, about 18 million
/// steps in all.
#[test]
fn functions_past_the_step_limit_keep_their_checks() {
    let mut src = String::from("def f(n : Int64) : Int64\n");
    for k in 0..1000 {
        src += &format!("  a{k} = n & 0xff\n");
    }
    let loop_body = big_loop(400);
    let (_, body) = loop_body.split_once('\n').unwrap();
    let (body, _) = body.split_once("  t\nend\n").unwrap();
    src += body;
    let sum: Vec<String> = (0..1000).map(|k| format!("a{k}")).collect();
    src += &format!("  t + {}\nend\n\nputs f(10)\n", sum.join(" + "));
    let dir = scratch("past_step_limit", &[("limit.rn", &src)]);
    let cache = dir.join("cache");
    let out = rain_timed(&["run", "limit.rn"], &dir, &cache);
    ok(&out);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "10832\n");
    let (_, past) = proof_counts(&out);
    assert_eq!(past, 1, "{}", String::from_utf8_lossy(&out.stderr));
    let audit = rain(
        &["audit", "--panics", "--format=json", "limit.rn"],
        &dir,
        &cache,
    );
    ok(&audit);
    let v: serde_json::Value = serde_json::from_slice(&audit.stdout).unwrap();
    let main = &v["roots"][0];
    assert_eq!(main["left_out"], 0, "{main}");
    assert!(main["panics"].as_array().unwrap().len() > 800, "{main}");
}

/// `RAIN_KEEP_CHECKS=1` builds its own binary: it doesn't take the one a
/// build without it left for the same program (build_record.rs), nor the
/// other way around.
#[test]
fn keep_checks_is_part_of_the_build_record() {
    let dir = scratch(
        "keep_checks_record",
        &[(
            "f.rn",
            "def apart(a : Int64, b : Int64) : Int64\n  expects a <= b\n  ensures result >= 0\n  b - a\nend\n\nputs apart(1, 3)\n",
        )],
    );
    let build = |keep: bool| {
        let mut c = Command::new(rain_bin());
        c.args(["build", "--format=json", "-o", "f", "f.rn"])
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", dir.join("cache"));
        if keep {
            c.env("RAIN_KEEP_CHECKS", "1");
        }
        let out = c.output().unwrap();
        ok(&out);
        !compiled(&out).is_empty()
    };
    assert!(build(false));
    assert!(!build(false), "nothing changed");
    assert!(build(true), "the checks kept are code of their own");
    assert!(!build(true), "nothing changed");
}

/// A C library that makes the resolver rebind: the
/// first answer for a name under `rebind.test` is 1.2.3.4, a public
/// address, and every later one 127.0.0.1; a connect to 1.2.3.4 is refused
/// before anything is sent. Loaded with `LD_PRELOAD` (glibc) or
/// `DYLD_INSERT_LIBRARIES` (macOS).
const REBIND_SHIM: &str = r##"// A resolver that rebinds: the first answer for a name under
// rebind.test is 1.2.3.4, a public address, and every later one is
// 127.0.0.1. A connect to 1.2.3.4 is refused here, so nothing leaves the
// machine. Each answer and refused connect is logged on stderr.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>

static char names[16][64];
static int counts[16];

static const char *rebind(const char *node) {
  size_t n = node ? strlen(node) : 0;
  const char *suffix = ".rebind.test";
  size_t s = strlen(suffix);
  if (n <= s || n >= 64 || strcmp(node + n - s, suffix) != 0) return node;
  int i = 0;
  while (i < 16 && names[i][0] && strcmp(names[i], node) != 0) i++;
  if (i == 16) return node;
  if (!names[i][0]) strcpy(names[i], node);
  const char *to = ++counts[i] == 1 ? "1.2.3.4" : "127.0.0.1";
  fprintf(stderr, "shim: %s answer %d -> %s\n", node, counts[i], to);
  return to;
}

static int refused(const struct sockaddr *addr) {
  if (addr->sa_family != AF_INET) return 0;
  const unsigned char *b = (const unsigned char *)&((const struct sockaddr_in *)addr)->sin_addr;
  if (b[0] != 1 || b[1] != 2 || b[2] != 3 || b[3] != 4) return 0;
  fprintf(stderr, "shim: connect to 1.2.3.4 refused\n");
  errno = ECONNREFUSED;
  return 1;
}

#ifdef __APPLE__
static int shim_getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res) {
  return getaddrinfo(rebind(node), service, hints, res);
}
static int shim_connect(int fd, const struct sockaddr *addr, socklen_t len) {
  if (refused(addr)) return -1;
  return connect(fd, addr, len);
}
__attribute__((used)) static struct { const void *with, *what; } interposed[] __attribute__((section("__DATA,__interpose"))) = {
  {(const void *)shim_getaddrinfo, (const void *)getaddrinfo},
  {(const void *)shim_connect, (const void *)connect},
};
#else
int getaddrinfo(const char *node, const char *service, const struct addrinfo *hints, struct addrinfo **res) {
  int (*real)(const char *, const char *, const struct addrinfo *, struct addrinfo **) = dlsym(RTLD_NEXT, "getaddrinfo");
  return real(rebind(node), service, hints, res);
}
int connect(int fd, const struct sockaddr *addr, socklen_t len) {
  int (*real)(int, const struct sockaddr *, socklen_t) = dlsym(RTLD_NEXT, "connect");
  if (refused(addr)) return -1;
  return real(fd, addr, len);
}
#endif
"##;

/// An app on a server at 127.0.0.1: its own check of a name, then a plain
/// get; and a get with `deny_private: true`.
const REBIND_APP: &str = r##"# DNS rebinding against Http::Client (CVE-CHECKLIST H-68), with a
# resolver that answers 1.2.3.4 first and 127.0.0.1 after (the shim).
require "http"
require "tls"

struct Stop
  include Error

  def message : String = "stop"
end

def serve(listener : TcpListener) : Nil | IoError | Cancelled
  served = 0
  while true
    conn = try listener.accept
    text = ""
    while !text.includes?("\r\n\r\n")
      chunk = try conn.read(4096)
      break if chunk.empty?
      text << chunk
    end
    body = "reached"
    if text.starts_with?("GET /count ")
      body = "served #{served}"
    else
      served += 1
    end
    _ = conn.write("HTTP/1.1 200 OK\r\ncontent-length: #{body.bytesize}\r\nconnection: close\r\n\r\n#{body}")
  end
  nil
end

def show(r : Http::Response | Http::ClientError | Tls::TlsError | IoError | Cancelled | TimeoutError) : String
  case r
  in Http::Response then "#{r.status} #{r.body}"
  in Http::ClientError then "client error: #{r.message}"
  in Tls::TlsError then "TLS: #{r.message}"
  in IoError then "IO: #{r.message}"
  in Cancelled then "cancelled"
  in TimeoutError then "timed out"
  end
end

def run(port : Int64) : Stop
  # An app that checks the name's addresses itself, then lets the client
  # resolve the name again.
  r = Dns.resolve("one.rebind.test")
  if r.is_a?(Array(IpAddress))
    fine = true
    r.each { |a| fine = false unless a.global? }
    puts "the app's own check: #{r.map { |a| a.to_s }.join(", ")}, global: #{fine}"
  end
  puts "then a plain get: #{show(Http::Client.get("http://one.rebind.test:#{port}/"))}"
  puts "deny_private: #{show(Http::Client.get("http://two.rebind.test:#{port}/", deny_private: true))}"
  puts "requests the server saw: #{show(Http::Client.get("http://127.0.0.1:#{port}/count"))}"
  Stop.new
end

listener = TcpListener.bind("127.0.0.1", 0)
if listener.is_a?(TcpListener)
  port = listener.port
  r = scope(timeout: 60.seconds) do |s|
    s.spawn { serve(listener) }
    s.spawn(port) { |p| run(p) }
    nil
  end
  puts r.is_a?(Stop) ? "done" : "not done"
end
"##;

/// DNS rebinding (SPEC §14, "IP addresses and the SSRF
/// guard"): with a resolver that answers a public address first and
/// 127.0.0.1 after, an app that checks the name and then lets the client
/// resolve it again reaches the local server, while `deny_private: true`
/// resolves once and connects only to the address it checked (refused by
/// the shim), and the server sees nothing from it.
#[test]
fn deny_private_connects_only_to_the_address_it_checked() {
    let dir = scratch(
        "rebinding",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ncapabilities: [net]\n",
            ),
            ("src/main.rn", REBIND_APP),
            ("shim.c", REBIND_SHIM),
        ],
    );
    let (lib, var) = if cfg!(target_os = "macos") {
        ("libshim.dylib", "DYLD_INSERT_LIBRARIES")
    } else {
        ("libshim.so", "LD_PRELOAD")
    };
    let shim = dir.join(lib);
    let mut cc = Command::new("cc");
    cc.args(["-shared", "-fPIC", "-o"])
        .arg(&shim)
        .arg(dir.join("shim.c"));
    if !cfg!(target_os = "macos") {
        cc.arg("-ldl");
    }
    let cc = cc.output().unwrap();
    assert!(
        cc.status.success(),
        "{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    ok(&rain(&["build", "-o", "app"], &dir, &dir.join("cache")));
    let out = Command::new(dir.join("app"))
        .env(var, &shim)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        stdout,
        "the app's own check: 1.2.3.4, global: true\n\
         then a plain get: 200 reached\n\
         deny_private: IO: Connection refused\n\
         requests the server saw: 200 served 1\n\
         done\n",
        "{stderr}"
    );
    // The client asked about two.rebind.test once and connected to the
    // answer it checked.
    assert!(
        stderr.contains("shim: two.rebind.test answer 1 -> 1.2.3.4\n"),
        "{stderr}"
    );
    assert!(!stderr.contains("two.rebind.test answer 2"), "{stderr}");
    assert!(
        stderr.contains("shim: connect to 1.2.3.4 refused\n"),
        "{stderr}"
    );
}

/// A resolver that takes its time, preloaded into a program: names with
/// ".slow.test" in them wait SLOW_MS milliseconds, then answer 127.0.0.1.
const SLOW_SHIM: &str = include_str!("slow_resolver.c");

/// Lookups against the slow resolver (SLOW_SHIM); the first argument picks
/// what it tries.
const SLOW_APP: &str = r##"# Host-name lookups against a resolver that takes its time (the shim:
# names with `.slow.test` in them answer 127.0.0.1 after SLOW_MS
# milliseconds). Each mode prints what happened and whether it was in
# time; the first argument picks the mode.
require "http"
require "tls"

def ms(since : Duration) : Int64 = (Time.monotonic - since).to_milliseconds

def within(since : Duration, limit : Int64) : String
  took = ms(since)
  took < limit ? "in time" : "late (#{took} ms)"
end

def kind(r : Http::Response | Http::ClientError | Tls::TlsError | IoError | Cancelled | TimeoutError) : String
  case r
  in Http::Response then "response #{r.status}"
  in Http::ClientError then "client error: #{r.message}"
  in Tls::TlsError then "TLS: #{r.message}"
  in IoError then "IO: #{r.message}"
  in Cancelled then "cancelled"
  in TimeoutError then "timed out"
  end
end

# The client's own timeout covers the lookup, with and without
# `deny_private` (which resolves through `Dns.resolve`).
def client : Nil
  t = Time.monotonic
  c = Http::Client.new("x.slow.test", 9, timeout: 1.seconds)
  puts "client: #{kind(c.get!("/"))}, #{within(t, 3000)}"
  t = Time.monotonic
  d = Http::Client.new("y.slow.test", 9, timeout: 1.seconds, deny_private: true)
  puts "deny_private: #{kind(d.get!("/"))}, #{within(t, 3000)}"
end

# A scope's timeout covers `Dns.resolve`, `TcpStream.connect` by name (and
# with a zone, which goes to the resolver whole) and `TcpListener.bind`.
def scopes : Nil
  t = Time.monotonic
  r = scope(timeout: 1.seconds) do |s|
    d = Dns.resolve("x.slow.test")
    d.is_a?(Array(IpAddress)) ? "resolved" : "failed"
  end
  puts "Dns.resolve: #{r.is_a?(TimeoutError) ? "timed out" : r}, #{within(t, 3000)}"
  t = Time.monotonic
  r = scope(timeout: 1.seconds) do |s|
    c = TcpStream.connect("x.slow.test", 9)
    c.is_a?(TcpStream) ? "connected" : "failed"
  end
  puts "TcpStream.connect: #{r.is_a?(TimeoutError) ? "timed out" : r}, #{within(t, 3000)}"
  t = Time.monotonic
  r = scope(timeout: 1.seconds) do |s|
    c = TcpStream.connect("z.slow.test%lo0", 9)
    c.is_a?(TcpStream) ? "connected" : "failed"
  end
  puts "with a zone: #{r.is_a?(TimeoutError) ? "timed out" : r}, #{within(t, 3000)}"
  t = Time.monotonic
  r = scope(timeout: 1.seconds) do |s|
    l = TcpListener.bind("b.slow.test", 0)
    l.is_a?(TcpListener) ? "bound" : "failed"
  end
  puts "TcpListener.bind: #{r.is_a?(TimeoutError) ? "timed out" : r}, #{within(t, 3000)}"
end

def lookup(name : String, ticks : Shared(Atomic(Int64)), during : Shared(Atomic(Int64))) : Nil
  d = Dns.resolve(name)
  during.borrow.set(ticks.borrow.get)
  puts "lookup: #{d.is_a?(Array(IpAddress)) ? d.map { |a| a.to_s }.join(", ") : "failed"}"
end

def tick(ticks : Shared(Atomic(Int64)), n : Int64) : Nil
  i = 0
  while i < n
    _ = sleep(50.milliseconds)
    ticks.borrow.add(1)
    i += 1
  end
end

# Another fiber on the thread goes on while one waits for a lookup that
# takes 2 s: 30 ticks of 50 ms, all before the lookup ends.
def ticker : Nil
  ticks = Shared.new(Atomic(Int64).new(0))
  during = Shared.new(Atomic(Int64).new(-1))
  scope do |s|
    s.spawn { lookup("t.slow.test", ticks, during) }
    s.spawn { tick(ticks, 30) }
    nil
  end
  n = during.borrow.get
  puts "ticks while the lookup waited: #{n >= 20 ? "20 or more" : n.to_s}"
end

def one(k : Int64, resolved : Shared(Atomic(Int64))) : Nil
  d = Dns.resolve("n#{k}.slow.test")
  if d.is_a?(Array(IpAddress))
    resolved.borrow.add(1) if d.size == 1 && d[0].to_s == "127.0.0.1"
  end
end

# `n` lookups at once, all finishing (or a timeout first).
def many(n : Int64, limit : Duration?) : Nil
  t = Time.monotonic
  resolved = Shared.new(Atomic(Int64).new(0))
  if l = limit
    r = scope(timeout: l) do |s|
      i = 0
      while i < n
        s.spawn(i) { |k| one(k, resolved) }
        i += 1
      end
      nil
    end
    puts "many: #{r.is_a?(TimeoutError) ? "timed out" : "finished"}, #{resolved.borrow.get} of #{n} resolved, #{within(t, 3000)}"
  else
    scope do |s|
      i = 0
      while i < n
        s.spawn(i) { |k| one(k, resolved) }
        i += 1
      end
      nil
    end
    puts "many: #{resolved.borrow.get} of #{n} resolved"
  end
end

# A lookup given up on: its helper finishes after the fiber has moved on.
# Then lookups still work.
def abandon : Nil
  r = scope(timeout: 200.milliseconds) do |s|
    d = Dns.resolve("a.slow.test")
    d.is_a?(Array(IpAddress)) ? "resolved" : "failed"
  end
  puts "abandoned: #{r.is_a?(TimeoutError) ? "timed out" : r}"
  _ = sleep(1.seconds)
  d = Dns.resolve("c.slow.test")
  puts "after: #{d.is_a?(Array(IpAddress)) ? d.map { |a| a.to_s }.join(", ") : "failed"}"
  l = Dns.resolve("localhost")
  puts "localhost: #{l.is_a?(Array(IpAddress)) && !l.empty? ? "resolved" : "failed"}"
end

# Gives up on a lookup and ends while its helper still waits.
def leave : Nil
  r = scope(timeout: 100.milliseconds) do |s|
    d = Dns.resolve("e.slow.test")
    d.is_a?(Array(IpAddress)) ? "resolved" : "failed"
  end
  puts "leaving: #{r.is_a?(TimeoutError) ? "timed out" : r}"
end

mode = Os.args.size > 0 ? Os.args[0].clone : ""
count = 300_i64
if Os.args.size > 1
  if c = Os.args[1].to_i64
    count = c
  end
end
case mode
when "client" then client
when "scopes" then scopes
when "ticker" then ticker
when "many" then many(count, nil)
when "many-timeout" then many(count, 500.milliseconds)
when "abandon" then abandon
when "leave" then leave
else
  puts "modes: client, scopes, ticker, many [N], many-timeout [N], abandon, leave"
end
"##;

/// Builds SLOW_APP (the dev flavor, whose runtime checks `Lock`s) and the
/// slow resolver in a scratch directory named `name`, and a release build
/// under AddressSanitizer too when `asan`: the
/// directory, the shim's path and the variable that preloads it.
fn slow_resolver_app(name: &str, asan: bool) -> (PathBuf, PathBuf, &'static str) {
    let dir = scratch(
        name,
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ncapabilities: [net]\n",
            ),
            ("src/main.rn", SLOW_APP),
            ("shim.c", SLOW_SHIM),
        ],
    );
    let (lib, var) = if cfg!(target_os = "macos") {
        ("libshim.dylib", "DYLD_INSERT_LIBRARIES")
    } else {
        ("libshim.so", "LD_PRELOAD")
    };
    let shim = dir.join(lib);
    let mut cc = Command::new("cc");
    cc.args(["-shared", "-fPIC", "-o"])
        .arg(&shim)
        .arg(dir.join("shim.c"));
    if !cfg!(target_os = "macos") {
        cc.args(["-ldl", "-lpthread"]);
    }
    let cc = cc.output().unwrap();
    assert!(
        cc.status.success(),
        "{}",
        String::from_utf8_lossy(&cc.stderr)
    );
    ok(&rain(
        &["build", "--fast", "-o", "app"],
        &dir,
        &dir.join("cache"),
    ));
    if asan {
        ok(&rain(
            &["build", "--sanitize", "address", "-o", "app-asan"],
            &dir,
            &dir.join("cache"),
        ));
    }
    (dir, shim, var)
}

/// Runs the slow-resolver app `bin` with `args`, the shim waiting
/// `slow_ms` and the extra environment `env`: its stdout, its stderr and
/// how long it ran.
fn run_slow(
    dir: &Path,
    bin: &str,
    shim: &Path,
    var: &str,
    args: &[&str],
    slow_ms: u64,
    env: &[(&str, &str)],
) -> (String, String, std::time::Duration) {
    let start = std::time::Instant::now();
    let out = Command::new(dir.join(bin))
        .args(args)
        .env(var, shim)
        .env("SLOW_MS", slow_ms.to_string())
        .envs(env.iter().copied())
        .output()
        .unwrap();
    let took = start.elapsed();
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{args:?}: {stdout}{stderr}");
    (stdout, stderr, took)
}

/// The highest count the shim logged as `shim: WHAT N`.
fn shim_most(stderr: &str, what: &str) -> usize {
    let prefix = format!("shim: {what} ");
    stderr
        .lines()
        .filter_map(|l| l.strip_prefix(&prefix))
        .filter_map(|n| n.parse().ok())
        .max()
        .unwrap_or(0)
}

/// A host-name lookup waits in the scheduler while a helper thread asks
/// the resolver, so
/// a timeout covers it: `Http::Client`'s, with and without
/// `deny_private`, and a scope's around `Dns.resolve`,
/// `TcpStream.connect` by name (also with a zone) and `TcpListener.bind`.
/// The resolver takes 5 s here; each gives up after 1 s. Before, each took
/// the resolver's 5 s.
#[test]
fn slow_lookups_time_out() {
    let (dir, shim, var) = slow_resolver_app("slow_lookups_time_out", false);
    let (stdout, stderr, _) = run_slow(&dir, "app", &shim, var, &["client"], 5000, &[]);
    assert_eq!(
        stdout, "client: timed out, in time\ndeny_private: timed out, in time\n",
        "{stderr}"
    );
    let (stdout, stderr, _) = run_slow(&dir, "app", &shim, var, &["scopes"], 5000, &[]);
    assert_eq!(
        stdout,
        "Dns.resolve: timed out, in time\n\
         TcpStream.connect: timed out, in time\n\
         with a zone: timed out, in time\n\
         TcpListener.bind: timed out, in time\n",
        "{stderr}"
    );
}

/// While one fiber waits 2 s for a lookup, another on the same thread
/// ticks every 50 ms (before, it waited too: 0 ticks). 300 lookups at once
/// use at most `RAIN_DNS_THREADS` helpers (16 here) and all finish; with
/// the default cap (512) they all wait at once.
#[test]
fn slow_lookups_leave_the_thread_free() {
    let (dir, shim, var) = slow_resolver_app("slow_lookups_free", false);
    let (stdout, stderr, _) = run_slow(&dir, "app", &shim, var, &["ticker"], 2000, &[]);
    assert_eq!(
        stdout, "lookup: 127.0.0.1\nticks while the lookup waited: 20 or more\n",
        "{stderr}"
    );
    let (stdout, stderr, _) = run_slow(
        &dir,
        "app",
        &shim,
        var,
        &["many", "300"],
        100,
        &[("RAIN_DNS_THREADS", "16")],
    );
    assert_eq!(stdout, "many: 300 of 300 resolved\n", "{stderr}");
    assert_eq!(shim_most(&stderr, "at once"), 16, "{stderr}");
    assert_eq!(shim_most(&stderr, "threads"), 16, "{stderr}");
    let (stdout, stderr, took) = run_slow(&dir, "app", &shim, var, &["many", "300"], 1000, &[]);
    assert_eq!(stdout, "many: 300 of 300 resolved\n", "{stderr}");
    assert_eq!(shim_most(&stderr, "at once"), 300, "{stderr}");
    assert!(took.as_secs() < 10, "{took:?}");
}

/// A lookup given up on: its helper finishes after the fiber has moved on
/// and frees what it holds, and lookups still work after (with the leak
/// check, and under AddressSanitizer with LeakSanitizer). 300 lookups that
/// time out, most still queued, leave nothing behind, and a program that
/// ends while helpers still wait for the resolver ends at once.
#[test]
fn abandoned_lookups_are_freed() {
    let (dir, shim, var) = slow_resolver_app("abandoned_lookups", true);
    let leaks = [
        ("RAIN_CHECK_LEAKS", "1"),
        // gcc links AddressSanitizer as a shared library, which stops when
        // another (the shim) was loaded before it.
        ("ASAN_OPTIONS", "detect_leaks=1:verify_asan_link_order=0"),
    ];
    for bin in ["app", "app-asan"] {
        let (stdout, stderr, _) = run_slow(&dir, bin, &shim, var, &["abandon"], 600, &leaks);
        assert_eq!(
            stdout, "abandoned: timed out\nafter: 127.0.0.1\nlocalhost: resolved\n",
            "{bin}: {stderr}"
        );
        let mut env = leaks.to_vec();
        env.push(("RAIN_DNS_THREADS", "16"));
        let (stdout, stderr, took) =
            run_slow(&dir, bin, &shim, var, &["many-timeout", "300"], 10000, &env);
        assert_eq!(
            stdout, "many: timed out, 0 of 300 resolved, in time\n",
            "{bin}: {stderr}"
        );
        assert!(shim_most(&stderr, "threads") <= 16, "{bin}: {stderr}");
        assert!(took.as_secs() < 5, "{bin}: {took:?}");
        let (stdout, stderr, took) = run_slow(&dir, bin, &shim, var, &["leave"], 10000, &leaks);
        assert_eq!(stdout, "leaving: timed out\n", "{bin}: {stderr}");
        assert!(took.as_secs() < 5, "{bin}: {took:?}");
    }
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}

/// Older glibc (Ubuntu 22.04 has 2.35) declares `RTLD_DEFAULT` only under
/// `_GNU_SOURCE`, which the runtime doesn't define: no program could be
/// built there. Its header is imitated in front of the system's.
#[cfg(target_os = "linux")]
#[test]
fn the_runtime_compiles_with_an_older_glibc() {
    let dir = scratch(
        "older_glibc",
        &[
            (
                "include/dlfcn.h",
                "#include_next <dlfcn.h>\n#undef RTLD_DEFAULT\n",
            ),
            ("app.rn", "puts \"built\"\n"),
        ],
    );
    let out = Command::new(rain_bin())
        .args(["run", "app.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join("cache"))
        .env("C_INCLUDE_PATH", dir.join("include"))
        .output()
        .unwrap();
    ok(&out);
    assert_eq!(out.stdout, b"built\n");
}

/// gcc put the value of the runtime's stand-in for the table of embedded
/// files in place of the real one, so a program it built had none.
#[cfg(target_os = "linux")]
#[test]
fn gcc_built_programs_read_embedded_files() {
    if Command::new("gcc").arg("--version").output().is_err() {
        return;
    }
    let dir = scratch(
        "gcc_embed",
        &[
            ("rain.yml", MANIFEST),
            ("src/hello.txt", "built in\n"),
            (
                "src/main.rn",
                "TEXT = embed_text(\"hello.txt\")\nFILES = embed(\"*.txt\")\nprint TEXT\nprint FILES.text(\"hello.txt\")\n",
            ),
        ],
    );
    let with_gcc = |args: &[&str]| {
        Command::new(rain_bin())
            .args(args)
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", dir.join("cache"))
            .env("CC", "gcc")
            .output()
            .unwrap()
    };
    let out = with_gcc(&["run"]);
    ok(&out);
    assert_eq!(out.stdout, b"built in\nbuilt in\n");
    ok(&with_gcc(&["build", "-o", "app"]));
    std::fs::remove_file(dir.join("src/hello.txt")).unwrap();
    let out = Command::new(dir.join("app")).output().unwrap();
    ok(&out);
    assert_eq!(out.stdout, b"built in\nbuilt in\n");
}
