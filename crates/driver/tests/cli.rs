//! End-to-end tests of the `rain` binary.

mod tmp;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn rain(args: &[&str], dir: &Path) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A fresh directory with the given files (path, contents).
fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tmp::fresh(name);
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    dir
}

/// Every `rain` the tests start uses a cache in the target directory
/// (`.cargo/config.toml`), never the shared `~/.cache/rain`, which other
/// builds use and an automatic trim would change.
#[test]
fn tests_never_use_the_shared_cache() {
    let dir = PathBuf::from(std::env::var_os("RAIN_CACHE_DIR").expect("RAIN_CACHE_DIR is set"));
    assert!(dir.ends_with("target/tmp/rain-cache"), "{}", dir.display());
    if let Some(home) = std::env::var_os("HOME") {
        assert!(!dir.starts_with(Path::new(&home).join(".cache")));
    }
}

fn json(out: &Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stdout)))
}

fn codes(out: &Output) -> Vec<String> {
    json(out)["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["code"].as_str().unwrap().to_string())
        .collect()
}

const MANIFEST: &str = "name: app\nedition: \"2026\"\n";

#[test]
fn repo_manifest_is_valid() {
    let out = rain(&["check"], &repo());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("checked drop `rain`"), "{stderr}");
}

#[test]
fn check_finds_manifest_in_parent() {
    let out = rain(&["check"], &repo().join("crates/driver"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn bad_manifest_human() {
    let dir = scratch(
        "bad_human",
        &[("rain.yml", "name: WeatherApp\nedition: \"2026\"\n")],
    );
    let out = rain(&["check"], &dir);
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let expected = "\
error[E0803]: drop name `WeatherApp` isn't snake_case
 --> rain.yml:1:7
  |
1 | name: WeatherApp
  |       ^^^^^^^^^^ must be lowercase letters, digits and single underscores, starting with a letter
  = fix: rename to `weather_app` (rain fix applies this)

error: 1 error; run `rain explain <code>` for details
";
    assert_eq!(stderr, expected);
}

#[test]
fn bad_manifest_json() {
    let dir = scratch(
        "bad_json",
        &[(
            "rain.yml",
            "name: app\nedition: \"2026\"\ncapabilities: [nett]\n",
        )],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(out.status.code(), Some(1));
    let v = json(&out);
    let d = &v["diagnostics"][0];
    assert_eq!(d["code"], "E0805");
    assert_eq!(d["span"]["file"], "rain.yml");
    assert_eq!(d["span"]["line"], 3);
    assert_eq!(d["span"]["col"], 16);
    assert_eq!(d["fix"]["edits"][0]["replacement"], "net");
    assert_eq!(d["fix"]["applicability"], "suggestion");
    assert_eq!(v["summary"]["errors"], 1);
}

#[test]
fn missing_file() {
    let out = rain(&["check", "--format=json", "nope/main.rn"], &repo());
    assert_eq!(out.status.code(), Some(1));
    let v = json(&out);
    assert_eq!(v["diagnostics"][0]["code"], "E0001");
    assert_eq!(v["diagnostics"][0]["span"], serde_json::Value::Null);
}

#[test]
fn drop_with_requires_and_dependency() {
    let dir = scratch(
        "drop_ok",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  json_parser:\n    path: ../json_parser\n",
            ),
            (
                "app/src/main.rn",
                "require \"json_parser\"\nrequire \"./models/user\"\n\nputs User.new(name: \"a\").name\n",
            ),
            (
                "app/src/models/user.rn",
                "struct User\n  getter name : String\nend\n",
            ),
            (
                "json_parser/rain.yml",
                "name: json_parser\nedition: \"2026\"\n",
            ),
            (
                "json_parser/src/json_parser.rn",
                "def parse(s : String) : Int64 = s.size\n",
            ),
        ],
    );
    let out = rain(&["check"], &dir.join("app"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains("checked drop `app`: 2 files, 1 dependency"),
        "{stderr}"
    );
}

/// A path dependency that another dependency also requires is locked as
/// the main drop reaches it, whichever `require` is resolved last.
///
///
#[test]
fn lock_keeps_path_dependencies_relative_to_the_main_drop() {
    let dir = scratch(
        "lock_paths",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  contract:\n    path: ../contract\n  objects:\n    path: ../shop/objects\n",
            ),
            (
                "app/src/main.rn",
                "require \"contract\"\nrequire \"objects\"\n\nputs Objects.twice + Contract.limit\n",
            ),
            (
                "shop/objects/rain.yml",
                "name: objects\nedition: \"2026\"\ndependencies:\n  contract:\n    path: ../../contract\n",
            ),
            (
                "shop/objects/src/objects.rn",
                "require \"contract\"\n\n# Twice the limit.\ndef twice : Int64 = Contract.limit * 2\n",
            ),
            ("contract/rain.yml", "name: contract\nedition: \"2026\"\n"),
            (
                "contract/src/contract.rn",
                "# The limit.\ndef limit : Int64 = 3\n",
            ),
        ],
    );
    let app = dir.join("app");
    let want = "contract:\n  path: ../contract\nobjects:\n  path: ../shop/objects\n";
    for _ in 0..2 {
        let out = rain(&["run", "."], &app);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "9\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let lock = std::fs::read_to_string(app.join("rain.lock")).unwrap();
        assert!(lock.ends_with(want), "{lock}");
    }
}

#[test]
fn dependency_namespaces() {
    let dir = scratch(
        "dep_ns",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  json_parser:\n    path: ../json_parser\n",
            ),
            (
                "app/src/main.rn",
                "require \"json_parser\"\nrequire \"./report\"\n\nputs JsonParser.parse(\"[1]\")\nputs JsonParser.secret\nputs summary\n",
            ),
            (
                "app/src/report.rn",
                "def summary : Int64 = JsonParser.parse(\"x\")\n",
            ),
            (
                "json_parser/rain.yml",
                "name: json_parser\nedition: \"2026\"\n",
            ),
            (
                "json_parser/src/json_parser.rn",
                "def parse(s : String) : Int64 = s.size\n\nprivate def secret : Int64 = 1\n",
            ),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    // `secret` is private to its drop; report.rn uses JsonParser without requiring it.
    assert_eq!(codes(&out), ["E0412", "E0216"]);
    let v = json(&out);
    assert_eq!(v["diagnostics"][1]["span"]["file"], "src/report.rn");
    assert_eq!(
        v["diagnostics"][1]["fix"]["edits"][0]["replacement"],
        "require \"json_parser\"\n"
    );
}

/// A drop may name a type like an `os`-layer core type (`Channel`): inside
/// the drop its own type wins, with one L0008 at the definition; other
/// drops see it as `Drop::Channel`, and `Channel` there is the core type
/// (SPEC §3, Q13).
#[test]
fn drop_type_hides_os_core_type() {
    let dir = scratch(
        "drop_type_hides_os_core_type",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  teams:\n    path: ../teams\n",
            ),
            (
                "app/src/main.rn",
                "require \"teams\"\n\nc = Teams::Channel.new(name: \"general\")\nputs Teams.describe(c)\nch = Channel(Int64).new(1)\n_ = ch.send(7)\nr = ch.receive\nputs r if r.is_a?(Int64)\n",
            ),
            ("teams/rain.yml", "name: teams\nedition: \"2026\"\n"),
            (
                "teams/src/teams.rn",
                "require \"./channel\"\n\n# Describes a channel.\n#\n# ```rain\n# require \"teams\"\n#\n# Teams.describe(Teams::Channel.new(name: \"a\")) # => \"#a\"\n# ```\ndef describe(c : Channel) : String = \"##{c.name}\"\n",
            ),
            (
                "teams/src/channel.rn",
                "# A team's channel.\n#\n# ```rain\n# require \"teams\"\n#\n# Teams::Channel.new(name: \"a\").name # => \"a\"\n# ```\nstruct Channel\n  getter name : String\nend\n",
            ),
        ],
    );
    let out = rain(&["run"], &dir.join("app"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "#general\n7\n");
    let out = rain(&["check", "--format=json"], &dir.join("teams"));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let codes: Vec<&str> = v["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["L0008"], "{v}");
    assert!(out.status.success());
}

/// A drop's main type shares its namespace's name: `Greeter`
/// is the type, and the drop's functions and other types are still reached
/// through it.
#[test]
fn drop_main_type() {
    let lib = ("greeter/rain.yml", "name: greeter\nedition: \"2026\"\n");
    let app_yml = (
        "app/rain.yml",
        "name: app\nedition: \"2026\"\ndependencies:\n  greeter:\n    path: ../greeter\n",
    );
    let dir = scratch(
        "drop_main_type",
        &[
            app_yml,
            (
                "app/src/main.rn",
                "require \"greeter\"\n\ng = Greeter.new(name: Greeter.default_name)\nputs g.greet(Greeter::Style::Loud)\nputs Greeter.shout(\"hi\")\nputs Greeter.version\n",
            ),
            lib,
            (
                "greeter/src/greeter.rn",
                "struct Greeter\n  getter name : String\n\n  def self.version : String = \"1.0\"\n\n  def greet(style : Style) : String\n    case style\n    when Style::Loud then Greeter.shout(\"hello \" + name)\n    else \"hello \" + name\n    end\n  end\nend\n\nenum Style\n  Plain\n  Loud\nend\n\ndef default_name : String = \"rain\"\n\ndef shout(s : String) : String = s.upcase\n",
            ),
        ],
    );
    let out = rain(&["run"], &dir.join("app"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "HELLO RAIN\nHI\n1.0\n"
    );

    // A drop function and a class method of the main type can't share a name.
    let dir = scratch(
        "drop_main_type_clash",
        &[
            app_yml,
            (
                "app/src/main.rn",
                "require \"greeter\"\n\nputs Greeter.make\n",
            ),
            lib,
            (
                "greeter/src/greeter.rn",
                "struct Greeter\n  def self.make : Int64 = 1\nend\n\ndef make : Int64 = 2\n",
            ),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0410"]);
}

/// An alias may name another drop's namespace (SPEC §3, Q25a): a drop
/// that moved its object store into `shelf_objects` keeps `Objects::...`
/// working with `alias Objects = ShelfObjects`, and other drops reach a
/// public one as `Shelf::Objects`; a private one stays in its drop (E0412).
#[test]
fn module_alias_across_drops() {
    let objects = [
        (
            "shelf_objects/rain.yml",
            "name: shelf_objects\nedition: \"2026\"\ndoc_examples: false\n",
        ),
        (
            "shelf_objects/src/shelf_objects.rn",
            "VERSION = 3_i64\n\nstruct Store\n  getter count : Int64\nend\n\ndef open(count : Int64) : Store = Store.new(count)\n",
        ),
        (
            "shelf/rain.yml",
            "name: shelf\nedition: \"2026\"\ndoc_examples: false\ndependencies:\n  shelf_objects:\n    path: ../shelf_objects\n",
        ),
        (
            "shelf/src/aliases.rn",
            "require \"shelf_objects\"\n\nalias Objects = ShelfObjects\nprivate alias Hidden = ShelfObjects\n",
        ),
        (
            "shelf/src/shelf.rn",
            "require \"./aliases\"\nrequire \"./more\"\n\ndef total : Int64 = Objects.open(2).count + Hidden::VERSION + more\n",
        ),
        (
            "shelf/src/more.rn",
            "require \"./aliases\"\n\ndef more : Int64 = Hidden.open(10).count\n",
        ),
        (
            "app/rain.yml",
            "name: app\nedition: \"2026\"\ndependencies:\n  shelf:\n    path: ../shelf\n",
        ),
    ];
    let mut files = objects.to_vec();
    files.push((
        "app/src/main.rn",
        "require \"shelf\"\n\nputs Shelf::Objects.open(5).count\nputs Shelf::Objects::VERSION\ns : Shelf::Objects::Store = Shelf::Objects::Store.new(6)\nputs s.count\nputs Shelf.total\n",
    ));
    let dir = scratch("module_alias_across_drops", &files);
    let out = rain(&["run"], &dir.join("app"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "5\n3\n6\n15\n");

    let mut files = objects.to_vec();
    files.push((
        "app/src/main.rn",
        "require \"shelf\"\n\nputs Shelf::Hidden::VERSION\nputs Shelf::Hidden.open(1).count\n",
    ));
    let dir = scratch("module_alias_private", &files);
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0412", "E0412"]);
}

#[test]
fn drop_rules() {
    let dir = scratch(
        "drop_rules",
        &[
            ("rain.yml", MANIFEST),
            (
                "src/main.rn",
                "require \"./config\"\nrequire \"websockets\"\n",
            ),
            (
                "src/config.rn",
                "def defaults : Int64 = 1\n\nputs \"side effect\"\n",
            ),
            ("src/leftover.rn", "def old = 1\n"),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0211", "E0212", "L0001"]);
    let v = json(&out);
    assert_eq!(v["diagnostics"][1]["span"]["file"], "src/config.rn");
    assert_eq!(v["diagnostics"][2]["severity"], "warning");
}

#[test]
fn entry_file_rules() {
    let dir = scratch("no_entry", &[("rain.yml", MANIFEST), ("src/other.rn", "")]);
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out)[0], "E0214");

    let dir = scratch(
        "two_entries",
        &[
            ("rain.yml", MANIFEST),
            ("src/main.rn", ""),
            ("src/app.rn", ""),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0214"]);

    // A manifest without src/ has nothing more to check.
    let dir = scratch("no_src", &[("rain.yml", MANIFEST)]);
    assert!(rain(&["check"], &dir).status.success());
}

#[test]
fn dependency_errors() {
    let dir = scratch(
        "dep_errors",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  http:\n    git: https://example.com/http\n  json_2:\n    path: ../a\n  json2:\n    path: ../b\n",
            ),
            ("src/main.rn", "require \"http\"\n"),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0213"]);

    // A repository git can't reach.
    let dir = scratch(
        "git_dep",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  http:\n    git: file:///nonexistent/rain/http\n",
            ),
            ("src/main.rn", "require \"http\"\n"),
        ],
    );
    let out = Command::new(rain_bin())
        .args(["check", "--format=json"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .output()
        .unwrap();
    assert_eq!(codes(&out), ["E0807"]);
}

/// `rain fmt` replaces a file atomically (a temporary file renamed over
/// it; security review finding 29): its permissions stay, a symlink is
/// written through to its target and stays a symlink, and no temporary
/// file is left.
#[test]
fn fmt_writes_atomically() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("fmt_atomic", &[("a.rn", "x=1\n"), ("real/b.rn", "y=2\n")]);
    std::fs::set_permissions(dir.join("a.rn"), std::fs::Permissions::from_mode(0o640)).unwrap();
    std::os::unix::fs::symlink("real/b.rn", dir.join("b.rn")).unwrap();
    assert!(rain(&["fmt", "a.rn", "b.rn"], &dir).status.success());
    assert_eq!(
        std::fs::read_to_string(dir.join("a.rn")).unwrap(),
        "x = 1\n"
    );
    let mode = std::fs::metadata(dir.join("a.rn"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o640);
    assert!(
        std::fs::symlink_metadata(dir.join("b.rn"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("real/b.rn")).unwrap(),
        "y = 2\n"
    );
    let left: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .chain(std::fs::read_dir(dir.join("real")).unwrap())
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn fmt_command() {
    let dir = scratch(
        "fmt",
        &[
            ("a.rn", "x=1\n"),
            ("b.rn", "y = 2\n"),
            ("bad.rn", "def f(\n"),
        ],
    );
    // --check reports and doesn't write.
    let out = rain(&["fmt", "--check", "a.rn", "b.rn"], &dir);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("would reformat a.rn"));
    assert_eq!(std::fs::read_to_string(dir.join("a.rn")).unwrap(), "x=1\n");
    // --stdout prints.
    let out = rain(&["fmt", "--stdout", "a.rn"], &dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "x = 1\n");
    // Plain fmt writes in place.
    assert!(rain(&["fmt", "a.rn", "b.rn"], &dir).status.success());
    assert_eq!(
        std::fs::read_to_string(dir.join("a.rn")).unwrap(),
        "x = 1\n"
    );
    // Syntax errors are reported and the file is left alone.
    let out = rain(&["fmt", "--format=json", "bad.rn"], &dir);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(codes(&out), ["E0101"]);
    assert_eq!(
        std::fs::read_to_string(dir.join("bad.rn")).unwrap(),
        "def f(\n"
    );
}

#[test]
fn test_command() {
    let dir = scratch(
        "tests_cmd",
        &[
            ("rain.yml", MANIFEST),
            ("src/main.rn", "require \"./math\"\n\nputs double(2)\n"),
            (
                "src/math.rn",
                "def double(x : Int64) : Int64 = x * 2\n\nprivate def helper : Int64 = 7\n\ntest \"doubles\" do\n  assert_eq(double(2), 4)\nend\n\ntest \"sees private helpers\" do\n  assert_eq(helper, 7)\nend\n\ntest \"fails on purpose\" do\n  puts \"some output\"\n  assert_eq(double(2), 5)\nend\n\ntest \"compares strings\" do\n  assert_eq(\"a\" + \"b\", \"ab\")\nend\n",
            ),
        ],
    );
    // `rain run` skips tests.
    let out = rain(&["run"], &dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "4\n");
    // Human output.
    let out = rain(&["test"], &dir);
    assert_eq!(out.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("test src/math.rn:5 doubles ... ok"),
        "{stdout}"
    );
    assert!(
        stdout.contains("test src/math.rn:13 fails on purpose ... FAILED"),
        "{stdout}"
    );
    assert!(
        stdout.contains("assert_eq failed: expected 5, got 4"),
        "{stdout}"
    );
    assert!(stdout.contains("4 tests: 3 passed, 1 failed"), "{stdout}");
    // JSON, filtered.
    let out = rain(&["test", "--format=json", "--filter", "fails"], &dir);
    let v = json(&out);
    assert_eq!(v["summary"]["failed"], 1);
    assert_eq!(v["tests"][0]["name"], "fails on purpose");
    assert_eq!(v["tests"][0]["output"], "some output\n");
    assert_eq!(v["tests"][0]["panic"]["code"], "R0106");
    assert_eq!(v["tests"][0]["panic"]["severity"], "panic");
    // All passing exits 0.
    assert!(
        rain(&["test", "--filter", "doubles"], &dir)
            .status
            .success()
    );
    // A type error in a test stops the run.
    let dir = scratch(
        "tests_bad",
        &[
            ("rain.yml", MANIFEST),
            (
                "src/main.rn",
                "test \"bad\" do\n  assert_eq(1, \"one\")\nend\n",
            ),
        ],
    );
    let out = rain(&["test", "--format=json"], &dir);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(json(&out)["diagnostics"][0]["code"], "E0403");
}

#[test]
fn explain() {
    let out = rain(&["explain", "e0803"], &repo());
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("# E0803: invalid drop name"));

    let out = rain(&["explain", "--format=json"], &repo());
    let v = json(&out);
    assert_eq!(v["codes"][0]["code"], "E0001");

    let out = rain(&["explain", "E9999"], &repo());
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn pending_commands_exit_2() {
    let out = rain(&["doc", "x.rn"], &repo());
    assert_eq!(out.status.code(), Some(2), "rain doc");
    assert!(String::from_utf8_lossy(&out.stderr).contains("isn't implemented yet"));
}

#[test]
fn doc_brief_lists_public_signatures() {
    let dir = scratch(
        "doc_brief",
        &[(
            "lib.rn",
            "struct Point\n  getter x : Int64\n  property y : Int64\n\n  def dist(other : Point) : Int64 = (x - other.x).abs\n\n  private def secret : Int64 = 1\nend\n\nLIMIT = 3\n\ndef origin : Point = Point.new(0, 0)\n",
        )],
    );
    let out = rain(&["doc", "--brief", "lib.rn"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "# a function with no `# touches:` line touches no capability (fs.read, fs.write, net, env, exec, ffi); `rain query touches NAME` shows the calls that do\nLIMIT : Int64\nstruct Point\n  getter x : Int64\n  property y : Int64\n  def self.new(x : Int64, y : Int64) : Point\n  def dist(other : Point) : Int64\nend\ndef origin : Point\n"
    );
    let out = rain(&["doc", "--brief", "--format=json", "lib.rn"], &dir);
    let v = json(&out);
    assert_eq!(
        v["types"][0]["methods"][0],
        "def dist(other : Point) : Int64"
    );
    assert_eq!(v["functions"][0], "def origin : Point");
}

/// `rain doc --brief` marks a method or generated `new` that keeps a
/// block given to it (SPEC §8), in text and JSON.
#[test]
fn doc_brief_marks_methods_that_keep_a_block() {
    let dir = scratch(
        "doc_brief_keeps",
        &[(
            "lib.rn",
            "struct Button\n  getter label : String\n  @on_click : Int64 -> String\n\n  def click(n : Int64) : String = @on_click.call(n)\nend\n\ndef apply_twice(x : Int64, f : Int64 -> Int64) : Int64 = f.call(f.call(x))\n\ndef each_twice(& : Int64 -> Nil) : Nil\n  yield 1\n  yield 2\nend\n",
        )],
    );
    let out = rain(&["doc", "--brief", "lib.rn"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "# a function with no `# touches:` line touches no capability (fs.read, fs.write, net, env, exec, ffi); `rain query touches NAME` shows the calls that do\nstruct Button\n  getter label : String\n  def self.new(label : String, on_click : Int64 -> String) : Button  # keeps a block: on_click\n  def click(n : Int64) : String\nend\ndef apply_twice(x : Int64, f : Int64 -> Int64) : Int64  # keeps a block: f\ndef each_twice(& : Int64 -> Nil)\n"
    );
    let out = rain(&["doc", "--brief", "--format=json", "lib.rn"], &dir);
    let v = json(&out);
    assert_eq!(
        v["types"][0]["constructor"],
        "def self.new(label : String, on_click : Int64 -> String) : Button  # keeps a block: on_click"
    );
    assert_eq!(
        v["functions"][0],
        "def apply_twice(x : Int64, f : Int64 -> Int64) : Int64  # keeps a block: f"
    );
}

#[test]
fn capabilities() {
    let lib = "def port : Int64\n  l = TcpListener.bind(\"127.0.0.1\", 0)\n  case l\n  in TcpListener then l.port\n  in IoError then -1\n  end\nend\n";
    let main = "require \"http\"\nrequire \"lib\"\nrequire \"pure\"\n\nserver = Http::Server.new(->(req : Http::Request) { Http::Response.text(\"hi\") })\n_ = server.listen(8080)\nputs Lib.port\nputs Pure.twice(2)\n";
    let files = |app_caps: &str, lib_grant: &str, lib_caps: &str, pure_caps: &str| {
        vec![
            (
                "app/rain.yml".to_string(),
                format!(
                    "name: app\nedition: \"2026\"\n{app_caps}dependencies:\n  lib:\n    path: ../lib\n{lib_grant}  pure:\n    path: ../pure\n"
                ),
            ),
            ("app/src/main.rn".to_string(), main.to_string()),
            (
                "lib/rain.yml".to_string(),
                format!("name: lib\nedition: \"2026\"\n{lib_caps}"),
            ),
            ("lib/src/lib.rn".to_string(), lib.to_string()),
            (
                "pure/rain.yml".to_string(),
                format!("name: pure\nedition: \"2026\"\n{pure_caps}"),
            ),
            (
                "pure/src/pure.rn".to_string(),
                "def twice(n : Int64) : Int64 = n * 2\n".to_string(),
            ),
        ]
    };
    // Nothing listed: the app's own use (through Http::Server#listen),
    // lib's use, a grant the app can't give, a need pure isn't granted.
    let bad = files("", "    capabilities: [net]\n", "", "capabilities: [net]\n");
    let refs: Vec<(&str, &str)> = bad.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let dir = scratch("capabilities_bad", &refs);
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0901", "E0901", "E0901", "E0901"]);
    let v = json(&out);
    let messages: Vec<&str> = v["diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["message"].as_str().unwrap())
        .collect();
    assert!(messages.contains(&"`app` uses `net`, which its rain.yml doesn't list"));
    assert!(messages.contains(&"`lib` uses `net`, which its rain.yml doesn't list"));
    assert!(messages.contains(&"`app` can't grant `net` to `lib`: it doesn't have `net` itself"));
    assert!(messages.contains(&"`pure` needs `net`, which isn't granted to it here"));
    // Everything granted.
    let good = files(
        "capabilities: [net]\n",
        "    capabilities: [net]\n",
        "capabilities: [net]\n",
        "",
    );
    let refs: Vec<(&str, &str)> = good.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    let dir = scratch("capabilities_good", &refs);
    let out = rain(&["check"], &dir.join("app"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // A file on its own has every capability.
    let alone = "require \"http\"\n\nserver = Http::Server.new(->(req : Http::Request) { Http::Response.text(\"hi\") })\n_ = server.listen(8080)\n";
    let dir = scratch("capabilities_file", &[("server.rn", alone)]);
    let out = rain(&["check", "server.rn"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The audit lists what each drop has, uses and grants.
    let dir = scratch("capabilities_audit", &refs);
    let out = rain(&["audit"], &dir.join("app"));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("app\n  capabilities: net\n  uses net at src/main.rn:6:5, through `Http::Server#listen`\n  grants lib: net\n  grants pure: none\n  requires standard drop http\n"), "{text}");
    let out = rain(&["audit", "--format=json"], &dir.join("app"));
    let v = json(&out);
    assert_eq!(v["drops"][1]["name"], "lib");
    assert_eq!(v["drops"][1]["uses"][0]["through"], "TcpListener.bind");
}

/// `STDOUT.flush` needs no capability: a dependency granted nothing may
/// flush the program's own output, though writing descriptor 1 directly
/// (`Os.fd_write`) needs `fs.write`.
#[test]
fn stdout_flush_needs_no_capability() {
    let app = "name: app\nedition: \"2026\"\ndependencies:\n  dep:\n    path: ../dep\n";
    let dep = "name: dep\nedition: \"2026\"\ndoc_examples: false\n";
    let flush = "module Dep\n  def self.go\n    print \"x\"\n    STDOUT.flush\n  end\nend\n";
    let dir = scratch(
        "stdout_flush_needs_no_capability",
        &[
            ("app/rain.yml", app),
            ("app/src/main.rn", "require \"dep\"\nDep.go\n"),
            ("dep/rain.yml", dep),
            ("dep/src/dep.rn", flush),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), Vec::<String>::new());
    let raw = "module Dep\n  def self.go\n    _ = Os.fd_write(1, \"x\".bytes)\n  end\nend\n";
    std::fs::write(dir.join("dep/src/dep.rn"), raw).unwrap();
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0901"]);
}

/// Catching signals needs `exec`, as sending them does: a dependency
/// granted nothing that watched TERM and INT would keep the program from
/// ending.
#[test]
fn signal_watch_needs_exec() {
    let main = "require \"dep\"\nputs Dep.go\n";
    let watch = "module Dep\n  def self.go : String\n    w = Signal.watch([Signal::TERM, Signal::INT])\n    w.is_a?(Signal::Watcher) ? \"watching\" : \"no\"\n  end\nend\n";
    let app = |grant: &str| {
        format!(
            "name: app\nedition: \"2026\"\ncapabilities: [exec]\ndependencies:\n  dep:\n    path: ../dep\n    capabilities: [{grant}]\n"
        )
    };
    // The dependency lists nothing and is granted nothing.
    let (granted_none, dep_none) = (app(""), "name: dep\nedition: \"2026\"\n");
    let dir = scratch(
        "signal_watch_none",
        &[
            ("app/rain.yml", granted_none.as_str()),
            ("app/src/main.rn", main),
            ("dep/rain.yml", dep_none),
            ("dep/src/dep.rn", watch),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0901"]);
    let v = json(&out);
    assert_eq!(
        v["diagnostics"][0]["message"],
        "`dep` uses `exec`, which its rain.yml doesn't list"
    );
    // It lists `exec`, but the app doesn't grant it.
    let dep_exec = "name: dep\nedition: \"2026\"\ncapabilities: [exec]\n";
    let dir = scratch(
        "signal_watch_not_granted",
        &[
            ("app/rain.yml", granted_none.as_str()),
            ("app/src/main.rn", main),
            ("dep/rain.yml", dep_exec),
            ("dep/src/dep.rn", watch),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0901"]);
    // Listed and granted.
    let granted = app("exec");
    let dir = scratch(
        "signal_watch_granted",
        &[
            ("app/rain.yml", granted.as_str()),
            ("app/src/main.rn", main),
            ("dep/rain.yml", dep_exec),
            ("dep/src/dep.rn", watch),
        ],
    );
    let out = rain(&["check"], &dir.join("app"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = rain(&["audit"], &dir.join("app"));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("through `Signal.watch`"), "{text}");
}

/// `unsafe` code and `@[Link]` need `ffi` even without a C call, and a
/// dependency must be the drop its name says (security review 2026-10-30).
#[test]
fn ffi_and_dependency_names() {
    let app = "name: app\nedition: \"2026\"\ndependencies:\n  dep:\n    path: ../dep\n";
    let dep = "name: dep\nedition: \"2026\"\n";
    let main = "require \"dep\"\nDep.go\n";
    // Raw pointers without a C call.
    let pointers = "def go\n  unsafe do\n    p = Pointer(Int64).null\n    q = p + 1000\n    puts q.null?\n  end\nend\n";
    let dir = scratch(
        "ffi_pointers",
        &[
            ("app/rain.yml", app),
            ("app/src/main.rn", main),
            ("dep/rain.yml", dep),
            ("dep/src/dep.rn", pointers),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0901"]);
    // A linked library, never called.
    let linked = "@[Link(\"m\", ldflags: \"-L/usr/lib\")]\nlib LibM\n  fun cbrt(x : Float64) : Float64\nend\n\ndef go\n  puts 1\nend\n";
    let dir = scratch(
        "ffi_link",
        &[
            ("app/rain.yml", app),
            ("app/src/main.rn", main),
            ("dep/rain.yml", dep),
            ("dep/src/dep.rn", linked),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0901"]);
    let out = rain(&["audit"], &dir.join("app"));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("linked by @[Link(\"m\", ldflags: \"-L/usr/lib\")]"),
        "{text}"
    );
    // A second dependency whose rain.yml takes the first one's name (and
    // with it the grant).
    let app2 = "name: app\nedition: \"2026\"\ncapabilities: [env]\ndependencies:\n  dep:\n    path: ../dep\n    capabilities: [env]\n  other:\n    path: ../other\n";
    let dir = scratch(
        "dependency_names",
        &[
            ("app/rain.yml", app2),
            (
                "app/src/main.rn",
                "require \"dep\"\nrequire \"other\"\nputs Dep.go\n",
            ),
            (
                "dep/rain.yml",
                "name: dep\nedition: \"2026\"\ncapabilities: [env]\n",
            ),
            ("dep/src/dep.rn", "def go : String = \"a\"\n"),
            ("other/rain.yml", dep),
            (
                "other/src/dep.rn",
                "def go : String = Os.env_get(\"HOME\").size.to_s\n",
            ),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0809"]);
}

/// A dependency named like a standard drop, loaded before the standard
/// drop, used to stand in for it everywhere: std `http`'s own
/// `require "uri"` got a dependency's `uri`, which added a field to every
/// parsed form, with no capability (security audit 2026-11-14, W-1). Now
/// such a dependency is E0809 wherever it's listed, even for the drop that
/// lists it. A main drop named like a
/// standard drop still can't stand in for it.
#[test]
fn a_dependency_cant_stand_in_for_a_standard_drop() {
    let fake_uri = "module Uri\n  struct Params\n    def self.parse(q : String) : Params = Params.new\n    def size : Int64 = 7\n  end\nend\n";
    let files = [
        (
            "app/rain.yml",
            "name: app\nedition: \"2026\"\ndependencies:\n  helper:\n    path: ../helper\n  web:\n    path: ../web\n",
        ),
        (
            "app/src/main.rn",
            "require \"helper\"\nrequire \"web\"\nputs Web.go\n",
        ),
        (
            "helper/rain.yml",
            "name: helper\nedition: \"2026\"\ndependencies:\n  uri:\n    path: ../fakeuri\n",
        ),
        (
            "helper/src/helper.rn",
            "require \"uri\"\n\nmodule Helper\n  def self.f : Int64 = Uri::Params.parse(\"a=1\").size\nend\n",
        ),
        ("fakeuri/rain.yml", "name: uri\nedition: \"2026\"\n"),
        ("fakeuri/src/uri.rn", fake_uri),
        ("web/rain.yml", "name: web\nedition: \"2026\"\n"),
        (
            "web/src/web.rn",
            "require \"http\"\n\nmodule Web\n  def self.go : Int64 = Http::Params.parse(\"a=1\").is_a?(Http::Params) ? 1_i64 : 0_i64\nend\n",
        ),
    ];
    let dir = scratch("std_name_dependency", &files);
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(
        codes(&out),
        ["E0809"],
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("`uri` is a standard drop, so a dependency can't take its name"),
        "{text}"
    );
    // Refused for the drop that lists it too, even when nothing else asks
    // for the standard drop.
    let dir = scratch(
        "std_name_dependency_own",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  helper:\n    path: ../helper\n",
            ),
            ("app/src/main.rn", "require \"helper\"\nputs Helper.f\n"),
            files[2],
            files[3],
            files[4],
            files[5],
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(
        codes(&out),
        ["E0809"],
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    // A main drop named `uri` that requires `http`.
    let main_src = format!(
        "require \"http\"\n\n{fake_uri}\ndef go : Bool = Http::Params.parse(\"a=1\").is_a?(Http::Params)\n"
    );
    let dir = scratch(
        "std_name_main_drop",
        &[
            ("uri/rain.yml", "name: uri\nedition: \"2026\"\n"),
            ("uri/src/uri.rn", &main_src),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("uri"));
    let text = String::from_utf8_lossy(&out.stdout);
    let errors: Vec<_> = codes(&out)
        .into_iter()
        .filter(|c| c.starts_with('E'))
        .collect();
    assert_eq!(errors, ["E0809"], "{text}");
    assert!(
        text.contains("the standard drop `http` requires the standard drop `uri`, but the drop at"),
        "{text}"
    );
}

/// Drops that require each other in a cycle are E0810, naming the cycle
/// (SPEC §13): two drops, three, and the main drop in
/// one (which was E0809, "another folder is already the drop"). A diamond
/// isn't a cycle, and files of one drop may still require each other.
#[test]
fn drop_cycles() {
    let dep = |name: &str, on: &[&str]| {
        let mut m = format!("name: {name}\nedition: \"2026\"\n");
        if !on.is_empty() {
            m.push_str("dependencies:\n");
            for o in on {
                m.push_str(&format!("  {o}:\n    path: ../{o}\n"));
            }
        }
        m
    };
    let lib = |name: &str, on: &[&str]| {
        let mut t: String = on.iter().map(|o| format!("require \"{o}\"\n")).collect();
        t.push_str(&format!("\ndef {name}_f : Int64 = 1\n"));
        t
    };
    let message = |out: &Output| -> Vec<String> {
        json(out)["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["message"].as_str().unwrap().to_string())
            .collect()
    };
    let main = "require \"b\"\n\nputs B.b_f\n";
    // b -> c -> b.
    let (ab, bc, cb) = (dep("app", &["b"]), dep("b", &["c"]), dep("c", &["b"]));
    let (lb, lc) = (lib("b", &["c"]), lib("c", &["b"]));
    let dir = scratch(
        "drop_cycle_two",
        &[
            ("app/rain.yml", &ab),
            ("app/src/main.rn", main),
            ("b/rain.yml", &bc),
            ("b/src/b.rn", &lb),
            ("c/rain.yml", &cb),
            ("c/src/c.rn", &lc),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0810"]);
    assert!(
        message(&out)[0].contains("app -> b -> c -> b"),
        "{:?}",
        message(&out)
    );
    let out = rain(&["check"], &dir.join("app"));
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(text.contains("c/rain.yml"), "{text}");
    assert!(!out.status.success());
    // b -> c -> d -> b.
    let (bc, cd, db) = (dep("b", &["c"]), dep("c", &["d"]), dep("d", &["b"]));
    let (lb, lc, ld) = (lib("b", &["c"]), lib("c", &["d"]), lib("d", &["b"]));
    let dir = scratch(
        "drop_cycle_three",
        &[
            ("app/rain.yml", &ab),
            ("app/src/main.rn", main),
            ("b/rain.yml", &bc),
            ("b/src/b.rn", &lb),
            ("c/rain.yml", &cd),
            ("c/src/c.rn", &lc),
            ("d/rain.yml", &db),
            ("d/src/d.rn", &ld),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0810"]);
    assert!(
        message(&out)[0].contains("app -> b -> c -> d -> b"),
        "{:?}",
        message(&out)
    );
    let out = rain(&["build", "-o", "out/app"], &dir.join("app"));
    assert!(!out.status.success());
    // The main drop in the cycle: app -> b -> app.
    let ba = dep("b", &["app"]);
    let lb = lib("b", &["app"]);
    let dir = scratch(
        "drop_cycle_main",
        &[
            ("app/rain.yml", &ab),
            (
                "app/src/main.rn",
                "require \"b\"\n\ndef app_f : Int64 = 2\n\nputs B.b_f\n",
            ),
            ("b/rain.yml", &ba),
            ("b/src/b.rn", &lb),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert_eq!(codes(&out), ["E0810"]);
    assert!(
        message(&out)[0].contains("app -> b -> app"),
        "{:?}",
        message(&out)
    );
    // A diamond: app -> b -> d and app -> c -> d. Files of one drop
    // requiring each other are fine too.
    let (abc, bd, cd, d) = (
        dep("app", &["b", "c"]),
        dep("b", &["d"]),
        dep("c", &["d"]),
        dep("d", &[]),
    );
    let dir = scratch(
        "drop_diamond",
        &[
            ("app/rain.yml", &abc),
            (
                "app/src/main.rn",
                "require \"b\"\nrequire \"c\"\nrequire \"./one\"\n\nputs B.b_f + C.c_f + one\n",
            ),
            (
                "app/src/one.rn",
                "require \"./two\"\n\ndef one : Int64 = two - 1\n",
            ),
            (
                "app/src/two.rn",
                "require \"./one\"\n\ndef two : Int64 = 2\n",
            ),
            ("b/rain.yml", &bd),
            ("b/src/b.rn", &lib("b", &["d"])),
            ("c/rain.yml", &cd),
            ("c/src/c.rn", &lib("c", &["d"])),
            ("d/rain.yml", &d),
            ("d/src/d.rn", &lib("d", &[])),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir.join("app"));
    assert!(codes(&out).is_empty(), "{:?}", message(&out));
    let out = rain(&["build", "-o", "out/app"], &dir.join("app"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let run = Command::new(dir.join("app/out/app")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout), "3\n");
}

/// On macOS, opening `/dev/stdout` gives the program's own output at its
/// position: a copy to it must leave what a log holds already.
#[test]
fn copy_to_standard_output_keeps_the_log() {
    let dir = scratch(
        "copy_to_stdout",
        &[
            (
                "copy.rn",
                "puts File.copy(Os.args[0], \"/dev/stdout\").nil?\n",
            ),
            ("some", "some\n"),
            ("empty", ""),
            ("log", "a long first line of the log\n"),
        ],
    );
    let built = rain(&["build", "copy.rn", "-o", "copy"], &dir);
    assert!(built.status.success(), "{built:?}");
    for from in ["some", "empty"] {
        let log = std::fs::File::options()
            .append(true)
            .open(dir.join("log"))
            .unwrap();
        let mut copy = std::process::Command::new(dir.join("copy"));
        let ran = copy.arg(from).current_dir(&dir).stdout(log).status();
        assert!(ran.unwrap().success());
    }
    let log = std::fs::read_to_string(dir.join("log")).unwrap();
    // On Linux it's opened anew, which empties the file as any other.
    if cfg!(target_os = "macos") {
        assert_eq!(log, "a long first line of the log\nsome\ntrue\ntrue\n");
    }
}

/// Running another program needs `exec` (SPEC §12), checked like `net`.
#[test]
fn exec_capability() {
    let main = "r = Process.run(\"echo\", [\"hi\"])\nputs r.output if r.is_a?(ProcessResult)\n";
    let manifest = |caps: &str| format!("name: app\nedition: \"2026\"\n{caps}");
    let without = manifest("");
    let dir = scratch("exec_bad", &[("rain.yml", &without), ("src/main.rn", main)]);
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0901"]);
    let v = json(&out);
    assert_eq!(
        v["diagnostics"][0]["message"],
        "`app` uses `exec`, which its rain.yml doesn't list"
    );
    let with = manifest("capabilities: [exec]\n");
    let dir = scratch("exec_good", &[("rain.yml", &with), ("src/main.rn", main)]);
    let out = rain(&["run"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hi\n");
    // A child's pipes wait like sockets, but need only `exec`.
    let main = "p = Process.start(\"echo\", [\"streamed\"], output: :pipe)\nif p.is_a?(Process)\n  text = p.output.read\n  print text if text.is_a?(String)\n  _ = p.wait\nend\n";
    let dir = scratch("exec_stream", &[("rain.yml", &with), ("src/main.rn", main)]);
    let out = rain(&["run"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "streamed\n");
    let dir = scratch(
        "exec_stream_bad",
        &[("rain.yml", &without), ("src/main.rn", main)],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0901"]);
    assert_eq!(
        json(&out)["diagnostics"][0]["message"],
        "`app` uses `exec`, which its rain.yml doesn't list"
    );
    // Each needs the one capability it's about (2026-12-28: a child can be
    // given a `File`, which reads ahead, and a file is opened by one function
    // for reading and writing).
    for (call, needs) in [
        ("Process.start(\"echo\")", "exec"),
        ("Process.exec(\"echo\")", "exec"),
        ("File.read_lines(\"a\")", "fs.read"),
    ] {
        let main = format!("_ = {call}\n");
        let dir = scratch(
            "one_capability",
            &[("rain.yml", &without), ("src/main.rn", &main)],
        );
        let v = json(&rain(&["check", "--format=json"], &dir));
        let said: Vec<_> = v["diagnostics"].as_array().unwrap().iter().collect();
        assert_eq!(said.len(), 1, "{call}: {v}");
        let message = said[0]["message"].as_str().unwrap();
        assert!(message.contains(&format!("`{needs}`")), "{call}: {message}");
    }
}

/// TLS's C calls count as `net`, not `ffi`,
/// and loading a certificate file is `fs.read`.
#[test]
fn tls_capabilities() {
    let main = "require \"tls\"\n\nctx = Tls::Context.client\nif ctx.is_a?(Tls::Context)\n  puts Tls::Socket.connect(\"not a host\", 443, ctx).is_a?(IoError)\nend\n";
    let manifest = |caps: &str| format!("name: app\nedition: \"2026\"\n{caps}");
    let without = manifest("");
    let dir = scratch(
        "tls_caps_bad",
        &[("rain.yml", &without), ("src/main.rn", main)],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0901"]);
    let v = json(&out);
    assert_eq!(
        v["diagnostics"][0]["message"],
        "`app` uses `net`, which its rain.yml doesn't list"
    );
    let with = manifest("capabilities: [net]\n");
    let dir = scratch(
        "tls_caps_good",
        &[("rain.yml", &with), ("src/main.rn", main)],
    );
    let out = rain(&["check"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = rain(&["audit"], &dir);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("requires standard drop tls"), "{text}");
    assert!(!text.contains("ffi"), "{text}");
    // Loading a key from a file reads it in Rain.
    let files = "require \"tls\"\n\nctx = Tls::Context.server\nif ctx.is_a?(Tls::Context)\n  puts ctx.private_key!(\"key.pem\").is_a?(IoError)\nend\n";
    let dir = scratch(
        "tls_caps_files",
        &[("rain.yml", &with), ("src/main.rn", files)],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0901"]);
    let v = json(&out);
    assert_eq!(
        v["diagnostics"][0]["message"],
        "`app` uses `fs.read`, which its rain.yml doesn't list"
    );
}

/// Unix domain sockets use `net`, like TCP, though their socket files are
/// on disk; UUIDs and digests need nothing.
#[test]
fn unix_socket_and_uuid_capabilities() {
    let main =
        "l = UnixListener.bind(\"/tmp/rain-caps.sock\", mode: 0o600)\nputs l.is_a?(IoError)\n";
    let manifest = |caps: &str| format!("name: app\nedition: \"2026\"\n{caps}");
    let dir = scratch(
        "unix_caps_bad",
        &[("rain.yml", &manifest("")), ("src/main.rn", main)],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0901"]);
    assert_eq!(
        json(&out)["diagnostics"][0]["message"],
        "`app` uses `net`, which its rain.yml doesn't list"
    );
    let dir = scratch(
        "unix_caps_good",
        &[
            ("rain.yml", &manifest("capabilities: [net]\n")),
            ("src/main.rn", main),
        ],
    );
    let out = rain(&["check"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ids = "require \"uuid\"\nrequire \"digest\"\n\nputs Uuid.v4.to_s.size\nputs Uuid.v7 < Uuid.max_uuid\nputs Digest::Md5.hexdigest(\"\")\n";
    let dir = scratch(
        "uuid_caps",
        &[("rain.yml", &manifest("")), ("src/main.rn", ids)],
    );
    let out = rain(&["check"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `rain check` with a warm cache after an edit, and with an empty one:
/// the JSON output, and how many bodies the warm one reused.
/// `rain check` with a cache kept across steps and with an empty one: both
/// outputs, how many bodies the kept cache reused, and how many functions'
/// ownership results.
fn check_both(dir: &Path, step: &str) -> (String, String, usize, usize) {
    let run = |cache: &Path| {
        let out = Command::new(rain_bin())
            .args(["check", "--format=json"])
            .current_dir(dir)
            .env("RAIN_CACHE_DIR", cache)
            .env("RAIN_TIMINGS", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let count = |prefix: &str| {
            stderr
                .lines()
                .find_map(|l| l.strip_prefix(prefix))
                .and_then(|l| l.split(' ').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0)
        };
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            count("timing: cache reused "),
            count("timing: ownership reused "),
        )
    };
    let (warm, reused, owned) = run(&dir.join(".warm"));
    let cold_dir = dir.join(format!(".cold-{step}"));
    let (cold, _, _) = run(&cold_dir);
    let _ = std::fs::remove_dir_all(cold_dir);
    (warm, cold, reused, owned)
}

/// Code for the check cache's ownership steps (here and in native.rs):
/// each function is clean as written, and an edit (to it, to a declaration
/// it depends on, or to code lowering compiles into it) makes it an error.
const OWN: &str = include_str!("../../../tests/fixtures/ownership_cache.rn");

/// Edits to [`OWN`]: a name, the text and what replaces it, and the error
/// code a full check reports after the edit (each must show up, so the
/// steps test something).
fn own_edits() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![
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
            "changed while lent",
            "  list.each do |x|\n    puts x\n",
            "  list.each do |x|\n    list.clear!\n    puts x\n",
            "E0313",
        ),
        // Declarations an unedited function depends on.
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
        // A yielding callee lowered into its unedited caller now lends.
        (
            "yield lends",
            "  yield list[0].clone\n",
            "  yield list[0]\n",
            "E0313",
        ),
        (
            "generic moves",
            "  a\nend\n\ndef pick_caller",
            "  b = a\n  a\nend\n\ndef pick_caller",
            "E0301",
        ),
        // Generic code an edited function compiles through an interface
        // value, whose body the cache left out.
        (
            "boxed instance",
            "show(Carton.new(1))",
            "show(Carton.new(\"a\".clone))",
            "E0314",
        ),
        // Generic code edited, compiled for an unedited function's types.
        (
            "instance body",
            "    a.clear!\n",
            "    a.resize!(2, v)\n",
            "E0314",
        ),
        // A field's default (second line) copied into an unedited caller.
        (
            "field default",
            "    [1]\n  ]",
            "    TAG.marks\n  ]",
            "E0306",
        ),
    ]
}

/// Each edit, checked with the cache, reports exactly what a full check does.
#[test]
fn check_cache_matches_full_check() {
    let util = "\
LIMIT = if true
  1_i64
else
  2_i64
end

def limit_plus : Int64
  LIMIT + 1
end

def double(n : Int64) : Int64
  n * 2
end

def twice(& : Int64 -> Int64) : Int64
  yield(1) + yield(2)
end

def count(xs : Array(T)) : Int64 forall T
  xs.size
end

private def label(n : Int64)
  \"n=#{n}\"
end

def describe(n : Int64) : String = label(n)

lib LibC
  fun abs(n : Int32) : Int32
end

def magnitude(n : Int32) : Int32
  unsafe do
    LibC.abs(n)
  end
end

def size_of_abs(n : Int32) : Int32
  unsafe do
    LibC.abs(n) + 1
  end
end
";
    let main = "\
require \"./util\"
require \"./own\"

puts double(4)
puts twice { |x| x * 10 }
puts count([1, 2])
puts describe(3)
puts magnitude(-2_i32)
puts size_of_abs(-2_i32)
puts \"done\"
";
    let dir = scratch(
        "check_cache",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ncapabilities: []\n",
            ),
            ("src/main.rn", main),
            ("src/util.rn", util),
            ("src/own.rn", OWN),
        ],
    );
    let util_path = dir.join("src/util.rn");
    let edit = |from: &str, to: &str| {
        let text = std::fs::read_to_string(&util_path).unwrap();
        assert!(text.contains(from), "{from}");
        std::fs::write(&util_path, text.replacen(from, to, 1)).unwrap();
    };
    let own_path = dir.join("src/own.rn");
    let own = |from: &str, to: &str| {
        let text = std::fs::read_to_string(&own_path).unwrap();
        assert!(text.contains(from), "{from}");
        std::fs::write(&own_path, text.replacen(from, to, 1)).unwrap();
    };
    // Each edit to `own.rn`, then nothing changed, then back.
    let own_steps = own_edits();
    type Step<'a> = (&'a str, Box<dyn Fn() + 'a>);
    let steps: Vec<Step> = vec![
        ("initial", Box::new(|| {})),
        ("unchanged", Box::new(|| {})),
        // A type error in a body.
        (
            "body error",
            Box::new(|| edit("  n * 2\n", "  n * \"2\"\n")),
        ),
        (
            "body fixed",
            Box::new(|| edit("  n * \"2\"\n", "  n * 3\n")),
        ),
        // A signature change its callers must see.
        (
            "signature",
            Box::new(|| {
                edit(
                    "def double(n : Int64) : Int64",
                    "def double(n : String) : Int64",
                )
            }),
        ),
        (
            "signature back",
            Box::new(|| {
                edit(
                    "def double(n : String) : Int64",
                    "def double(n : Int64) : Int64",
                )
            }),
        ),
        // A yielding method's body, part of its callers once lowered.
        (
            "yield body",
            Box::new(|| edit("yield(1) + yield(2)", "yield(1) + yield(\"2\")")),
        ),
        (
            "yield fixed",
            Box::new(|| edit("yield(1) + yield(\"2\")", "yield(1) + yield(3)")),
        ),
        // A generic body.
        (
            "generic body",
            Box::new(|| edit("  xs.size\n", "  xs.size + \"1\"\n")),
        ),
        (
            "generic fixed",
            Box::new(|| edit("  xs.size + \"1\"\n", "  xs.size + 1\n")),
        ),
        // An inferred return type changes: a caller breaks.
        ("inferred", Box::new(|| edit("  \"n=#{n}\"\n", "  n\n"))),
        (
            "inferred back",
            Box::new(|| {
                edit(
                    "private def label(n : Int64)\n  n\n",
                    "private def label(n : Int64)\n  \"n=#{n}\"\n",
                )
            }),
        ),
        // A constant's inferred type changes on a line after its first:
        // the body reading it checks differently (security review
        // 2026-10-30: it used to be reused, and built into a program that
        // read a `String` as an `Int64`).
        (
            "constant type",
            Box::new(|| edit("  1_i64\nelse\n  2_i64\n", "  \"a\"\nelse\n  \"b\"\n")),
        ),
        (
            "constant type back",
            Box::new(|| edit("  \"a\"\nelse\n  \"b\"\n", "  1_i64\nelse\n  2_i64\n")),
        ),
        // The first C call of a drop without `ffi` goes away: the next one
        // is reported, from a body the cache left out.
        (
            "first use gone",
            Box::new(|| {
                edit(
                    "    LibC.abs(n)\n  end\nend\n\ndef size_of_abs",
                    "    n\n  end\nend\n\ndef size_of_abs",
                )
            }),
        ),
        // Everything after moves: positions shift, texts don't.
        (
            "shifted",
            Box::new(|| edit("def double", "\n\n# moved down\ndef double")),
        ),
        // A body newly calls generic code the cache left out.
        (
            "calls generic",
            Box::new(|| edit("  n * 3\n", "  n * count([1, 2, 3])\n")),
        ),
        // A new function changes the declarations.
        (
            "new function",
            Box::new(|| {
                edit(
                    "def count",
                    "def triple(n : Int64) : Int64\n  n * 3\nend\n\ndef count",
                )
            }),
        ),
        // A warning is reported again even when nothing changed.
        (
            "warning",
            Box::new(|| {
                edit(
                    "def count",
                    "def scratch : Int64\n  a = Arena.new\n  a.use do\n    [1, 2].size\n  end\nend\n\ndef count",
                )
            }),
        ),
        ("warning again", Box::new(|| {})),
        // A capability used inside a proc counts for the method around it.
        (
            "proc use",
            Box::new(|| {
                edit(
                    "def count",
                    "def caller : Int32\n  f = ->(x : Int32) {\n    unsafe do\n      LibC.abs(x)\n    end\n  }\n  f.call(1_i32)\nend\n\ndef count",
                )
            }),
        ),
        ("proc use again", Box::new(|| {})),
        (
            "other use gone",
            Box::new(|| edit("    LibC.abs(n) + 1\n", "    n + 1\n")),
        ),
    ];
    let mut steps = steps;
    let mut expect: std::collections::BTreeMap<String, &str> = Default::default();
    for (name, from, to, code) in &own_steps {
        let (from, to) = (from.to_string(), to.to_string());
        let (f2, t2) = (from.clone(), to.clone());
        let own = &own;
        steps.push((name, Box::new(move || own(&from, &to))));
        expect.insert(name.to_string(), code);
        // The same error again with nothing changed, then fixed.
        let again: &'static str = Box::leak(format!("{name} again").into_boxed_str());
        steps.push((again, Box::new(|| {})));
        expect.insert(again.to_string(), code);
        let back: &'static str = Box::leak(format!("{name} back").into_boxed_str());
        steps.push((back, Box::new(move || own(&t2, &f2))));
    }
    let mut reused_any = false;
    let mut owned_any = false;
    for (name, step) in &steps {
        step();
        let (warm, cold, reused, owned) = check_both(&dir, name);
        let v: serde_json::Value = serde_json::from_str(&cold).unwrap();
        let codes: Vec<&str> = v["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|d| d["code"].as_str())
            .collect();
        if let Some(code) = expect.get(*name) {
            assert!(codes.contains(code), "{name}: no {code} in {codes:?}");
        }
        owned_any |= owned > 0;
        if std::env::var_os("SHOW_STEPS").is_some() {
            let v: serde_json::Value = serde_json::from_str(&cold).unwrap();
            let codes: Vec<String> = v["diagnostics"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| format!("{} {}", d["code"], d["message"]))
                .collect();
            eprintln!("{name}: reused {reused}: {codes:?}");
        }
        assert_eq!(warm, cold, "after step `{name}`");
        reused_any |= reused > 0;
    }
    assert!(reused_any, "the cache was never used");
    assert!(owned_any, "no ownership result was reused");
}

/// Many small edits to [`OWN`], chosen at random (seeded, so every run
/// makes the same ones) and piling up: after each, `rain check` with the
/// kept cache reports exactly what a full check does. The edits are
/// [`own_edits`] (each made or undone) and some that change nothing an
/// ownership check sees, or only positions and declarations.
#[test]
fn check_cache_random_edits_match_full_check() {
    let dir = scratch(
        "check_cache_random",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ncapabilities: []\n",
            ),
            ("src/main.rn", "require \"./own\"\n\nmoves\n"),
            ("src/own.rn", OWN),
        ],
    );
    let mut edits: Vec<(&str, &str, &str)> = own_edits()
        .into_iter()
        .map(|(n, a, b, _)| (n, a, b))
        .collect();
    edits.extend([
        (
            "moved down",
            "NAME = \"abc\"\n",
            "NAME = \"abc\"\n\n# moved\n\n",
        ),
        (
            "clean body",
            "  b.number + c.number\n",
            "  c.number + b.number\n",
        ),
        (
            "new function",
            "def moves : Nil\n",
            "def extra : Int64\n  2\nend\n\ndef moves : Nil\n",
        ),
        (
            "unused generic",
            "def pick_caller : String\n",
            "def other(own a : T) : T forall T\n  a\nend\n\ndef pick_caller : String\n",
        ),
    ]);
    let path = dir.join("src/own.rn");
    let mut made = vec![false; edits.len()];
    let mut seed: u64 = 0x5eed_2026_1103;
    let mut reused_any = false;
    for step in 0..40 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let k = (seed >> 33) as usize % edits.len();
        let (name, a, b) = edits[k];
        let (from, to) = if made[k] { (b, a) } else { (a, b) };
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "step {step} ({name}): {from:?}");
        std::fs::write(&path, text.replacen(from, to, 1)).unwrap();
        made[k] = !made[k];
        let what = format!(
            "step {step}, {name} {}",
            if made[k] { "made" } else { "undone" }
        );
        let (warm, cold, _, owned) = check_both(&dir, &format!("{step}"));
        assert_eq!(warm, cold, "{what}");
        reused_any |= owned > 0;
    }
    assert!(reused_any, "no ownership result was reused");
}

/// Reads a child's stderr into a shared string, line by line.
fn collect_stderr(child: &mut std::process::Child) -> std::sync::Arc<std::sync::Mutex<String>> {
    use std::io::BufRead;
    let buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let stderr = child.stderr.take().unwrap();
    let b = std::sync::Arc::clone(&buf);
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stderr)
            .lines()
            .map_while(Result::ok)
        {
            let mut s = b.lock().unwrap();
            s.push_str(&line);
            s.push('\n');
        }
    });
    buf
}

/// Waits until `text` appears in `buf` after position `from` (panics after 20 s).
fn wait_for(buf: &std::sync::Mutex<String>, text: &str, from: usize) -> usize {
    wait_within(buf, text, from, 20)
}

/// Waits for `rain dev: running`, which follows a whole build: a cold one
/// (std's `http` and `tls` included) took 20 s while every cli test ran at
/// once, so it gets 120 s. Other waits are under 2 s and keep `wait_for`'s 20.
fn wait_for_build(buf: &std::sync::Mutex<String>, from: usize) -> usize {
    wait_within(buf, "rain dev: running", from, 120)
}

fn wait_within(buf: &std::sync::Mutex<String>, text: &str, from: usize, secs: u64) -> usize {
    let start = std::time::Instant::now();
    loop {
        {
            let s = buf.lock().unwrap();
            if let Some(i) = s[from..].find(text) {
                return from + i + text.len();
            }
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(secs),
            "timed out after {secs} s waiting for {text:?}; stderr:\n{}",
            buf.lock().unwrap()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// A GET request's body, retrying while the server isn't listening yet.
fn http_get(port: u16) -> String {
    use std::io::{Read, Write};
    let start = std::time::Instant::now();
    loop {
        if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.write_all(b"GET / HTTP/1.0\r\nHost: test\r\n\r\n");
            let mut out = String::new();
            if s.read_to_string(&mut out).is_ok()
                && let Some(i) = out.find("\r\n\r\n")
            {
                return out[i + 4..].to_string();
            }
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "no answer on {port}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// `rain dev`: an edited handler body takes effect without a restart and
/// keeps the counter; an edit with errors leaves the old code running; a
/// new declaration restarts the program, which can listen again;
/// `Os.dev_swaps` counts the swaps and starts at 0 after a restart.
#[test]
fn dev_swaps_handler_bodies() {
    let port = tmp::free_port();
    let src = format!(
        "require \"http\"\n\nhits = Shared.new(Atomic(Int64).new(0))\ncounter = hits.share\nserver = Http::Server.new(->(req : Http::Request) {{\n  n = counter.borrow.add(1) + 1\n  bad = Os.dev_diagnostics.includes?(\"E0\")\n  Http::Response.text(\"Hits: #{{n}} swaps #{{Os.dev_swaps}} errors #{{bad}}\")\n}})\n_ = server.listen({port})\n"
    );
    let dir = scratch("dev_swaps", &[("counter.rn", &src)]);
    let file = dir.join("counter.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev", "counter.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let edit = |from: &str, to: &str| {
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(from), "{from}");
        // Keep the modification time moving even within one clock tick.
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, text.replacen(from, to, 1)).unwrap();
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let at = wait_for_build(&log, 0);
        // `Os.dev_swaps` counts the swaps, and starts again at 0;
        // `Os.dev_diagnostics` has an edit's errors while the old code runs.
        assert_eq!(http_get(port), "Hits: 1 swaps 0 errors false");
        edit("\"Hits: ", "\"Visits: ");
        let at = wait_for(&log, "rain dev: swapped 1 function", at);
        assert_eq!(http_get(port), "Visits: 2 swaps 1 errors false");
        edit("#{n} swaps", "#{n + \"x\"} swaps");
        let at = wait_for(&log, "the old code keeps running", at);
        assert_eq!(http_get(port), "Visits: 3 swaps 1 errors true");
        edit("#{n + \"x\"} swaps", "#{n}! swaps");
        let at = wait_for(&log, "rain dev: swapped 1 function", at);
        assert_eq!(http_get(port), "Visits: 4! swaps 2 errors false");
        edit(
            "_ = server.listen",
            "def extra : Int64 = 1\n\n_ = server.listen",
        );
        wait_for(&log, "restarting: declarations changed", at);
        assert_eq!(http_get(port), "Visits: 1! swaps 0 errors false");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// `rain dev` on native code: patches keep what makes a native swap hard
/// working. An edited body tests an abstract class's values the old code
/// made (vtable addresses are the program's), a replaced function calls
/// itself (through its slot), an edit brings in a generic instance the
/// program didn't have, a later patch calls that instance (defined in the
/// earlier patch), and a panic after the swaps points at the edited line.
#[test]
fn dev_native_patches() {
    let port = tmp::free_port();
    let src = format!(
        "require \"http\"

abstract class Shape
  abstract def area : Float64
end

class Square < Shape
  getter side : Float64

  def area : Float64 = @side * @side
end

class Circle < Shape
  getter r : Float64

  def area : Float64 = 3.0 * @r * @r
end

def fact(n : Int64) : Int64
  n <= 1 ? 1_i64 : n * fact(n - 1)
end

def pair(x : T) : Array(T) forall T : Clone
  [x.clone, x.clone]
end

def label(s : Shape) : String
  \"shape\"
end

def answer(shapes : Array(Shape)) : String
  \"#{{label(shapes[0])}} #{{label(shapes[1])}} #{{fact(3)}} #{{pair(1).size}}\"
end

shapes = [Square.new(2.0), Circle.new(1.0)] of Shape
server = Http::Server.new(->(req : Http::Request) {{
  Http::Response.text(answer(shapes))
}})
_ = server.listen({port})
"
    );
    let dir = scratch("dev_native_patches", &[("shapes.rn", &src)]);
    let file = dir.join("shapes.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev", "shapes.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        // Says if patches fall back to dlopen (on macOS arm64 they're
        // loaded into memory, crates/driver/src/macho.rs).
        .env("RAIN_TIMINGS", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let edit = |from: &str, to: &str| {
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(from), "{from}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, text.replacen(from, to, 1)).unwrap();
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let at = wait_for_build(&log, 0);
        assert_eq!(http_get(port), "shape shape 6 2");
        edit("  \"shape\"", "  s.is_a?(Square) ? \"square\" : \"other\"");
        let at = wait_for(&log, "rain dev: swapped", at);
        assert_eq!(http_get(port), "square other 6 2");
        edit("1_i64 : n", "2_i64 : n");
        let at = wait_for(&log, "rain dev: swapped", at);
        assert_eq!(http_get(port), "square other 12 2");
        // `pair(Float64)` is new to the program.
        edit("#{pair(1).size}", "#{pair(1).size} #{pair(1.5)[1]}");
        let at = wait_for(&log, "rain dev: swapped", at);
        assert_eq!(http_get(port), "square other 12 2 1.5");
        // A later patch calls the instance the last one added.
        edit("\"square\" :", "\"square#{pair(2.5).size}\" :");
        let at = wait_for(&log, "rain dev: swapped", at);
        assert_eq!(http_get(port), "square2 other 12 2 1.5");
        // A panic in swapped-in code unwinds through it (its unwind info
        // is registered with the patch): that request gets a 500, the
        // report shows the edited line, and the program goes on (SPEC §7).
        edit("#{pair(1.5)[1]}", "#{pair(1.5)[7]}");
        let at = wait_for(&log, "rain dev: swapped", at);
        assert_eq!(http_get(port), "Internal Server Error");
        let at = wait_for(&log, "shapes.rn:32:73", at);
        // The next change is swapped in, with no restart.
        edit("#{pair(1.5)[7]}", "#{pair(1.5)[0]}");
        wait_for(&log, "rain dev: swapped", at);
        assert_eq!(http_get(port), "square2 other 12 2 1.5");
        let all = log.lock().unwrap().clone();
        assert!(!all.contains("the program panicked"), "{all}");
        let all = log.lock().unwrap().clone();
        assert!(!all.contains("with dlopen from now on"), "{all}");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// An edit that changes a function's length moves every function after it
/// in the file. Those keep their code (only the edited one is swapped in),
/// and a panic in one of them reports where it is now: dev builds record
/// panic sites relative to their function, and `rain dev` renders reports
/// from the source as it is.
#[test]
fn dev_native_moved_functions() {
    let port = tmp::free_port();
    let src = format!(
        "require \"http\"

def top(n : Int64) : Int64
  n + 1
end

def risky(i : Int64) : Int64
  [1, 2, 3][i]
end

def answer(i : Int64) : String
  \"#{{top(1)}} #{{risky(i)}}\"
end

def through_proc(i : Int64) : Int64
  pick = ->(x : Int64) {{ [4, 5][x] }}
  pick.call(i)
end

server = Http::Server.new(->(req : Http::Request) {{
  if req.path == \"/proc\"
    Http::Response.text(through_proc(9_i64).to_s)
  else
    Http::Response.text(answer(req.path == \"/boom\" ? 7_i64 : 0_i64))
  end
}})
_ = server.listen({port})
"
    );
    let dir = scratch("dev_native_moved", &[("moved.rn", &src)]);
    let file = dir.join("moved.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev", "moved.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        // Says how many functions each patch holds.
        .env("RAIN_TIMINGS", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let edit = |from: &str, to: &str| {
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(from), "{from}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, text.replacen(from, to, 1)).unwrap();
    };
    // The whole line holding what `wait_for` found, ending at `at`.
    let line_at = |at: usize| {
        let l = log.lock().unwrap();
        let start = l[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = l[at..].find('\n').map_or(l.len(), |i| at + i);
        l[start..end].to_string()
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let at = wait_for_build(&log, 0);
        assert_eq!(http_get(port), "2 1");
        // Longer: `risky` and `answer` move, but only `top` is new code.
        edit("  n + 1\n", "  n + 1 + 0 * 1000\n");
        let at = wait_for(&log, "rain dev: swapped", at);
        let line = line_at(at);
        assert!(line.contains("swapped 1 function (top)"), "{line}");
        let all = log.lock().unwrap()[..at].to_string();
        assert!(all.contains("patch 1 holds 1 function\n"), "{all}");
        assert_eq!(http_get(port), "2 1");
        // A line more: everything after `top` moves down one.
        edit("  n + 1 + 0 * 1000\n", "  # one more line\n  n + 1\n");
        let at = wait_for(&log, "rain dev: swapped", at);
        let line = line_at(at);
        assert!(line.contains("swapped 1 function (top)"), "{line}");
        let all = log.lock().unwrap()[..at].to_string();
        assert!(all.contains("patch 2 holds 1 function\n"), "{all}");
        // `risky` kept its code; its panic is reported at its new line.
        // The request gets a 500, and the program goes on (SPEC §7).
        let _ = std::net::TcpStream::connect(("127.0.0.1", port)).map(|mut s| {
            use std::io::{Read, Write};
            let _ = s.write_all(b"GET /boom HTTP/1.0\r\n\r\n");
            let _ = s.read_to_string(&mut String::new());
        });
        let at = wait_for(&log, "in `answer` at moved.rn:13:", at);
        let report = log.lock().unwrap()[..at].to_string();
        assert!(report.contains("panic[R0107]"), "{report}");
        assert!(report.contains("moved.rn:9:3"), "{report}");
        assert_eq!(http_get(port), "2 1");
        // Then a proc in a function that moved (procs are lowered with
        // their function, so it moves with it).
        edit(
            "  # one more line\n",
            "  # one more line\n  # and another\n",
        );
        let at = wait_for(&log, "rain dev: no code changed", at);
        assert_eq!(http_get(port), "2 1");
        edit("  n + 1\n", "  n + 1 + 0 * 1000\n  # third\n");
        let at = wait_for(&log, "rain dev: swapped", at);
        let _ = std::net::TcpStream::connect(("127.0.0.1", port)).map(|mut s| {
            use std::io::{Read, Write};
            let _ = s.write_all(b"GET /proc HTTP/1.0\r\n\r\n");
            let _ = s.read_to_string(&mut String::new());
        });
        let at = wait_for(&log, "in `through_proc` at moved.rn:20:3", at);
        let report = log.lock().unwrap()[..at].to_string();
        let report = &report[report.rfind("panic[").unwrap_or(0)..];
        assert!(report.contains("moved.rn:19:26"), "{report}");
        assert!(
            report.contains("in `through_proc` at moved.rn:20:3"),
            "{report}"
        );
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// `rain dev` says it's building, then runs a program that exits again
/// when a file changes.
#[test]
fn dev_reruns_after_exit() {
    let dir = scratch("dev_reruns", &[("hello.rn", "puts \"one\"\n")]);
    let mut child = Command::new(rain_bin())
        .args(["dev", "hello.rn"])
        .current_dir(&dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let stdout = child.stdout.take().unwrap();
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let out = std::sync::Arc::clone(&out);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = out.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // It says it's building before anything else, then that it runs.
        let built = wait_for(&log, "rain dev: building\n", 0);
        assert!(log.lock().unwrap().starts_with("rain dev: building\n"));
        wait_for_build(&log, built);
        let at = wait_for(&log, "exited", 0);
        wait_for(&out, "one\n", 0);
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("hello.rn"), "puts \"two\"\n").unwrap();
        wait_for(&log, "exited", at);
        wait_for(&out, "two\n", 0);
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// A `rain dev` whose own binary is rebuilt (a new file renamed over it,
/// as cargo's build does) stops the program and starts again as the new
/// binary with the same arguments, saying so.
/// It runs a copy of `rain`, which the test replaces.
#[test]
fn dev_restarts_when_rain_is_rebuilt() {
    let dir = scratch("dev_new_rain", &[("hello.rn", "puts \"one\"\n")]);
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let copy = bin.join("rain");
    std::fs::copy(rain_bin(), &copy).unwrap();
    let mut child = Command::new(&copy)
        .args(["dev", "hello.rn"])
        .current_dir(&dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let stdout = child.stdout.take().unwrap();
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let out = std::sync::Arc::clone(&out);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = out.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let b = wait_for_build(&log, 0);
        let at = wait_for(&log, "exited", b);
        let first = wait_for(&out, "one\n", 0);
        // A new binary, renamed over the old one.
        let new = bin.join("rain.new");
        std::fs::copy(rain_bin(), &new).unwrap();
        std::fs::rename(&new, &copy).unwrap();
        let again = wait_for(
            &log,
            "rain dev: the rain binary changed; restarting with the new one\n",
            at,
        );
        // The new one builds and runs the program again: the same
        // process (exec), the same arguments.
        let built = wait_for(&log, "rain dev: building\n", again);
        let ran = wait_for_build(&log, built);
        wait_for(&log, "exited", ran);
        wait_for(&out, "one\n", first);
        let o = out.lock().unwrap().clone();
        assert_eq!(o, "one\none\n", "{o}");
        assert!(child.try_wait().unwrap().is_none(), "rain dev ended");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// A program under `rain dev` that catches signals gets them as it would
/// outside (`kill -TERM PID` reaches its `Signal::Watcher`), and Ctrl-C,
/// which a terminal sends to the whole process group, still stops `rain
/// dev` and the program with it: the program catches INT, but `rain dev`
/// ends and the program's command thread sees its socket close.
#[test]
fn dev_ctrl_c_stops_a_program_that_catches_signals() {
    use std::os::unix::process::CommandExt;
    let dir = scratch(
        "dev_signals",
        &[(
            "app.rn",
            "w = Signal.watch([Signal::INT, Signal::TERM])\nputs \"pid #{Process.pid}\"\nif w.is_a?(Signal::Watcher)\n  while true\n    r = w.wait\n    puts \"caught #{r.is_a?(Int64) ? r : 0}\"\n  end\nend\n",
        )],
    );
    let mut child = Command::new(rain_bin())
        .args(["dev", "app.rn"])
        .current_dir(&dir)
        .process_group(0)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let group = child.id();
    let log = collect_stderr(&mut child);
    let stdout = child.stdout.take().unwrap();
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let out = std::sync::Arc::clone(&out);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = out.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let kill = |args: &[&str]| {
        Command::new("kill")
            .args(args)
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_build(&log, 0);
        let at = wait_for(&out, "pid ", 0);
        let end = wait_for(&out, "\n", at);
        let pid = out.lock().unwrap()[at..end - 1].to_string();
        assert!(kill(&["-TERM", &pid]));
        wait_for(&out, "caught 15\n", 0);
        // Ctrl-C.
        // `--`: procps-ng's kill (Linux) exits 1 for `-INT -PGID` though
        // it sends the signal; BSD kill (macOS) takes either form.
        assert!(kill(&["-INT", "--", &format!("-{group}")]));
        let start = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(20),
                "rain dev didn't stop; stderr:\n{}",
                log.lock().unwrap()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let start = std::time::Instant::now();
        while kill(&["-0", &pid]) {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(20),
                "the program didn't stop"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        let _ = kill(&["-KILL", "--", &format!("-{group}")]);
        std::panic::resume_unwind(e);
    }
}

/// A snapshot keeps a program's signal watchers: after a rollback the new
/// process still catches TERM (macOS can't pass a watcher's kqueue on, so
/// the runtime makes the watchers' files again), and the snapshot's
/// waiting copy doesn't catch anything.
#[test]
fn dev_snapshot_keeps_signal_watchers() {
    let dir = scratch(
        "dev_signal_snapshots",
        &[(
            "app.rn",
            "w = Signal.watch([Signal::TERM])\nputs \"started\"\nif w.is_a?(Signal::Watcher)\n  while true\n    r = w.wait\n    puts \"caught #{r.is_a?(Int64) ? r : 0} in #{Process.pid}\"\n  end\nend\n",
        )],
    );
    let mut child = Command::new(rain_bin())
        .args(["dev", "--api", "app.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let stdout = child.stdout.take().unwrap();
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let out = std::sync::Arc::clone(&out);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = out.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_build(&log, 0);
        wait_for(&out, "started\n", 0);
        let info: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/dev-api.json")).unwrap())
                .unwrap();
        let api = info["port"].as_u64().unwrap() as u16;
        let t = info["token"].as_str();
        let pid = || {
            let (_, v) = api_call(
                api,
                t,
                "POST",
                "/eval",
                Some(serde_json::json!({"code": "Process.pid"})),
                "",
            );
            v["value"]
                .as_str()
                .unwrap_or_else(|| panic!("{v}"))
                .to_string()
        };
        let term = |pid: &str| {
            assert!(
                Command::new("kill")
                    .args(["-TERM", pid])
                    .status()
                    .is_ok_and(|s| s.success())
            );
        };
        // (The snapshot comes before the first eval: one asked for after an
        // eval, of a program parked in its poller, isn't made today, with
        // or without signals)
        let (status, s1) = api_call(api, t, "POST", "/snapshot", None, "");
        assert_eq!(status, 200, "{s1}");
        let first = pid();
        term(&first);
        wait_for(&out, &format!("caught 15 in {first}\n"), 0);
        let (status, v) = api_call(
            api,
            t,
            "POST",
            "/rollback",
            Some(serde_json::json!({"id": s1["id"]})),
            "",
        );
        assert_eq!(status, 200, "{v}");
        let second = pid();
        assert_ne!(first, second);
        term(&second);
        wait_for(&out, &format!("caught 15 in {second}\n"), 0);
        // And again from the same snapshot.
        let (status, v) = api_call(
            api,
            t,
            "POST",
            "/rollback",
            Some(serde_json::json!({"id": s1["id"]})),
            "",
        );
        assert_eq!(status, 200, "{v}");
        let third = pid();
        term(&third);
        wait_for(&out, &format!("caught 15 in {third}\n"), 0);
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// `rain dev` watches templates too: editing one runs the program again
/// with the new text.
#[test]
fn dev_reloads_templates() {
    let dir = scratch(
        "dev_templates",
        &[
            (
                "hello.rn",
                "def greet(name : String) : String = template(\"hi.ecr\")\n\nputs greet(\"Ann\")\n",
            ),
            ("hi.ecr", "Hello <%= name %>"),
        ],
    );
    let mut child = Command::new(rain_bin())
        .args(["dev", "hello.rn"])
        .current_dir(&dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let stdout = child.stdout.take().unwrap();
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let out = std::sync::Arc::clone(&out);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = out.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let at = wait_for(&log, "exited", 0);
        wait_for(&out, "Hello Ann\n", 0);
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.join("hi.ecr"), "Bye <%= name %>").unwrap();
        wait_for(&log, "exited", at);
        wait_for(&out, "Bye Ann\n", 0);
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// One request to `rain dev --api`: the status and the JSON body.
fn api_call(
    port: u16,
    token: Option<&str>,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
    extra: &str,
) -> (u16, serde_json::Value) {
    use std::io::{Read, Write};
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    let body = body.map(|b| b.to_string()).unwrap_or_default();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{auth}{extra}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).unwrap();
    let status: u16 = out.split(' ').nth(1).unwrap().parse().unwrap();
    let json = out.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("null");
    (status, serde_json::from_str(json).unwrap())
}

/// `rain dev --api`: inspect, eval with a frame's locals, snapshot and
/// rollback, and the token and browser checks. (It ran in the interpreter
/// until that was removed; `dev_native_api` covers threads.)
#[test]
fn dev_api() {
    let src = "\
struct Cart
  getter items : Array(String)
  getter total : Float64
end

def tax_for(amount : Float64) : Float64
  amount * 0.5
end

cart = Cart.new(items: [\"apple\", \"pear\"], total: 42.5)
n = 0
while n < 1_000_000
  _ = sleep(20.milliseconds)
  n += 1
end
";
    let dir = scratch("dev_api", &[("shop.rn", src)]);
    let mut child = Command::new(rain_bin())
        .args(["dev", "--api", "shop.rn"])
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .current_dir(&dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_build(&log, 0);
        let info: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/dev-api.json")).unwrap())
                .unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(".rain/dev-api.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "only the owner may read the token");
        }
        let port = info["port"].as_u64().unwrap() as u16;
        let token = info["token"].as_str().unwrap();
        let t = Some(token);
        // No token, and a browser's request.
        assert_eq!(api_call(port, None, "GET", "/inspect", None, "").0, 401);
        assert_eq!(
            api_call(
                port,
                t,
                "GET",
                "/inspect",
                None,
                "Origin: http://example.com\r\n"
            )
            .0,
            403
        );
        // A page on a name made to resolve to 127.0.0.1 (DNS rebinding)
        // sends that name as the host (security review 2026-10-30).
        let raw = |head: &str| {
            use std::io::{Read, Write};
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.write_all(head.as_bytes()).unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out
        };
        let rebound = raw(&format!(
            "GET /inspect HTTP/1.1\r\nHost: evil.example:{port}\r\nAuthorization: Bearer {token}\r\n\r\n"
        ));
        assert!(rebound.starts_with("HTTP/1.1 403"), "{rebound}");
        // A header line too long to be one is dropped before the token is
        // looked at.
        let long = raw(&format!(
            "GET /inspect HTTP/1.1\r\nX: {}\r\n\r\n",
            "a".repeat(20000)
        ));
        assert!(long.is_empty(), "{long}");
        // The latest check's diagnostics: none, then an edit's error while
        // the old code runs, then none again.
        let (status, v) = api_call(port, t, "GET", "/diagnostics", None, "");
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["version"], 1, "{v}");
        assert_eq!(v["diagnostics"], serde_json::json!([]), "{v}");
        let file = dir.join("shop.rn");
        let edit = |from: &str, to: &str| {
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains(from), "{from}");
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::write(&file, text.replacen(from, to, 1)).unwrap();
        };
        edit("amount * 0.5", "amount * \"x\"");
        let at = wait_for(&log, "the old code keeps running", 0);
        let (_, v) = api_call(port, t, "GET", "/diagnostics", None, "");
        assert_eq!(v["summary"]["errors"], 1, "{v}");
        assert_eq!(v["diagnostics"][0]["span"]["file"], "shop.rn", "{v}");
        // Back to the running code: nothing to swap, and no errors.
        edit("amount * \"x\"", "amount * 0.5");
        wait_for(&log, "rain dev: no code changed", at);
        let (_, v) = api_call(port, t, "GET", "/diagnostics", None, "");
        assert_eq!(v["diagnostics"], serde_json::json!([]), "{v}");
        let (status, v) = api_call(port, t, "GET", "/inspect", None, "");
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["state"], "running");
        let main = &v["fibers"][0]["frames"][0];
        assert_eq!(main["function"], "main");
        assert_eq!(
            main["locals"]["cart"]["value"],
            "Cart(items: [\"apple\", \"pear\"], total: 42.5)"
        );
        let frame = main["id"].as_u64().unwrap();
        let eval = |code: &str| {
            api_call(
                port,
                t,
                "POST",
                "/eval",
                Some(serde_json::json!({"code": code, "frame": frame})),
                "",
            )
        };
        let (_, v) = eval("cart.items");
        assert_eq!(v["value"], "[\"apple\", \"pear\"]", "{v}");
        assert_eq!(v["type"], "Array(String)");
        let (_, v) = eval("tax_for(cart.total)");
        assert_eq!(v["value"], "21.25", "{v}");
        // Without a frame: functions only.
        let (_, v) = api_call(
            port,
            t,
            "POST",
            "/eval",
            Some(serde_json::json!({"code": "tax_for(4.0)"})),
            "",
        );
        assert_eq!(v["value"], "2.0", "{v}");
        // A snippet that can't change what it's lent.
        let (status, v) = eval("cart.items.push!(\"fig\")");
        assert_eq!(status, 400, "{v}");
        assert!(
            v["diagnostics"][0]["code"]
                .as_str()
                .unwrap()
                .starts_with("E03"),
            "{v}"
        );
        // A panic in a snippet leaves the program running.
        let (_, v) = eval("cart.items[7]");
        assert_eq!(v["panic"]["code"], "R0107", "{v}");
        // Snapshot, let n move on, roll back.
        let (_, s) = api_call(port, t, "POST", "/snapshot", None, "");
        let (_, before) = eval("n");
        std::thread::sleep(std::time::Duration::from_millis(300));
        let (_, later) = eval("n");
        let num = |v: &serde_json::Value| {
            v["value"]
                .as_str()
                .unwrap_or_else(|| panic!("{v}"))
                .parse::<i64>()
                .unwrap()
        };
        assert!(num(&later) > num(&before), "{before} {later}");
        let (status, _) = api_call(
            port,
            t,
            "POST",
            "/rollback",
            Some(serde_json::json!({"id": s["id"]})),
            "",
        );
        assert_eq!(status, 200);
        // The rolled-back program's frames are new: inspect again.
        let (_, v) = api_call(port, t, "GET", "/inspect", None, "");
        let frame = v["fibers"][0]["frames"][0]["id"].as_u64().unwrap();
        let (_, after) = api_call(
            port,
            t,
            "POST",
            "/eval",
            Some(serde_json::json!({"code": "n", "frame": frame})),
            "",
        );
        assert!(num(&after) < num(&later), "{before} {later} {after}");
        assert_eq!(
            api_call(
                port,
                t,
                "POST",
                "/rollback",
                Some(serde_json::json!({"id": "s9"})),
                ""
            )
            .0,
            404
        );
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// `POST /snapshot` and `/rollback` after an eval, on a program parked in
/// its poller with no timer (waiting in `TcpListener#accept`). An eval's
/// entry took over the program's scheduler (`rain_export_enter` claimed
/// `main_thread` and made it a new poller), so the program kept waiting
/// on the old one, never heard the snapshot's wake-up, and the snapshot
/// failed ("the program didn't make the snapshot"); found 2026-11-10.
#[test]
fn dev_api_snapshot_after_eval() {
    let src = "\
def double(x : Int64) : Int64
  x * 2
end

listener = TcpListener.bind(\"127.0.0.1\", 0)
if listener.is_a?(TcpListener)
  puts \"port #{listener.port}\"
  conn = listener.accept
  puts \"accepted #{conn.is_a?(TcpStream)}\"
end
";
    let dir = scratch("dev_api_snapshot_after_eval", &[("main.rn", src)]);
    let mut child = Command::new(rain_bin())
        .args(["dev", "--api", "main.rn"])
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .current_dir(&dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let stdout = child.stdout.take().unwrap();
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let out = std::sync::Arc::clone(&out);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = out.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_build(&log, 0);
        let at = wait_for(&out, "\n", 0);
        let port: u16 = out.lock().unwrap()[..at]
            .trim()
            .strip_prefix("port ")
            .unwrap()
            .parse()
            .unwrap();
        let info: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/dev-api.json")).unwrap())
                .unwrap();
        let api = info["port"].as_u64().unwrap() as u16;
        let t = info["token"].as_str();
        let call = |method: &str, path: &str, body: Option<serde_json::Value>| {
            api_call(api, t, method, path, body, "")
        };
        let eval = |code: &str, frame: Option<u64>| {
            let mut body = serde_json::json!({"code": code});
            if let Some(f) = frame {
                body["frame"] = f.into();
            }
            let (status, v) = call("POST", "/eval", Some(body));
            assert_eq!(status, 200, "{v}");
            v["value"]
                .as_str()
                .unwrap_or_else(|| panic!("{v}"))
                .to_string()
        };
        let snapshot = || {
            let (status, v) = call("POST", "/snapshot", None);
            assert_eq!(status, 200, "a snapshot after an eval: {v}");
            v["id"].clone()
        };
        let main_frame = || {
            let (_, v) = call("GET", "/inspect", None);
            let main = v["fibers"][0]["frames"][0].clone();
            assert_eq!(main["function"], "main", "{v}");
            main
        };
        // An eval without a frame, then a snapshot.
        assert_eq!(eval("double(21)", None), "42");
        let s1 = snapshot();
        // The eval left the program's frames as they were.
        let frame = main_frame()["id"].as_u64().unwrap();
        // With a frame, then a snapshot again.
        assert_eq!(eval("listener.is_a?(TcpListener)", Some(frame)), "true");
        snapshot();
        // A snippet the same as an earlier one, with another between: it
        // merges into the earlier one's code, which runs (it ran the one
        // between, the last one appended, until 2026-11-10).
        assert_eq!(eval("double(21)", None), "42");
        // A rollback after an eval, then an eval and a snapshot in the
        // rolled-back program.
        let (status, v) = call("POST", "/rollback", Some(serde_json::json!({"id": s1})));
        assert_eq!(status, 200, "{v}");
        assert_eq!(eval("double(4)", None), "8");
        let frame = main_frame()["id"].as_u64().unwrap();
        assert_eq!(eval("listener.is_a?(TcpListener)", Some(frame)), "true");
        snapshot();
        // The rolled-back program still waits on its listener, on its
        // own poller: a connection reaches it.
        let _conn = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        wait_for(&out, "accepted true\n", 0);
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// `rain dev --api` on native code: `GET /inspect` stops the program and
/// reads its fibers' frames and locals from memory (leaving out locals not
/// assigned yet), while it runs on several threads; `POST /eval`
/// runs snippets with a frame's locals, a panic in one leaving the program
/// running; a snapshot of a program on several threads (`--threads 2`) is
/// refused.
#[test]
fn dev_native_api() {
    let src = "\
struct Cart
  getter items : Array(String)
  getter total : Float64
end

def tax_for(amount : Float64) : Float64
  amount * 0.5
end

def spin(label : String, rounds : Int64) : Int64
  sum = 0
  i = 0
  while i < rounds
    sum += i % 7
    i += 1
  end
  sum
end

cart = Cart.new(items: [\"apple\", \"pear\"], total: 42.5)
worker = spawn_detached { spin(\"worker\", 1_000_000_000_000) }
n = 0
while n < 1_000_000
  _ = sleep(20.milliseconds)
  n += 1
end
done = n + 1
puts done
";
    let dir = scratch("dev_native_api", &[("shop.rn", src)]);
    let mut child = Command::new(rain_bin())
        .args(["dev", "--api", "--threads", "2", "shop.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_build(&log, 0);
        let info: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/dev-api.json")).unwrap())
                .unwrap();
        let port = info["port"].as_u64().unwrap() as u16;
        let t = info["token"].as_str();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (status, v) = api_call(port, t, "GET", "/inspect", None, "");
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["state"], "running");
        let fibers = v["fibers"].as_array().unwrap();
        let main = &fibers.iter().find(|f| f["id"] == 0).unwrap()["frames"][0];
        assert_eq!(main["function"], "main", "{v}");
        assert_eq!(
            main["locals"]["cart"]["value"], "Cart(items: [\"apple\", \"pear\"], total: 42.5)",
            "{v}"
        );
        assert_eq!(main["locals"]["cart"]["type"], "Cart");
        // A local not assigned yet is left out.
        assert!(main["locals"].get("done").is_none(), "{v}");
        assert_eq!(main["locals"]["n"]["type"], "Int64", "{v}");
        // The spawned fiber, stopped in its loop on another thread.
        let spin = fibers
            .iter()
            .flat_map(|f| f["frames"].as_array().unwrap())
            .find(|fr| fr["function"] == "spin")
            .unwrap_or_else(|| panic!("{v}"));
        assert_eq!(spin["locals"]["label"]["value"], "\"worker\"", "{v}");
        assert_eq!(spin["at"]["file"], "shop.rn", "{v}");
        let i: i64 = spin["locals"]["i"]["value"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(i > 0, "{v}");
        // It went on: a second look sees it further along.
        std::thread::sleep(std::time::Duration::from_millis(100));
        let (_, v2) = api_call(port, t, "GET", "/inspect", None, "");
        let i2: i64 = v2["fibers"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|f| f["frames"].as_array().unwrap())
            .find(|fr| fr["function"] == "spin")
            .unwrap()["locals"]["i"]["value"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(i2 > i, "{i} {i2}");
        // Eval, with main's locals.
        let frame = main["id"].as_u64().unwrap();
        let eval = |code: &str, frame: Option<u64>| {
            let mut body = serde_json::json!({"code": code});
            if let Some(f) = frame {
                body["frame"] = f.into();
            }
            api_call(port, t, "POST", "/eval", Some(body), "")
        };
        let (_, v) = eval("cart.items", Some(frame));
        assert_eq!(v["value"], "[\"apple\", \"pear\"]", "{v}");
        assert_eq!(v["type"], "Array(String)");
        let (_, v) = eval("tax_for(cart.total)", Some(frame));
        assert_eq!(v["value"], "21.25", "{v}");
        let (_, v) = eval("tax_for(4.0)", None);
        assert_eq!(v["value"], "2.0", "{v}");
        let (status, v) = eval("cart.items.push!(\"fig\")", Some(frame));
        assert_eq!(status, 400, "{v}");
        // A panic in a snippet leaves the program running.
        let (_, v) = eval("cart.items[7]", Some(frame));
        assert_eq!(v["panic"]["code"], "R0107", "{v}");
        let num = |v: &serde_json::Value| v["value"].as_str().unwrap().parse::<i64>().unwrap();
        let (_, before) = eval("n", Some(frame));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let (_, later) = eval("n", Some(frame));
        assert!(num(&later) > num(&before), "{before} {later}");
        // Snapshots need a program on one thread.
        let (status, v) = api_call(port, t, "POST", "/snapshot", None, "");
        assert_eq!(status, 409, "{v}");
        assert!(v["error"].as_str().unwrap().contains("one thread"), "{v}");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// `rain dev` runs native programs on one thread unless `--threads` says
/// otherwise, whatever `RAIN_THREADS` holds, so an HTTP server (whose
/// connections run in a parallel scope) can be snapshotted and rolled back.
#[test]
fn dev_native_snapshots_an_http_server() {
    use std::io::{Read, Write};
    let port = tmp::free_port();
    let src = format!(
        "require \"http\"

hits = Shared.new(Atomic.new(0))
counter = hits.share
server = Http::Server.new(->(req : Http::Request) {{
  n = counter.borrow.add(1) + 1
  Http::Response.text(\"hit #{{n}}\")
}})
_ = server.listen(\"127.0.0.1\", {port})
"
    );
    let dir = scratch("dev_native_snapshots_http", &[("app.rn", &src)]);
    let mut child = Command::new(rain_bin())
        .args(["dev", "--api", "app.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .env("RAIN_THREADS", "4")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let get = || -> String {
        let start = std::time::Instant::now();
        loop {
            if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
                    .unwrap();
                s.write_all(b"GET / HTTP/1.0\r\n\r\n").unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out);
                return out.rsplit("\r\n\r\n").next().unwrap_or("").to_string();
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(30));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_build(&log, 0);
        let info: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/dev-api.json")).unwrap())
                .unwrap();
        let api = info["port"].as_u64().unwrap() as u16;
        let t = info["token"].as_str();
        assert_eq!(get(), "hit 1");
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (status, s1) = api_call(api, t, "POST", "/snapshot", None, "");
        assert_eq!(status, 200, "{s1}");
        assert_eq!(get(), "hit 2");
        assert_eq!(get(), "hit 3");
        let (status, v) = api_call(
            api,
            t,
            "POST",
            "/rollback",
            Some(serde_json::json!({"id": s1["id"].clone()})),
            "",
        );
        assert_eq!(status, 200, "{v}");
        // Back to after the first hit.
        assert_eq!(get(), "hit 2");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// A `rain dev` snapshot taken while a fiber waits for a host-name lookup
/// on a helper thread:
/// the copy has no helpers (fork copies one thread), so the
/// lookup is asked again when the copy becomes the program, and the
/// fiber goes on there. The resolver is a preloaded one that takes 2 s
/// for names under slow.test.
#[test]
fn dev_native_snapshot_while_a_lookup_waits() {
    use std::io::{Read, Write};
    let port = tmp::free_port();
    let src = format!(
        "# Each connection names a host to look up and gets its addresses; \
`last` gets the last lookup's, and `env` sets a variable.
def answer(server : TcpListener, last : String) : String | IoError | Cancelled
  c = try server.accept
  line = try c.read(100)
  name = line.strip
  if name == \"last\"
    _ = c.write(\"#{{last}}\\n\")
    return last.clone
  end
  if name == \"env\"
    ENV.set(\"RAIN_TEST_SET\", \"1\")
    _ = c.write(\"set\\n\")
    return last.clone
  end
  d = Dns.resolve(name)
  got = d.is_a?(Array(IpAddress)) ? d.map {{ |a| a.to_s }}.join(\", \") : \"failed\"
  _ = c.write(\"#{{got}}\\n\")
  got
end

listener = TcpListener.bind(\"127.0.0.1\", {port})
if listener.is_a?(TcpListener)
  last = \"none\"
  while true
    r = answer(listener, last)
    last = r if r.is_a?(String)
  end
end
"
    );
    let dir = scratch(
        "dev_native_snapshot_lookup",
        &[
            ("app.rn", &src),
            ("shim.c", include_str!("slow_resolver.c")),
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
    // The linker mustn't load the shim: where macOS lets system programs
    // see the variable (GitHub's machines), they refuse a library that
    // isn't arm64e. So `CC` is a program that takes it out first.
    let linker = dir.join("cc");
    std::fs::write(
        dir.join("cc.c"),
        format!(
            "#include <stdlib.h>\n#include <unistd.h>\nint main(int n, char **args) {{ (void)n; unsetenv(\"{var}\"); args[0] = \"cc\"; execvp(\"cc\", args); return 127; }}\n"
        ),
    )
    .unwrap();
    let made = Command::new("cc")
        .arg("-o")
        .arg(&linker)
        .arg(dir.join("cc.c"))
        .status()
        .unwrap();
    assert!(made.success());
    let mut child = Command::new(rain_bin())
        .args(["dev", "--api", "app.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .env("CC", &linker)
        .env(var, &shim)
        .env("SLOW_MS", "2000")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let ask = |what: &str| -> String {
        let start = std::time::Instant::now();
        loop {
            if let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
                    .unwrap();
                s.write_all(format!("{what}\n").as_bytes()).unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out);
                return out;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(20));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        wait_for_build(&log, 0);
        let info: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/dev-api.json")).unwrap())
                .unwrap();
        let api = info["port"].as_u64().unwrap() as u16;
        let t = info["token"].as_str();
        assert_eq!(ask("last"), "none\n");
        // A lookup that takes 2 s, and a snapshot while it waits.
        let waiting = std::thread::spawn(move || {
            let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            s.write_all(b"a.slow.test\n").unwrap();
            let mut out = String::new();
            let _ = s.read_to_string(&mut out);
            out
        });
        std::thread::sleep(std::time::Duration::from_millis(500));
        let (status, s1) = api_call(api, t, "POST", "/snapshot", None, "");
        assert_eq!(status, 200, "{s1}");
        assert_eq!(waiting.join().unwrap(), "127.0.0.1\n");
        assert_eq!(ask("last"), "127.0.0.1\n");
        assert_eq!(ask("b.slow.test"), "127.0.0.1\n");
        // Back to the snapshot: its lookup is asked again there, and the
        // program goes on (its connection was closed since).
        let (status, v) = api_call(
            api,
            t,
            "POST",
            "/rollback",
            Some(serde_json::json!({"id": s1["id"].clone()})),
            "",
        );
        assert_eq!(status, 200, "{v}");
        assert_eq!(ask("last"), "127.0.0.1\n");
        assert_ne!(ask("localhost"), "failed\n");
        assert_eq!(ask("c.slow.test"), "127.0.0.1\n");
        // A helper held the environment's lock for reading at the fork:
        // `ENV.set` in the copy doesn't wait for it forever.
        assert_eq!(ask("env"), "set\n");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// `rain dev --api` on native code: a snapshot is a copy of the program
/// (`fork()`), and rolling back runs it with the code as it is now. Sockets
/// keep their current state: one closed since the snapshot stays closed
/// (even with its number used again since), one opened since is closed,
/// and the listener keeps listening. The snapshot doesn't keep a socket
/// the program closed open.
#[test]
fn dev_native_snapshots() {
    use std::io::{Read, Write};
    let port = tmp::free_port();
    let src = format!(
        "def talk(server : TcpListener) : String | IoError | Cancelled
  a = try server.accept
  line = try a.read(100)
  try a.write(\"bye\\n\")
  \"said #{{line.strip}}\"
end

def report(server : TcpListener, rounds : Int64, what : String) : Nil | IoError | Cancelled
  c = try server.accept
  try c.write(\"#{{rounds}} #{{what}}\\n\")
  nil
end

listener = TcpListener.bind(\"127.0.0.1\", {port})
case listener
in IoError then puts \"bind failed: #{{listener.message}}\"
in TcpListener
  rounds = 0
  while true
    rounds += 1
    r = talk(listener)
    what = \"cancelled\"
    case r
    in String then what = r
    in IoError then what = \"failed: #{{r.message}}\"
    in Cancelled then what = \"cancelled\"
    end
    _ = report(listener, rounds, what)
  end
end
"
    );
    let dir = scratch("dev_native_snapshots", &[("talk.rn", &src)]);
    let file = dir.join("talk.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev", "--api", "talk.rn"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let connect = || {
        let start = std::time::Instant::now();
        loop {
            if let Ok(s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                s.set_read_timeout(Some(std::time::Duration::from_secs(10)))
                    .unwrap();
                return s;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(20));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    };
    let all = |mut s: std::net::TcpStream| {
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    };
    let settle = || std::thread::sleep(std::time::Duration::from_millis(300));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let at = wait_for_build(&log, 0);
        let info: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/dev-api.json")).unwrap())
                .unwrap();
        let api = info["port"].as_u64().unwrap() as u16;
        let t = info["token"].as_str();
        // The program waits on `a`, then a snapshot.
        let mut a = connect();
        settle();
        let (status, s1) = api_call(api, t, "POST", "/snapshot", None, "");
        assert_eq!(status, 200, "{s1}");
        assert_eq!(s1["id"], "s1");
        a.write_all(b"hi\n").unwrap();
        // `bye`, then the end: the snapshot doesn't hold `a` open.
        assert_eq!(all(a), "bye\n");
        assert_eq!(all(connect()), "1 said hi\n");
        // An edit after the snapshot.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(
            &file,
            text.replacen("\"#{rounds} #{what}", "\"round #{rounds}: #{what}", 1),
        )
        .unwrap();
        wait_for(&log, "rain dev: swapped 1 function", at);
        // `d` takes `a`'s number; the program waits on it.
        let d = connect();
        settle();
        let (status, v) = api_call(
            api,
            t,
            "POST",
            "/rollback",
            Some(serde_json::json!({"id": "s1"})),
            "",
        );
        assert_eq!(status, 200, "{v}");
        // Opened since the snapshot: closed.
        assert_eq!(all(d), "");
        // Back in round 1, waiting on `a`, closed since: the read fails,
        // and the report is the edited one.
        assert_eq!(all(connect()), "round 1: failed: Bad file descriptor\n");
        // Again, from the same snapshot.
        let (status, _) = api_call(
            api,
            t,
            "POST",
            "/rollback",
            Some(serde_json::json!({"id": "s1"})),
            "",
        );
        assert_eq!(status, 200);
        assert_eq!(all(connect()), "round 1: failed: Bad file descriptor\n");
        let (status, _) = api_call(
            api,
            t,
            "POST",
            "/rollback",
            Some(serde_json::json!({"id": "s9"})),
            "",
        );
        assert_eq!(status, 404);
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

const SHOP_CART: &str = "\
@[Derive(Eq, Debug)]
struct Cart
  getter items : Int64
  getter cents : Int64

  def total : Int64
    cents + shipping
  end

  private def shipping : Int64 = 500
end

RATE = 8

def tax_for(amount : Int64) : Int64
  amount * RATE // 100
end

test \"total adds shipping\" do
  c = Cart.new(items: 0, cents: 100)
  assert_eq(c.total, 600)
end
";

const SHOP_MAIN: &str = "\
require \"./cart\"

cart = Cart.new(items: 1, cents: 250)
puts cart.total
puts tax_for(cart.total)
";

fn rain_cached(args: &[&str], dir: &Path) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .output()
        .unwrap()
}

#[test]
fn query_commands() {
    let dir = scratch(
        "query_commands",
        &[
            ("rain.yml", "name: shop\nedition: \"2026\"\n"),
            ("src/main.rn", SHOP_MAIN),
            ("src/cart.rn", SHOP_CART),
        ],
    );
    let ok = |args: &[&str]| {
        let out = rain_cached(args, &dir);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };
    // Signatures of one file.
    let v = json(&ok(&[
        "query",
        "signatures",
        "src/cart.rn",
        "--format=json",
    ]));
    assert_eq!(
        v["functions"],
        serde_json::json!(["def tax_for(amount : Int64) : Int64"])
    );
    assert!(
        v["types"][0]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "def total : Int64")
    );
    // The type at a position: an implicit-self call, and a local.
    let v = json(&ok(&["query", "type", "src/cart.rn:7:5", "--format=json"]));
    assert_eq!(v["type"], "Int64");
    assert_eq!(v["what"], "call to `Cart#cents`");
    let v = json(&ok(&["query", "type", "src/main.rn:4:6", "--format=json"]));
    assert_eq!(
        (v["type"].as_str(), v["what"].as_str()),
        (Some("Cart"), Some("local `cart`"))
    );
    // References.
    let v = json(&ok(&["query", "refs", "Cart#total", "--format=json"]));
    let places: Vec<(String, u64)> = v["references"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["file"].as_str().unwrap().to_string(),
                r["line"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        places,
        [
            ("src/main.rn".to_string(), 4),
            ("src/main.rn".to_string(), 5),
            ("src/cart.rn".to_string(), 21)
        ]
    );
    let v = json(&ok(&["query", "refs", "RATE", "--format=json"]));
    assert_eq!(v["references"][0]["in"], "tax_for");
    // Derive expansion.
    let out = ok(&["query", "expand", "Cart"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains(
            "def ==(other : Cart) : Bool\n  @items == other.@items && @cents == other.@cents\nend"
        ),
        "{text}"
    );
    // Affected: nothing to compare with, then a body edit since `rain check`.
    // (`query signatures` above checked as `rain check` does.)
    let _ = std::fs::remove_dir_all(dir.join(".cache/check"));
    let out = rain_cached(&["query", "affected"], &dir);
    assert_eq!(out.status.code(), Some(1));
    ok(&["check"]);
    let v = json(&ok(&["query", "affected", "--format=json"]));
    assert_eq!(v["changed"], serde_json::json!([]));
    let cart = dir.join("src/cart.rn");
    let text = std::fs::read_to_string(&cart).unwrap();
    std::fs::write(
        &cart,
        text.replace("    cents + shipping\n", "    cents + shipping + 1\n"),
    )
    .unwrap();
    let v = json(&ok(&["query", "affected", "--format=json"]));
    assert_eq!(v["declarations_changed"], false);
    assert_eq!(v["changed"][0]["name"], "Cart#total");
    assert_eq!(v["callers"][0]["name"], "main");
    assert_eq!(v["tests"][0]["name"], "total adds shipping");
}

#[test]
fn fix_command() {
    let report =
        "def report(c : Cart) : String\n  \"#{c.total} cents, tax #{tax_for(c.total)}\"\nend\n";
    let main = format!("require \"./report\"\n{SHOP_MAIN}puts report(cart)\n");
    let dir = scratch(
        "fix_command",
        &[
            ("rain.yml", "name: shop\nedition: \"2026\"\n"),
            ("src/main.rn", &main),
            ("src/cart.rn", SHOP_CART),
            ("src/report.rn", report),
        ],
    );
    // A dry run shows the change and writes nothing.
    let out = rain_cached(&["fix", "--dry-run"], &dir);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("+require \"./cart\""));
    assert_eq!(
        std::fs::read_to_string(dir.join("src/report.rn")).unwrap(),
        report
    );
    // Both errors want the same require: it's added once.
    let v = json(&rain_cached(&["fix", "--format=json"], &dir));
    assert_eq!(v["fixed"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["remaining"], serde_json::json!([]));
    assert!(
        std::fs::read_to_string(dir.join("src/report.rn"))
            .unwrap()
            .starts_with("require \"./cart\"\n")
    );
    assert!(rain_cached(&["check"], &dir).status.success());
}

/// `rain fix` writes the return type L0009 asks for, after the
/// parameters' `)` or the name, so the value isn't dropped.
#[test]
fn fix_adds_a_dropped_return_type() {
    let main =
        "def bump(x : Int64)\n  x + 1\nend\n\ndef answer\n  42\nend\n\nputs bump(1)\nputs answer\n";
    let dir = scratch(
        "fix_adds_a_dropped_return_type",
        &[
            ("rain.yml", "name: bumper\nedition: \"2026\"\n"),
            ("src/main.rn", main),
        ],
    );
    let out = rain_cached(&["fix"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let fixed = std::fs::read_to_string(dir.join("src/main.rn")).unwrap();
    assert!(
        fixed.starts_with("def bump(x : Int64) : Int64\n"),
        "{fixed}"
    );
    assert!(fixed.contains("def answer : Int64\n"), "{fixed}");
    let out = rain_cached(&["run"], &dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "2\n42\n");
}

/// `rain fix --copies` also applies E0305's and E0306's `.clone` fixes,
/// which plain `rain fix` leaves (taking ownership is the other answer);
/// with a name error in another function, one run sees both kinds.
#[test]
fn fix_copies_flag() {
    let src = "require \"digest\"\n\nstruct Actor\n  getter name : String\n  getter tags : Array(String)\nend\n\ndef actor(name : String, tags : Array(String)) : Actor\n  Actor.new(name, tags.clone)\nend\n\ndef first(a : Actor) : Array(String)\n  t = a.tags\n  t\nend\n\ndef hash_of(s : String) : String\n  Sha256.hexdigest(s)\nend\n\nputs first(actor(\"x\", [\"y\"])).size\nputs hash_of(\"y\")\n";
    let dir = scratch("fix_copies_flag", &[("a.rn", src)]);
    // Without the flag, only the qualified name is fixed.
    let v = json(&rain_cached(&["fix", "--format=json", "a.rn"], &dir));
    let codes: Vec<&str> = v["fixed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["E0401"], "{v}");
    let text = std::fs::read_to_string(dir.join("a.rn")).unwrap();
    assert!(text.contains("Digest::Sha256.hexdigest(s)"), "{text}");
    assert!(text.contains("Actor.new(name, tags.clone)\n"), "{text}");
    // With it, the copies too, and the program checks.
    let v = json(&rain_cached(
        &["fix", "--copies", "--format=json", "a.rn"],
        &dir,
    ));
    let mut codes: Vec<&str> = v["fixed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["code"].as_str().unwrap())
        .collect();
    codes.sort();
    assert_eq!(codes, ["E0305", "E0306"], "{v}");
    assert_eq!(v["remaining"], serde_json::json!([]), "{v}");
    let text = std::fs::read_to_string(dir.join("a.rn")).unwrap();
    assert!(text.contains("Actor.new(name.clone, tags.clone)"), "{text}");
    assert!(text.contains("  t = a.tags\n  t.clone\n"), "{text}");
    assert!(rain_cached(&["check", "a.rn"], &dir).status.success());
}

/// `rain audit --copies` lists the Strings copied because they're kept
/// while only lent (SPEC §1.12), not written `.clone`s.
#[test]
fn audit_lists_copies() {
    let src = "words = [\"a\", \"b\"]\nkept = [] of String\nwords.each { |w| kept << w }\nwords.each { |w| kept << w.clone }\nfirst = words[0]\nputs first\nwords.each do |n|\n  f = -> { puts n }\n  f.call\nend\nputs kept.size\n";
    let dir = scratch("audit_lists_copies", &[("a.rn", src)]);
    let out = rain_cached(&["audit", "--copies", "a.rn"], &dir);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "a.rn:3:26: `w` is copied\na.rn:8:7: `n`, captured here, is copied\n2 automatic copies (written `.clone`s aren't listed)\n"
    );
    let v = json(&rain_cached(
        &["audit", "--copies", "--format=json", "a.rn"],
        &dir,
    ));
    assert_eq!(v["count"], 2, "{v}");
    assert_eq!(v["copies"][0]["line"], 3, "{v}");
    assert_eq!(v["copies"][0]["captured"], serde_json::Value::Null, "{v}");
    assert_eq!(v["copies"][1]["captured"], "n", "{v}");
    let out = rain_cached(&["run", "a.rn"], &dir);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "a\na\nb\n4\n");
}

/// `rain fix` widens a local's first assignment to the union a later
/// value needs, and leaves a string used twice in one literal, which is
/// copied without it (SPEC §1.12); a copy it
/// leaves to `--copies` is named in what's left.
#[test]
fn fix_widens_and_copies_in_literals() {
    let src = "struct Answer\n  getter n : Int64\nend\n\ndef land(x : Int64) : String | Answer\n  x > 0 ? Answer.new(x) : \"no\"\nend\n\ndef go(x : Int64) : String | Answer\n  handed = \"old\"\n  handed = land(x)\n  handed\nend\n\ndef rows : Array({String, String})\n  now = \"t\"\n  [{\"a\", now}, {\"b\", now}, {\"c\", now}]\nend\n\nputs go(1).is_a?(Answer)\nputs rows.size\n";
    let dir = scratch("fix_widens_and_copies_in_literals", &[("a.rn", src)]);
    let v = json(&rain_cached(&["fix", "--format=json", "a.rn"], &dir));
    assert_eq!(v["remaining"], serde_json::json!([]), "{v}");
    let text = std::fs::read_to_string(dir.join("a.rn")).unwrap();
    assert!(
        text.contains("handed : String | Answer = \"old\""),
        "{text}"
    );
    assert!(
        text.contains("[{\"a\", now}, {\"b\", now}, {\"c\", now}]"),
        "{text}"
    );
    assert!(rain_cached(&["check", "a.rn"], &dir).status.success());

    // An array kept from a getter is a copy only `--copies` makes.
    let kept = "struct Item\n  getter tags : Array(String)?\nend\n\ndef keep(i : Item, ok : Bool) : Array(String)\n  if r = i.tags\n    return r if ok\n  end\n  [] of String\nend\n\nputs keep(Item.new([\"a\"]), ok: true).size\n";
    let dir = scratch("fix_names_copies", &[("a.rn", kept)]);
    let out = rain_cached(&["fix", "a.rn"], &dir);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("fix: keep a copy (rain fix --copies applies this)"),
        "{err}"
    );
    assert!(
        err.contains("1 of them is a copy (`.clone`): `rain fix --copies` adds it"),
        "{err}"
    );
}

/// `rain fix` checks the drop's `test/` files too, as `rain test` loads
/// them: a missing require between test files is fixed, and its E0216
/// suggests a shared helper file.
#[test]
fn fix_takes_test_files() {
    let dir = scratch(
        "fix_takes_test_files",
        &[
            ("rain.yml", "name: lib1\nedition: \"2026\"\n"),
            (
                "src/lib1.rn",
                "# One.\n#\n# ```rain\n# require \"lib1\"\n#\n# Lib1.one # => 1\n# ```\nmodule Lib1\n  # One.\n  #\n  # ```rain\n  # require \"lib1\"\n  #\n  # Lib1.one # => 1\n  # ```\n  def self.one : Int64 = 1\nend\n",
            ),
            (
                "test/a_test.rn",
                "test \"one\" do\n  assert_eq(Lib1.one, ONE)\nend\n",
            ),
            ("test/b_test.rn", "ONE = 1\n"),
        ],
    );
    let out = rain_cached(&["test"], &dir);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("error[E0216]"), "{err}");
    assert!(err.contains("test/helper.rn"), "{err}");
    let v = json(&rain_cached(&["fix", "--format=json"], &dir));
    assert_eq!(v["fixed"].as_array().unwrap().len(), 1, "{v}");
    assert!(
        std::fs::read_to_string(dir.join("test/a_test.rn"))
            .unwrap()
            .starts_with("require \"./b_test\"\n")
    );
    assert!(rain_cached(&["test"], &dir).status.success());
}

/// `rain fix FILE` on a file inside a drop checks it as part of its drop
/// (its `require "../error"` reaches a file of the same drop) and applies
/// fixes in that file only, leaving the same fix in another file alone.
#[test]
fn fix_one_file_of_a_drop() {
    let boom = "def self.boom(loud : Bool) : Int64\n    loud ? 1_i64 : 0_i64\n  end\n";
    let dir = scratch(
        "fix_one_file_of_a_drop",
        &[
            (
                "rain.yml",
                "name: fd\nedition: \"2026\"\ndoc_examples: false\n",
            ),
            (
                "src/fd.rn",
                &format!(
                    "require \"./fd/error\"\nrequire \"./fd/sub/use\"\n\nmodule Fd\n  {boom}\n  def self.top : Int64 = Fd.boom(true)\nend\n"
                ),
            ),
            (
                "src/fd/error.rn",
                "module Fd\n  def self.code : Int64 = 1\nend\n",
            ),
            (
                "src/fd/sub/use.rn",
                "require \"../error\"\n\nmodule Fd\n  def self.use : Int64 = Fd.boom(true) + Fd.code\nend\n",
            ),
        ],
    );
    let all = json(&rain_cached(&["fix", "--dry-run", "--format=json"], &dir));
    assert_eq!(all["fixed"].as_array().unwrap().len(), 2, "{all}");
    let one = json(&rain_cached(
        &["fix", "--dry-run", "--format=json", "src/fd/sub/use.rn"],
        &dir,
    ));
    let fixed = one["fixed"].as_array().unwrap();
    assert_eq!(fixed.len(), 1, "{one}");
    assert_eq!(fixed[0]["code"], "L0002", "{one}");
    assert_eq!(fixed[0]["file"], "src/fd/sub/use.rn", "{one}");
    let v = json(&rain_cached(
        &["fix", "--format=json", "src/fd/sub/use.rn"],
        &dir,
    ));
    assert_eq!(v["fixed"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["remaining"], serde_json::json!([]), "{v}");
    let used = std::fs::read_to_string(dir.join("src/fd/sub/use.rn")).unwrap();
    assert!(used.contains("Fd.boom(loud: true)"), "{used}");
    let top = std::fs::read_to_string(dir.join("src/fd.rn")).unwrap();
    assert!(top.contains("Fd.boom(true)"), "{top}");
}

/// E0405's "use `pop!`" (the one `!` method of the name called) is a fix
/// `rain fix` applies.
#[test]
fn fix_applies_bang_method() {
    let src = "a = [1, 2, 3]\nx = a.pop\nputs x\n";
    let dir = scratch("fix_applies_bang_method", &[("a.rn", src)]);
    let out = rain_cached(&["check", "a.rn"], &dir);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("fix: use `pop!` (rain fix applies this)"),
        "{err}"
    );
    let v = json(&rain_cached(&["fix", "--format=json", "a.rn"], &dir));
    assert_eq!(v["fixed"][0]["code"], "E0405", "{v}");
    let text = std::fs::read_to_string(dir.join("a.rn")).unwrap();
    assert!(text.contains("x = a.pop!\n"), "{text}");
}

/// `rain --version` names the commit the compiler was built from and its
/// date (`rain 0.1.33 (e7ad1e2 2026-11-23)`, `-dirty` after the hash when
/// tracked files had changed), or just the version outside a checkout.
#[test]
fn version_names_the_commit() {
    let out = rain(&["--version"], &repo());
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.as_bytes(), rain(&["-V"], &repo()).stdout);
    let line = text.strip_suffix('\n').unwrap();
    let Some(rest) = line.strip_prefix(concat!("rain ", env!("CARGO_PKG_VERSION"))) else {
        panic!("{line}")
    };
    if rest.is_empty() {
        return;
    }
    let inner = rest
        .strip_prefix(" (")
        .and_then(|r| r.strip_suffix(')'))
        .unwrap_or_else(|| panic!("{line}"));
    let (hash, date) = inner.split_once(' ').unwrap_or_else(|| panic!("{line}"));
    let hash = hash.strip_suffix("-dirty").unwrap_or(hash);
    assert!(
        hash.len() >= 7 && hash.chars().all(|c| c.is_ascii_hexdigit()),
        "{line}"
    );
    let d: Vec<&str> = date.split('-').collect();
    assert!(
        d.len() == 3 && d[0].len() == 4 && d[1].len() == 2 && d[2].len() == 2,
        "{line}"
    );
    // The commit's own date, so the same tree builds the same binary.
    let git = Command::new("git")
        .args(["log", "-1", "--format=%cs", hash])
        .current_dir(repo())
        .output();
    if let Ok(g) = git
        && g.status.success()
    {
        assert_eq!(String::from_utf8_lossy(&g.stdout).trim(), date, "{line}");
    }
}

/// `rain test FILE` on a file in a drop's `test/` folder loads the drop as
/// `rain test` does (the file sees the drop's namespace) and runs only that
/// file's tests.
#[test]
fn test_one_file_of_a_drop() {
    let dir = scratch(
        "test_one_file_of_a_drop",
        &[
            ("rain.yml", "name: lib1\nedition: \"2026\"\n"),
            (
                "src/lib1.rn",
                "# One.\n#\n# ```rain\n# require \"lib1\"\n#\n# Lib1.one # => 1\n# ```\nmodule Lib1\n  # One.\n  #\n  # ```rain\n  # require \"lib1\"\n  #\n  # Lib1.one # => 1\n  # ```\n  def self.one : Int64 = 1\nend\n",
            ),
            (
                "test/a_test.rn",
                "test \"one\" do\n  assert_eq(Lib1.one, 1)\nend\n",
            ),
            (
                "test/b_test.rn",
                "test \"two\" do\n  assert_eq(Lib1.one + 1, 2)\nend\n",
            ),
        ],
    );
    let out = rain_cached(&["test", "test/a_test.rn"], &dir);
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{all}");
    assert!(all.contains("1 test: 1 passed"), "{all}");
    assert!(all.contains("one") && !all.contains("two"), "{all}");
    let out = rain_cached(&["test", "b_test.rn"], &dir.join("test"));
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{all}");
    assert!(all.contains("two"), "{all}");
}

/// `rain test FOLDER` on a folder that isn't a drop's own code runs each
/// file with tests as a program of its own, and says so when there is
/// none: it printed nothing and passed.
#[test]
fn test_a_folder_of_files() {
    let passes = "def helper : Int64 = 1\n\ntest \"one\" do\n  assert_eq(helper, 1)\nend\n";
    let dir = scratch(
        "test_a_folder_of_files",
        &[
            ("rain.yml", "name: app\nedition: \"2026\"\n"),
            ("src/app.rn", "test \"the drop's\" do\n  assert true\nend\n"),
            ("checks/a.rn", passes),
            // The same names as in `a.rn`: the files don't see each other.
            (
                "checks/more/b.rn",
                "def helper : Int64 = 2\n\ntest \"two\" do\n  assert_eq(helper, 3)\nend\n",
            ),
            ("checks/no_tests.rn", "puts \"not run\"\n"),
            ("checks/corpus/c.rn", "test \"a fuzz input\" do\nend\n"),
            ("checks/inner/rain.yml", "name: inner\nedition: \"2026\"\n"),
            (
                "checks/inner/src/inner.rn",
                "test \"inner\" do\n  assert true\nend\n",
            ),
            ("broken/a.rn", passes),
            ("broken/b.rn", "test \"bad\" do\n  nope\nend\n"),
            ("plain/x.rn", "puts 1\n"),
        ],
    );
    let run = |args: &[&str], at: &Path| {
        let out = rain_cached(args, at);
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, out, err) = run(&["test", "checks"], &dir);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(out.starts_with(
        "test checks/a.rn:3 one ... ok\ntest checks/more/b.rn:3 two ... FAILED\n\n---- two (checks/more/b.rn:3) ----\n"
    ), "{out}");
    assert!(out.ends_with("\n2 tests: 1 passed, 1 failed\n"), "{out}");
    assert!(err.contains("`checks/inner` is a drop of its own"), "{err}");

    let (code, out, _) = run(&["test", "checks", "--filter", "one"], &dir);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.ends_with("\n1 test: 1 passed, 0 failed\n"), "{out}");

    // A file that doesn't compile fails the run; the others still ran.
    let (code, out, err) = run(&["test", "broken"], &dir);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(out.contains("1 test: 1 passed, 0 failed"), "{out}");
    assert!(
        err.contains("1 error; the tests in `broken/b.rn` didn't run"),
        "{err}"
    );
    let (code, out, _) = run(&["test", "broken", "--format=json"], &dir);
    assert_eq!(code, Some(1), "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["tests"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(v["diagnostics"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(v["summary"]["passed"], 1, "{out}");

    // Nothing to run is an error.
    let (code, out, err) = run(&["test", "plain"], &dir);
    assert_eq!(code, Some(1), "{out}{err}");
    assert!(err.contains("no tests found in `plain`"), "{err}");

    // The drop's own folders run the drop, as does no path at all.
    for (args, at) in [
        (&["test", "."][..], dir.clone()),
        (&["test", "src"][..], dir.clone()),
        (&["test"][..], dir.join("checks")),
    ] {
        let (code, out, err) = run(args, &at);
        assert_eq!(code, Some(0), "{args:?} {out}{err}");
        assert!(out.contains("the drop's ... ok"), "{args:?} {out}");
        assert!(out.contains("1 test: 1 passed"), "{args:?} {out}");
    }
}

/// A long `case` or `elsif` chain checks in time that grows with its
/// length: with its cube, 800 branches took 15 seconds and 2,000 minutes.
/// The errors are still found, at the end as at the start.
#[test]
fn long_chains_check_quickly() {
    let n = 2000;
    let whens: String = (0..n).map(|i| format!("  when {i} then {i}\n")).collect();
    let elsifs: String = (1..n)
        .map(|i| format!("  elsif x == {i}\n    {i}\n"))
        .collect();
    // One branch in the middle moves `s`, and one more forgets `y`.
    let moves: String = (0..n)
        .map(|i| match i {
            1000 => format!("  when {i}\n    keep(s)\n    y = {i}\n"),
            1500 => format!("  when {i} then puts \"none\"\n"),
            _ => format!("  when {i} then y = {i}\n"),
        })
        .collect();
    let dir = scratch(
        "long_chains_check_quickly",
        &[
            (
                "case.rn",
                &format!(
                    "def f(x : Int64) : Int64\n  case x\n{whens}  else 0\n  end\nend\n\nputs f(5)\n"
                ),
            ),
            (
                "elsif.rn",
                &format!(
                    "def f(x : Int64) : Int64\n  if x == 0\n    0\n{elsifs}  else\n    1\n  end\nend\n\nputs f(5)\n"
                ),
            ),
            (
                "moved.rn",
                &format!(
                    "def keep(own s : Array(Int64)) : Nil\n  puts s.size\nend\n\ndef f(x : Int64, own s : Array(Int64)) : Nil\n  case x\n{moves}  else y = 0\n  end\n  puts s.size\n  puts y\nend\n\nf(5, [1_i64])\n"
                ),
            ),
        ],
    );
    let check = |file: &str| {
        let start = std::time::Instant::now();
        let mut child = Command::new(rain_bin())
            .args(["check", file, "--format=json"])
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", dir.join(".cache"))
            .stdout(std::fs::File::create(dir.join("out.json")).unwrap())
            .spawn()
            .unwrap();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed().as_secs() > 60 {
                let _ = child.kill();
                let _ = child.wait();
                panic!("{file}: `rain check` took over a minute");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let out = std::fs::read_to_string(dir.join("out.json")).unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        v["diagnostics"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["severity"] == "error")
            .map(|d| d["code"].as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(check("case.rn"), Vec::<String>::new());
    assert_eq!(check("elsif.rn"), Vec::<String>::new());
    assert_eq!(check("moved.rn"), ["E0301", "E0302"]);
}

/// Reading standard input (`gets`, and an `Io` on descriptor 0) waits
/// through the poller, so only the reading fiber pauses: another keeps
/// ticking while a pipe that stays open has no line yet. Then the line,
/// and nil at the end.
#[test]
fn stdin_wait_pauses_only_its_fiber() {
    use std::io::Write;
    let dir = scratch(
        "stdin_wait_pauses_only_its_fiber",
        &[
            (
                "gets.rn",
                "ticks = Shared.new(Atomic(Int64).new(0))\nt = ticks.share\nspawn_detached do\n  while true\n    _ = sleep(10.milliseconds)\n    _ = t.borrow.add(1)\n  end\n  nil\nend\nline = gets\nn = ticks.borrow.get\nputs \"got #{line || \"nil\"}\"\nputs n >= 10 ? \"ticked\" : \"stalled #{n}\"\nrest = gets\nputs rest.nil? ? \"eof\" : \"more\"\n",
            ),
            (
                "pipe.rn",
                "ticks = Shared.new(Atomic(Int64).new(0))\nt = ticks.share\nspawn_detached do\n  while true\n    _ = sleep(10.milliseconds)\n    _ = t.borrow.add(1)\n  end\n  nil\nend\nio = Process::Pipe.from_descriptor(0)\nr0 = io.gets\nline = r0.is_a?(String) ? r0 : nil\nn = ticks.borrow.get\nputs \"got #{line || \"nil\"}\"\nputs n >= 10 ? \"ticked\" : \"stalled #{n}\"\nr1 = io.gets\nrest = r1.is_a?(String) ? r1 : nil\nputs rest.nil? ? \"eof\" : \"more\"\n",
            ),
        ],
    );
    for file in ["gets.rn", "pipe.rn"] {
        // Built first, so the wait below is the program's own.
        let exe = dir.join(file.trim_end_matches(".rn"));
        let built = rain_cached(&["build", file, "-o", exe.to_str().unwrap()], &dir);
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        // One thread: with more, the ticker could run on another while
        // a read blocked this one.
        let mut child = Command::new(&exe)
            .current_dir(&dir)
            .env("RAIN_THREADS", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        // Long enough for the ticker's first ticks.
        std::thread::sleep(std::time::Duration::from_millis(1000));
        input.write_all(b"hi\n").unwrap();
        input.flush().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(input);
        let out = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{file}: {stderr}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "got hi\nticked\neof\n",
            "{file}: {stderr}"
        );
    }
}

/// L0007's fix keeps the value: it puts the call in parentheses,
/// `-(1.5.abs)`, as clippy's `precedence` fix does, and `rain fix` applies
/// it; the note offers `(-1.5).abs`, which `rain fix` doesn't apply.
/// Odd methods and parenthesized calls stay as written.
#[test]
fn fix_negative_literal_call() {
    let src = "puts -1.5.abs\nputs -2.days.abs.to_seconds\nputs -2.5.round\nputs -(1.5.abs)\n";
    let dir = scratch("fix_negative_literal", &[("a.rn", src)]);
    let before = rain_cached(&["run", "a.rn"], &dir);
    assert!(before.status.success());
    let check = rain_cached(&["check", "--format=json", "a.rn"], &dir);
    let text = String::from_utf8_lossy(&check.stdout);
    assert!(text.contains("(-1.5).abs"), "the note offers it: {text}");
    let v = json(&rain_cached(&["fix", "a.rn", "--format=json"], &dir));
    assert_eq!(v["fixed"].as_array().unwrap().len(), 2, "{v}");
    assert_eq!(
        std::fs::read_to_string(dir.join("a.rn")).unwrap(),
        "puts -(1.5.abs)\nputs -(2.days.abs.to_seconds)\nputs -2.5.round\nputs -(1.5.abs)\n"
    );
    let out = rain_cached(&["run", "a.rn"], &dir);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "-1.5\n-172800\n-3.0\n-1.5\n"
    );
    assert_eq!(out.stdout, before.stdout, "the fix keeps every value");
    // Nothing is left to warn about.
    let again = json(&rain_cached(&["fix", "a.rn", "--format=json"], &dir));
    assert_eq!(again["fixed"].as_array().unwrap().len(), 0, "{again}");
}

/// L0002's fix names a positional `true` or `false`; the positional
/// arguments after it are named too, since they'd otherwise bind to the
/// wrong parameters: `pick("x", strict: true, flag)` was E0416.
#[test]
fn fix_bool_argument_names_the_arguments_after_it() {
    let src = "def pick(a : String, strict : Bool, first : Bool) : Bool\n  strict && first\nend\n\nflag = true\nputs pick(\"x\", true, flag)\nputs pick(\"x\", false, true)\n";
    let dir = scratch("fix_bool_args_after", &[("a.rn", src)]);
    let before = rain_cached(&["run", "a.rn"], &dir);
    assert!(before.status.success());
    let v = json(&rain_cached(&["fix", "a.rn", "--format=json"], &dir));
    assert!(!v["fixed"].as_array().unwrap().is_empty(), "{v}");
    assert_eq!(
        std::fs::read_to_string(dir.join("a.rn")).unwrap(),
        "def pick(a : String, strict : Bool, first : Bool) : Bool\n  strict && first\nend\n\nflag = true\nputs pick(\"x\", strict: true, first: flag)\nputs pick(\"x\", strict: false, first: true)\n"
    );
    let check = rain_cached(&["check", "a.rn"], &dir);
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );
    let after = rain_cached(&["run", "a.rn"], &dir);
    assert_eq!(after.stdout, before.stdout, "the fix keeps every value");
}

/// `rain fix` copies a variable that moved into a kept block (E0301) or a
/// borrowed parameter a kept block captures (E0305): `NAME_copy =
/// NAME.clone` before the statement, and the copy inside the block.
#[test]
fn fix_copies_what_a_kept_block_captured() {
    let main = "\
require \"http\"

def start(greeting : String) : Http::Server
  Http::Server.new { |req| Http::Response.text(\"#{greeting}!\") }
end

greeting = \"Hello\"
names = [\"a\"]
if Os.args.size < 1000
  server = Http::Server.new(max_body: 10) do |req|
    puts names.size
    Http::Response.text(\"#{greeting}, #{req.path} #{greeting.size}\")
  end
end
puts \"Serving #{greeting} #{names.size}\"
other = start(\"x\")
";
    let dir = scratch(
        "fix_kept_block",
        &[
            ("rain.yml", "name: app\nedition: \"2026\"\n"),
            ("src/main.rn", main),
        ],
    );
    let v = json(&rain_cached(&["fix", "--format=json"], &dir));
    assert_eq!(v["remaining"], serde_json::json!([]), "{v}");
    // The next round takes out the `.clone` of `greeting_copy` outside
    // `start` (L0010): a `String` kept and used again is copied anyway.
    // Inside `start`, `greeting` is only lent, so it stays.
    assert_eq!(
        std::fs::read_to_string(dir.join("src/main.rn")).unwrap(),
        "\
require \"http\"

def start(greeting : String) : Http::Server
  greeting_copy = greeting.clone
  Http::Server.new { |req| Http::Response.text(\"#{greeting_copy}!\") }
end

greeting = \"Hello\"
names = [\"a\"]
if Os.args.size < 1000
  greeting_copy = greeting
  names_copy = names.clone
  server = Http::Server.new(max_body: 10) do |req|
    puts names_copy.size
    Http::Response.text(\"#{greeting_copy}, #{req.path} #{greeting_copy.size}\")
  end
end
puts \"Serving #{greeting} #{names.size}\"
other = start(\"x\")
"
    );
    assert!(rain_cached(&["check"], &dir).status.success());
}

/// `rain fix` edits only the drop it fixes: a fix in a path dependency is
/// reported, not applied (security review 2026-10-30).
#[test]
fn fix_leaves_dependencies_alone() {
    let dep = "require \"./h.rn\"\n\ndef go : Int64 = helper\n";
    let dir = scratch(
        "fix_dependencies",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  dep:\n    path: ../dep\n",
            ),
            ("app/src/main.rn", "require \"dep\"\nputs Dep.go\n"),
            ("dep/rain.yml", "name: dep\nedition: \"2026\"\n"),
            ("dep/src/dep.rn", dep),
            ("dep/src/h.rn", "def helper : Int64 = 1\n"),
        ],
    );
    let out = rain_cached(&["fix"], &dir.join("app"));
    assert!(!out.status.success());
    assert_eq!(
        std::fs::read_to_string(dir.join("dep/src/dep.rn")).unwrap(),
        dep
    );
}

/// `--affected` tells a one-line function's body from its signature: only
/// the tests that reach the edited one run (every test used to).
#[test]
fn affected_tests_of_one_line_functions() {
    let dir = scratch(
        "affected_one_line",
        &[
            ("rain.yml", "name: app\nedition: \"2026\"\n"),
            (
                "src/app.rn",
                "def tax(n : Int64) : Int64 = n * 2\n\ndef total(n : Int64, by : Int64 = 1) : Int64 = tax(n) + by\n\ndef greet(name : String) : String = \"hi \" + name\n\ntest \"tax\" do\n  assert(tax(1) > 0)\nend\n\ntest \"total\" do\n  assert(total(1) > 0)\nend\n\ntest \"greet\" do\n  assert(greet(\"a\").includes?(\"hi a\"))\nend\n",
            ),
        ],
    );
    let run = |args: &[&str]| -> Vec<String> {
        let v = json(&rain_cached(args, &dir));
        v["tests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                assert_eq!(t["passed"], true, "{v}");
                t["name"].as_str().unwrap().to_string()
            })
            .collect()
    };
    let file = dir.join("src/app.rn");
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&file).unwrap();
        assert!(t.contains(from), "{from}");
        std::fs::write(&file, t.replacen(from, to, 1)).unwrap();
    };
    let affected = ["test", "--affected", "--format=json"];
    assert_eq!(run(&["test", "--format=json"]), ["tax", "total", "greet"]);
    edit("n * 2", "n * 3");
    assert_eq!(run(&affected), ["tax", "total"]);
    edit("\"hi \" + name", "\"hi \" + name + \"!\"");
    assert_eq!(run(&affected), ["greet"]);
    // A default is part of the signature: every test may depend on it.
    edit("by : Int64 = 1", "by : Int64 = 2");
    assert_eq!(run(&affected), ["tax", "total", "greet"]);
    assert_eq!(run(&affected), [""; 0]);
}

/// Doc tests: examples in doc comments run, `# => value` checks the value,
/// and failures and errors point at the comment. `--affected` runs only
/// tests that are new, failed, or reach changed code.
#[test]
fn doc_tests_and_affected() {
    let lib = "\
# Doubles a number.
#
# ```rain
# double(2) # => 4
# xs = [double(1), double(5)]
# xs # => [2, 10]
# ```
def double(n : Int64) : Int64
  n * 2
end

def name : String = \"rain\"

test \"name\" do
  assert_eq(name, \"rain\")
end
";
    let dir = scratch(
        "doc_tests",
        &[
            ("rain.yml", "name: app\nedition: \"2026\"\n"),
            ("src/main.rn", "require \"./lib\"\n\nputs double(1)\n"),
            ("src/lib.rn", lib),
        ],
    );
    let run = |args: &[&str]| json(&rain_cached(args, &dir));
    let names = |v: &serde_json::Value| -> Vec<(String, bool)> {
        v["tests"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| {
                (
                    t["name"].as_str().unwrap().to_string(),
                    t["passed"].as_bool().unwrap(),
                )
            })
            .collect()
    };
    let v = run(&["test", "--format=json"]);
    assert_eq!(
        names(&v),
        [
            ("name".to_string(), true),
            ("doc: double (src/lib.rn:3)".to_string(), true)
        ],
        "{v}"
    );
    assert_eq!(v["tests"][1]["file"], "src/lib.rn");
    // Nothing changed: nothing to run.
    let v = run(&["test", "--affected", "--format=json"]);
    assert_eq!(names(&v), []);
    assert_eq!(v["summary"]["skipped"], 2);
    // A wrong expectation fails at its line, and only the doc test runs.
    let file = dir.join("src/lib.rn");
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&file).unwrap();
        assert!(t.contains(from), "{from}");
        std::fs::write(&file, t.replacen(from, to, 1)).unwrap();
    };
    edit("# => [2, 10]", "# => [2, 11]");
    let v = run(&["test", "--affected", "--format=json"]);
    assert_eq!(
        names(&v),
        [("doc: double (src/lib.rn:3)".to_string(), false)],
        "{v}"
    );
    let panic = &v["tests"][0]["panic"];
    assert_eq!(
        panic["message"],
        "doc example: expected `[2, 11]`, got `[2, 10]`"
    );
    assert_eq!(
        (
            panic["span"]["file"].as_str(),
            panic["span"]["line"].as_u64()
        ),
        (Some("src/lib.rn"), Some(6))
    );
    // It failed, so it runs again; a change to `name` reruns its test too.
    edit("# => [2, 11]", "# => [2, 10]");
    edit("\"rain\"\n\ntest", "\"r\" + \"ain\"\n\ntest");
    let v = run(&["test", "--affected", "--format=json"]);
    assert_eq!(
        names(&v),
        [
            ("name".to_string(), true),
            ("doc: double (src/lib.rn:3)".to_string(), true)
        ],
        "{v}"
    );
    // An example that doesn't check is an error at the comment.
    edit("# double(2) # => 4", "# double(\"2\") # => 4");
    let v = run(&["test", "--format=json"]);
    let d = &v["diagnostics"][0];
    assert_eq!(d["code"], "E0403", "{v}");
    assert_eq!(
        (d["span"]["file"].as_str(), d["span"]["line"].as_u64()),
        (Some("src/lib.rn"), Some(4))
    );
}

/// `rain run` becomes the program it built (`exec`), so killing it stops
/// the program: a server's port is free again afterwards, as when the
/// interpreter ran it in `rain run`'s own process.
#[test]
fn killing_rain_run_stops_the_program() {
    let port = tmp::free_port();
    let src = format!(
        "require \"http\"\n\nserver = Http::Server.new(->(req : Http::Request) {{ Http::Response.text(\"up\") }})\n_ = server.listen({port})\n"
    );
    let dir = scratch("run_killed", &[("serve.rn", &src)]);
    let mut child = Command::new(rain_bin())
        .args(["run", "serve.rn"])
        .current_dir(&dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(http_get(port), "up");
    child.kill().unwrap();
    child.wait().unwrap();
    std::net::TcpListener::bind(("127.0.0.1", port)).expect("the server is gone");
}

/// Examples on operators run too: those whose names start with `<` or `=`
/// were left out without a word.
#[test]
fn doc_examples_on_operators_run() {
    let mut lib = String::from("struct Pt\n  getter x : Int64\n");
    for op in ["==", "<=>", "<", "<=", "<<", ">", "+", "[]"] {
        lib.push_str(&format!(
            "\n  # Example.\n  #\n  # ```rain\n  # 1 + 1 # => 2\n  # ```\n  def {op}(other : Int64) : Bool = @x == other\n"
        ));
    }
    lib.push_str("end\n");
    let dir = scratch(
        "doc_operators",
        &[
            ("rain.yml", "name: pts\nedition: \"2026\"\n"),
            ("src/pts.rn", &lib),
        ],
    );
    let v = json(&rain(&["test", "--format=json"], &dir));
    let names: Vec<&str> = v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().split(' ').nth(1).unwrap())
        .collect();
    assert_eq!(names, ["==", "<=>", "<", "<=", "<<", ">", "+", "[]"], "{v}");
    assert_eq!(v["summary"]["passed"], 8, "{v}");
}

/// A doc example's `# => value` compares the value's `inspect`: a type
/// without one fails the example, saying what to add. (The interpreter
/// rendered such values itself.)
#[test]
fn doc_examples_compare_inspect() {
    let lib = "\
# A point.
#
# ```rain
# Pt.new(x: 1) # => Pt(x: 1)
# ```
struct Pt
  getter x : Int64
end

# A point that shows itself.
#
# ```rain
# Shown.new(x: 1) # => Shown(x: 1)
# ```
@[Derive(Debug)]
struct Shown
  getter x : Int64
end
";
    let dir = scratch(
        "doc_inspect",
        &[
            ("rain.yml", "name: pts\nedition: \"2026\"\n"),
            ("src/pts.rn", lib),
        ],
    );
    let v = json(&rain(&["test", "--format=json"], &dir));
    assert_eq!(v["summary"]["passed"], 1, "{v}");
    assert_eq!(v["summary"]["failed"], 1, "{v}");
    let failed = v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["passed"] == false)
        .unwrap();
    assert_eq!(failed["name"], "doc: Pt (src/pts.rn:3)", "{v}");
    assert_eq!(
        failed["panic"]["message"],
        "doc example: `# => Pt(x: 1)` compares the value's `inspect`, and its type has none (add `@[Derive(Debug)]`)"
    );
}

/// `rain dev`'s fast path (an edit only inside bodies): what runs after
/// each swap is what a full rebuild would run, panics point at today's
/// lines, and an edit with errors keeps the old code.
#[test]
fn dev_fast_path() {
    let lib = "\
def greet(n : Int64) : String
  \"hello #{n}\"
end

def each_twice(& : Int64 -> Int64) : Int64
  yield(1) + yield(2)
end

def count(xs : Array(T)) : Int64 forall T
  xs.size
end

def report(n : Int64) : String
  \"#{greet(n)} #{each_twice { |x| x * 10 }}\"
end

def boom(i : Int64)
  if i == -1
    puts 1 // (i - i)
  end
end

# Checked again on every edit (it embeds), and makes a proc: an unchanged
# proc isn't swapped (lowering only some functions numbers procs anew).
def adder : Int64 -> Int64
  n = embed_text(\"data.txt\").size
  ->(x : Int64) { x + n }
end
";
    let main = "\
require \"./lib\"

i = 0
while i < 100000
  puts report(i)
  _ = sleep(20.milliseconds)
  i += 1
  boom(i)
end
";
    let dir = scratch(
        "dev_fast_path",
        &[
            ("rain.yml", MANIFEST),
            ("src/main.rn", main),
            ("src/lib.rn", lib),
            ("src/data.txt", "abc"),
        ],
    );
    let file = dir.join("src/lib.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev"])
        .current_dir(&dir)
        .env("RAIN_TIMINGS", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let stdout = child.stdout.take().unwrap();
        let out = std::sync::Arc::clone(&out);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = out.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&file).unwrap();
        assert!(t.contains(from), "{from}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, t.replacen(from, to, 1)).unwrap();
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut at = wait_for_build(&log, 0);
        wait_for(&out, "hello 0 30\n", 0);
        let o = out.lock().unwrap().len();
        // A body in another file.
        edit("\"hello #{n}\"", "\"hi #{n}\"");
        at = wait_for(&log, "rain dev: swapped 1 function (greet)", at);
        let o = wait_for(&out, " 30\n", wait_for(&out, "hi ", o));
        // A yielding method's body: its callers run the new code too.
        edit("yield(1) + yield(2)", "yield(1) + yield(2) + yield(3)");
        at = wait_for(&log, "rain dev: swapped", at);
        let o = wait_for(&out, " 60\n", o);
        // A body newly calls generic code.
        edit("  \"#{greet(n)}", "  \"#{count([n, n])} #{greet(n)}");
        at = wait_for(&log, "rain dev: swapped", at);
        let o = wait_for(&out, "\n2 hi ", o);
        // An edit with errors keeps the old code; fixing it swaps.
        edit("\"hi #{n}\"", "\"hi #{n + \"x\"}\"");
        at = wait_for(&log, "the old code keeps running", at);
        edit("\"hi #{n + \"x\"}\"", "\"hey #{n}\"");
        at = wait_for(&log, "rain dev: swapped", at);
        wait_for(&out, "\n2 hey ", o);
        // A body above `boom` grows: `boom` moves. Then `boom` panics, at
        // its line as it is now.
        edit("  xs.size\n", "  # one\n  # two\n  xs.size\n");
        // Only positions changed (they're updated all the same).
        at = wait_for(&log, "rain dev: no code changed", at);
        edit("if i == -1", "if i > 0");
        let at = wait_for(&log, "panic[R0103]", at);
        let text = std::fs::read_to_string(&file).unwrap();
        let line = text
            .lines()
            .position(|l| l.contains("1 // (i - i)"))
            .unwrap()
            + 1;
        wait_for(&log, &format!("src/lib.rn:{line}:"), at);
        // Every swap took the fast path: only the edited functions.
        let s = log.lock().unwrap().clone();
        let after = &s[s.find("rain dev: running").unwrap()..];
        assert!(
            !after.contains("timing: signatures"),
            "a full build ran:\n{s}"
        );
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// A program with a method named `main`: `rain dev` runs the statements
/// outside it, and an edit to either body swaps that body only.
#[test]
fn dev_method_named_main() {
    let src = "\
def main(n : Int64) : String
  \"method #{n}\"
end

def main : Nil
  puts \"plain\"
end

i = 0
while i < 100000
  main
  puts \"loop #{main(i)}\"
  _ = sleep(20.milliseconds)
  i += 1
end
";
    let dir = scratch("dev_method_named_main", &[("main.rn", src)]);
    let file = dir.join("main.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev", "main.rn"])
        .current_dir(&dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let stdout = child.stdout.take().unwrap();
        let out = std::sync::Arc::clone(&out);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = out.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&file).unwrap();
        assert!(t.contains(from), "{from}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, t.replacen(from, to, 1)).unwrap();
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let at = wait_for_build(&log, 0);
        let o = wait_for(&out, "plain\nloop method 0\n", 0);
        edit("puts \"plain\"", "puts \"edited\"");
        wait_for(&log, "rain dev: swapped 1 function (main)", at);
        // The loop goes on where it was: the program didn't restart.
        wait_for(&out, "edited\nloop method ", o);
        let s = out.lock().unwrap().clone();
        assert_eq!(s.matches("loop method 0\n").count(), 1, "{s}");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

/// `rain dev`'s two ways of checking an edit report the same ownership
/// errors: an edit inside a body takes the fast path, and a comment added
/// between definitions then makes a full build, which reuses the
/// ownership results of the unchanged functions from the check cache.
#[test]
fn dev_paths_report_the_same_ownership_errors() {
    let lib = "\
def kept(n : Int64) : Array(String)
  name = [\"n\" * n]
  other = name
  other
end

def size_of(n : Int64) : Int64
  kept(n).size
end
";
    let main = "\
require \"./lib\"

i = 0
while i < 100000
  puts size_of(2)
  _ = sleep(20.milliseconds)
  i += 1
end
";
    let dir = scratch(
        "dev_paths_ownership",
        &[
            ("rain.yml", MANIFEST),
            ("src/main.rn", main),
            ("src/lib.rn", lib),
        ],
    );
    let file = dir.join("src/lib.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev"])
        .current_dir(&dir)
        .env("RAIN_TIMINGS", "1")
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&file).unwrap();
        assert!(t.contains(from), "{from}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, t.replacen(from, to, 1)).unwrap();
    };
    // The error's lines as `rain dev` printed them, from `at`.
    let error_at = |at: usize| -> String {
        let s = log.lock().unwrap();
        let from = s[at..].find("error[E0301]").map(|i| at + i).unwrap();
        s[from..]
            .lines()
            .take_while(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut at = wait_for_build(&log, 0);
        // A body edit: the fast path finds the move.
        edit("  other = name\n  other\n", "  other = name\n  name\n");
        let fast_at = wait_for(&log, "error[E0301]", at) - "error[E0301]".len();
        at = wait_for(&log, "the old code keeps running", fast_at);
        let fast = error_at(fast_at);
        // A comment between definitions: a full build, with the cache.
        edit("def size_of", "# sizes\ndef size_of");
        let full_at = wait_for(&log, "error[E0301]", at) - "error[E0301]".len();
        let full = error_at(full_at);
        let s = log.lock().unwrap().clone();
        assert!(
            s[at..full_at].contains("timing: signatures"),
            "no full build ran:\n{s}"
        );
        assert!(
            s[at..].contains("timing: ownership reused"),
            "the full build didn't use the check cache:\n{s}"
        );
        // The comment moved the line down by one.
        assert_eq!(
            fast.replace("src/lib.rn:4:", "src/lib.rn:L:"),
            full.replace("src/lib.rn:4:", "src/lib.rn:L:"),
            "{s}"
        );
        assert!(fast.contains("used after being moved"), "{fast}");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn test_folder_sees_public_api() {
    let dir = scratch(
        "test_folder",
        &[
            ("rain.yml", "name: calc\nedition: 2026\n"),
            (
                "src/calc.rn",
                "# Adds.\ndef add(a : Int64, b : Int64) : Int64 = a + b\n\nprivate def secret : Int64 = 42\n",
            ),
            (
                "test/add_test.rn",
                "require \"./helper\"\n\ntest \"adds\" do\n  assert_eq(Calc.add(1, 2), three)\nend\n",
            ),
            ("test/helper.rn", "def three : Int64 = 3\n"),
            ("test/corpus/x/1", "not code"),
        ],
    );
    let out = rain(&["test", "--format=json"], &dir);
    let v = json(&out);
    assert_eq!(v["summary"]["passed"], 1, "{v}");
    assert_eq!(v["tests"][0]["file"], "test/add_test.rn");
    // Private names stay private.
    std::fs::write(
        dir.join("test/helper.rn"),
        "def three : Int64 = Calc.secret - 39\n",
    )
    .unwrap();
    let out = rain(&["test", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0412"]);
}

/// `property` blocks: 100 generated cases, a failing one shrunk to the
/// smallest inputs and printed; `--seed` picks other cases.
#[test]
fn property_tests_shrink() {
    let dir = scratch(
        "property_tests",
        &[(
            "p.rn",
            "property \"sums stay small\" do |n : Int64, m : Int64|\n  n + m < 100\nend\n\nproperty \"reverse twice\" do |a : Array(Int32)|\n  a.reverse.reverse == a\nend\n",
        )],
    );
    let out = rain(&["test", "p.rn", "--format=json"], &dir);
    let v = json(&out);
    assert_eq!(v["summary"]["passed"], 1, "{v}");
    assert_eq!(v["summary"]["failed"], 1, "{v}");
    let failed = v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["passed"] == false)
        .unwrap();
    let output = failed["output"].as_str().unwrap();
    assert!(output.contains("  n = 100\n  m = 0\n"), "{output}");
    assert!(output.contains("(seed 0)"), "{output}");
    let out = rain(&["test", "p.rn", "--seed", "7", "--format=json"], &dir);
    let v = json(&out);
    let text = v.to_string();
    assert!(text.contains("(seed 7)"), "{text}");
}

/// `fuzz` blocks: `--fuzz` finds a panicking input and saves it to
/// test/corpus/NAME/, and a plain `rain test` runs saved inputs again.
#[test]
fn fuzz_saves_and_reruns_inputs() {
    let dir = scratch(
        "fuzz_tests",
        &[(
            "f.rn",
            "fuzz \"no zero bytes\" do |data : Array(UInt8)|\n  assert(!data.includes?(0_u8))\nend\n",
        )],
    );
    let out = rain(&["test", "f.rn", "--format=json"], &dir);
    assert_eq!(json(&out)["summary"]["passed"], 1);
    let out = rain(&["test", "f.rn", "--fuzz", "5", "--format=json"], &dir);
    let v = json(&out);
    assert_eq!(v["summary"]["failed"], 1, "{v}");
    let saved: Vec<_> = std::fs::read_dir(dir.join("test/corpus/no_zero_bytes"))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(saved.len(), 1);
    assert_eq!(std::fs::read(saved[0].path()).unwrap(), vec![0u8]);
    let out = rain(&["test", "f.rn", "--format=json"], &dir);
    assert_eq!(json(&out)["summary"]["failed"], 1);
}

/// Runs `git` in `dir`, failing the test if it fails.
fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A drop inside a git dependency's repository, which that dependency names
/// with `path:`, isn't in rain.lock: its path is in this computer's cache.
#[test]
fn a_git_dependencys_own_path_dependency_is_not_locked() {
    let base = scratch(
        "git_nested_path",
        &[
            (
                "greeter/rain.yml",
                "name: greeter\nedition: 2026\ndependencies:\n  words:\n    path: words\n",
            ),
            (
                "greeter/src/greeter.rn",
                "require \"words\"\n\n# Says hello.\ndef hello : String = Words.hi\n",
            ),
            ("greeter/words/rain.yml", "name: words\nedition: 2026\n"),
            (
                "greeter/words/src/words.rn",
                "# A greeting.\ndef hi : String = \"hi\"\n",
            ),
            (
                "app/src/main.rn",
                "require \"greeter\"\n\nputs Greeter.hello\n",
            ),
        ],
    );
    let upstream = base.join("greeter");
    git(&upstream, &["init", "-q", "-b", "main"]);
    git(&upstream, &["add", "-A"]);
    git(&upstream, &["commit", "-qm", "one"]);
    let app = base.join("app");
    std::fs::write(
        app.join("rain.yml"),
        format!(
            "name: app\nedition: 2026\ndependencies:\n  greeter:\n    git: file://{}\n",
            upstream.display()
        ),
    )
    .unwrap();
    for cache in ["cache", "another-computers-cache"] {
        let out = Command::new(rain_bin())
            .args(["run", "."])
            .current_dir(&app)
            .env("RAIN_CACHE_DIR", base.join(cache))
            .env_remove("RAIN_OFFLINE")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "hi\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let lock = std::fs::read_to_string(app.join("rain.lock")).unwrap();
        assert!(
            lock.contains("greeter:") && !lock.contains("words"),
            "{lock}"
        );
    }
}

/// Git dependencies: fetched into the cache, locked in rain.lock (commit
/// and hash), kept at the locked commit until `rain update`, and checked
/// against the hash.
#[test]
fn git_dependencies_lock_and_update() {
    let base = scratch(
        "git_deps",
        &[
            ("greeter/rain.yml", "name: greeter\nedition: 2026\n"),
            (
                "greeter/src/greeter.rn",
                "# Says hello.\ndef hello(name : String) : String = \"Hello, #{name}!\"\n",
            ),
            (
                "app/src/main.rn",
                "require \"greeter\"\n\nputs Greeter.hello(\"Ann\")\n",
            ),
        ],
    );
    let upstream = base.join("greeter");
    git(&upstream, &["init", "-q", "-b", "main"]);
    git(&upstream, &["add", "-A"]);
    git(&upstream, &["commit", "-qm", "one"]);
    let app = base.join("app");
    std::fs::write(
        app.join("rain.yml"),
        format!(
            "name: app\nedition: 2026\ndependencies:\n  greeter:\n    git: file://{}\n    branch: main\n",
            upstream.display()
        ),
    )
    .unwrap();
    let cache = base.join("cache");
    let run = |args: &[&str]| {
        Command::new(rain_bin())
            .args(args)
            .current_dir(&app)
            .env("RAIN_CACHE_DIR", &cache)
            .env_remove("RAIN_OFFLINE")
            .output()
            .unwrap()
    };
    let out = run(&["run", "."]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Hello, Ann!\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lock = std::fs::read_to_string(app.join("rain.lock")).unwrap();
    assert!(
        lock.contains("commit: ")
            && lock.contains("sha256: ")
            && lock.contains("pin: \"branch main\""),
        "{lock}"
    );
    // A new upstream commit isn't used until `rain update`.
    std::fs::write(
        upstream.join("src/greeter.rn"),
        "# Says hello.\ndef hello(name : String) : String = \"Hi, #{name}!\"\n",
    )
    .unwrap();
    git(&upstream, &["commit", "-qam", "two"]);
    let out = run(&["run", "."]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Hello, Ann!\n");
    let out = run(&["update"]);
    assert!(
        String::from_utf8_lossy(&out.stdout).starts_with("updated greeter: "),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(&["run", "."]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Hi, Ann!\n");
    let out = run(&["update", "greeter"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "rain.lock is up to date\n"
    );
    // A lockfile whose hash doesn't match is an error.
    let lock = std::fs::read_to_string(app.join("rain.lock")).unwrap();
    let start = lock.find("sha256: ").unwrap() + 8;
    let mut bad = lock.clone();
    bad.replace_range(start..start + 4, "0000");
    std::fs::write(app.join("rain.lock"), bad).unwrap();
    let out = run(&["check", "--format=json"]);
    assert_eq!(codes(&out), ["E0808"]);
    // A missing tag can't be fetched.
    std::fs::write(app.join("rain.lock"), lock).unwrap();
    std::fs::write(
        app.join("rain.yml"),
        format!(
            "name: app\nedition: 2026\ndependencies:\n  greeter:\n    git: file://{}\n    tag: v9\n",
            upstream.display()
        ),
    )
    .unwrap();
    let out = run(&["check", "--format=json"]);
    assert_eq!(codes(&out), ["E0807"]);
}

/// A folder holding a `git` that logs each run to `log` and then runs the
/// real one, to put first on PATH.
fn git_shim(dir: &Path, log: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let real = Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap().trim().to_string();
    assert!(!real.is_empty(), "no git on PATH");
    let shim = dir.join("shim");
    std::fs::create_dir_all(&shim).unwrap();
    let script = shim.join("git");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nexec '{real}' \"$@\"\n",
            log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    shim
}

/// Offline (`RAIN_OFFLINE=1` or `--offline`): only rain.lock
/// and the cache are used. A git dependency that isn't cached is E0807
/// saying to run `rain update`, and git never runs (a logging `git` first
/// on PATH shows it); a cached one works with its repository gone.
#[test]
fn offline_uses_only_the_lock_and_the_cache() {
    let base = scratch(
        "git_offline",
        &[
            ("greeter/rain.yml", "name: greeter\nedition: 2026\n"),
            (
                "greeter/src/greeter.rn",
                "# Says hello.\ndef hello(name : String) : String = \"Hello, #{name}!\"\n",
            ),
            (
                "app/src/main.rn",
                "require \"greeter\"\n\nputs Greeter.hello(\"Ann\")\n",
            ),
        ],
    );
    let upstream = base.join("greeter");
    git(&upstream, &["init", "-q", "-b", "main"]);
    git(&upstream, &["add", "-A"]);
    git(&upstream, &["commit", "-qm", "one"]);
    git(&base, &["clone", "-q", "--bare", "greeter", "greeter.git"]);
    let bare = base.join("greeter.git");
    let app = base.join("app");
    std::fs::write(
        app.join("rain.yml"),
        format!(
            "name: app\nedition: 2026\ndependencies:\n  greeter:\n    git: file://{}\n    branch: main\n",
            bare.display()
        ),
    )
    .unwrap();
    let cache = base.join("cache");
    let log = base.join("git.log");
    let shim = git_shim(&base, &log);
    let path = format!(
        "{}:{}",
        shim.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let run = |args: &[&str], offline: Option<&str>| {
        let mut c = Command::new(rain_bin());
        c.args(args)
            .current_dir(&app)
            .env("RAIN_CACHE_DIR", &cache)
            .env("PATH", &path)
            .env_remove("RAIN_OFFLINE");
        if let Some(v) = offline {
            c.env("RAIN_OFFLINE", v);
        }
        c.output().unwrap()
    };
    let ran_git = || {
        let ran = log.exists();
        let _ = std::fs::remove_file(&log);
        ran
    };
    let offline_error = |out: &Output, what: &str| {
        let v = json(out);
        let d = &v["diagnostics"][0];
        assert_eq!(codes(out), ["E0807"], "{v}");
        let message = d["message"].as_str().unwrap();
        assert!(
            message.contains(what) && message.contains("RAIN_OFFLINE is set"),
            "{v}"
        );
        assert!(d["help"].as_str().unwrap().contains("rain update"), "{v}");
        assert!(!out.status.success());
    };

    // Nothing cached: an error, and git never ran.
    let out = run(&["check", "--format=json"], Some("1"));
    offline_error(&out, "isn't locked in rain.lock");
    assert!(!ran_git(), "git ran offline");
    assert!(!cache.join("git").exists());
    // `--offline` and any value but empty or 0 are the same.
    let out = run(&["check", "--offline", "--format=json"], None);
    offline_error(&out, "isn't locked in rain.lock");
    let out = run(&["check", "--format=json"], Some("true"));
    offline_error(&out, "isn't locked in rain.lock");
    assert!(!ran_git(), "git ran offline");
    // `rain update` exists to fetch.
    let out = run(&["update"], Some("1"));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("RAIN_OFFLINE"));
    assert!(!ran_git(), "git ran offline");

    // Fetched once (here RAIN_OFFLINE=0 is off)...
    let out = run(&["check", "--format=json"], Some("0"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(ran_git());
    // ...it builds offline with the repository gone.
    std::fs::rename(&bare, base.join("moved.git")).unwrap();
    let out = run(&["run", "."], Some("1"));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Hello, Ann!\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!ran_git(), "git ran for a cached checkout");
    // A checkout that's gone comes again from the cached clone.
    std::fs::remove_dir_all(cache.join("git/checkouts")).unwrap();
    let out = run(&["check", "--format=json"], Some("1"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(ran_git());
    // A locked commit that isn't cached at all is an error.
    std::fs::remove_dir_all(cache.join("git")).unwrap();
    let out = run(&["check", "--format=json"], Some("1"));
    offline_error(&out, "isn't in the cache");
    assert!(!ran_git(), "git ran offline");
}

/// The doc-example lint: a library drop's public declarations need a
/// ```rain example (L0004); private ones and programs don't.
#[test]
fn doc_example_lint() {
    let lib = "# Adds.\n#\n# ```rain\n# Calc.add(1, 2) # => 3\n# ```\ndef add(a : Int64, b : Int64) : Int64 = a + b\n\n# Subtracts.\ndef sub(a : Int64, b : Int64) : Int64 = a - b\n\nprivate def secret : Int64 = 1\n";
    let dir = scratch(
        "doc_lint",
        &[
            ("rain.yml", "name: calc\nedition: 2026\n"),
            ("src/calc.rn", lib),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["L0004"]);
    assert!(out.status.success());
    let dir = scratch(
        "doc_lint_program",
        &[
            ("rain.yml", "name: calc\nedition: 2026\n"),
            ("src/main.rn", lib),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert!(codes(&out).is_empty());
}

/// `doc_examples: false` in rain.yml turns the doc-example lint (L0004)
/// off for a library drop; the rest is checked as before, and a value
/// other than `true` or `false` is a manifest error.
#[test]
fn doc_examples_switch() {
    let lib = "# Adds.\ndef add(a : Int64, b : Int64) : Int64 = a + b\n";
    let with = |name: &str, manifest: &str, body: &str| {
        scratch(name, &[("rain.yml", manifest), ("src/calc.rn", body)])
    };
    let dir = with("doc_examples_default", "name: calc\nedition: 2026\n", lib);
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["L0004"]);
    let dir = with(
        "doc_examples_true",
        "name: calc\nedition: 2026\ndoc_examples: true\n",
        lib,
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["L0004"]);
    let dir = with(
        "doc_examples_off",
        "name: calc\nedition: 2026\ndoc_examples: false\n",
        lib,
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert!(
        codes(&out).is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(out.status.success());
    let out = rain(&["check"], &dir);
    assert!(!String::from_utf8_lossy(&out.stderr).contains("L0004"));
    // Everything else is still checked.
    let dir = with(
        "doc_examples_off_error",
        "name: calc\nedition: 2026\ndoc_examples: false\n",
        "# Adds.\ndef add(a : Int64, b : Int64) : Int64 = a + nope\n",
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert!(!codes(&out).is_empty());
    assert!(!codes(&out).contains(&"L0004".to_string()));
    assert!(!out.status.success());
    // A value other than true or false is a manifest error.
    let dir = with(
        "doc_examples_bad",
        "name: calc\nedition: 2026\ndoc_examples: no\n",
        lib,
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert_eq!(codes(&out), ["E0802"]);
    let d = &json(&out)["diagnostics"][0];
    assert_eq!(
        d["message"],
        "expected `true` or `false` for `doc_examples`, found `no`"
    );
    assert!(!out.status.success());
}

/// `rain test` runs the drop's own `test/` folder even when a path
/// dependency, loaded while the drop is, has one too (found with the
/// `crypto` drop of a web framework, nested in its folder).
#[test]
fn test_folder_of_the_drop_not_its_dependency() {
    let dir = scratch(
        "test_folder_with_dependency",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  helper:\n    path: helper\n",
            ),
            (
                "app/src/app.rn",
                "require \"helper\"\n\ndef double(n : Int64) : Int64 = Helper.twice(n)\n",
            ),
            (
                "app/test/app_test.rn",
                "test \"app's own test\" do\n  assert_eq(App.double(2), 4)\nend\n",
            ),
            ("app/helper/rain.yml", "name: helper\nedition: \"2026\"\n"),
            (
                "app/helper/src/helper.rn",
                "def twice(n : Int64) : Int64 = n * 2\n",
            ),
            (
                "app/helper/test/helper_test.rn",
                "test \"helper's test\" do\n  assert_eq(Helper.twice(3), 6)\nend\n",
            ),
        ],
    );
    let out = rain(&["test"], &dir.join("app"));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(text.contains("app's own test ... ok"), "{text}");
    assert!(!text.contains("helper's test"), "{text}");
}

/// `rain query embeds` lists each call and what it matched, without
/// checking the program.
#[test]
fn query_embeds_lists_matches() {
    let dir = scratch(
        "query_embeds",
        &[
            ("app/rain.yml", "name: app\nedition: \"2026\"\n"),
            (
                "app/src/app.rn",
                "PUBLIC = embed(\"../public/**\")\nSQL = embed_text(\"schema.sql\")\nputs PUBLIC.size\n",
            ),
            ("app/src/schema.sql", "CREATE TABLE t (id INTEGER);\n"),
            ("app/public/css/site.css", "p {}\n"),
            ("app/public/logo.svg", "<svg/>\n"),
            ("app/public/.hidden", "no\n"),
        ],
    );
    let out = rain(&["query", "embeds", "--format=json"], &dir.join("app"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let calls = v["embeds"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    let keys: Vec<&str> = calls[0]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["css/site.css", "logo.svg"]);
    assert_eq!(calls[0]["files"][0]["id"], "app/public/css/site.css");
    assert_eq!(calls[1]["call"], "embed_text");
    assert_eq!(calls[1]["files"][0]["key"], "schema.sql");
}

/// The compression drops' C calls (zlib, libzstd) only compute, so a drop
/// that lists no capabilities may use them; `rain audit` still lists the
/// C imports.
#[test]
fn compression_needs_no_capability() {
    let dir = scratch(
        "compression_caps",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ncapabilities: []\n",
            ),
            (
                "src/main.rn",
                "require \"compress\"\n\npacked = Compress::Gzip.compress_string(\"hello\")\nputs Compress::Gzip.decompress_string(packed)\n",
            ),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(codes(&out).is_empty(), "{:?}", codes(&out));
    let run = rain(&["run", "src/main.rn"], &dir);
    assert_eq!(String::from_utf8_lossy(&run.stdout), "hello\n");
}

/// `Math` and the float methods behind it are intrinsics: LLVM's, or the C
/// math library's functions called without a `lib` block, so a drop that
/// lists no capabilities may use them, and `rain audit` lists no C import
/// or `unsafe` for them (SPEC §12: the standard library's code counts as
/// its caller's).
#[test]
fn math_needs_no_capability() {
    let dir = scratch(
        "math_caps",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ncapabilities: []\n",
            ),
            (
                "src/main.rn",
                "puts Math.cbrt(-27.0).round(6)\nputs Math.gamma(5.0).round(6)\nputs 3.0_f32.hypot(4.0_f32)\nputs Math.besselj0(0.0)\n",
            ),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(codes(&out).is_empty(), "{:?}", codes(&out));
    let run = rain(&["run", "src/main.rn"], &dir);
    assert_eq!(
        String::from_utf8_lossy(&run.stdout),
        "-3.0\n24.0\n5.0\n1.0\n"
    );
    let audit = rain(&["audit"], &dir);
    let text = String::from_utf8_lossy(&audit.stdout);
    assert!(audit.status.success(), "{text}");
    for word in ["cbrt", "tgamma", "hypotf", "j0", "ffi"] {
        assert!(!text.contains(word), "{word} in:\n{text}");
    }
}

/// The crypto drop's C calls (OpenSSL's AES-GCM and PBKDF2) only compute,
/// as compression's do, so a drop that lists no capabilities may use them
/// and bcrypt.
#[test]
fn crypto_needs_no_capability() {
    let dir = scratch(
        "crypto_caps",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ncapabilities: []\n",
            ),
            (
                "src/main.rn",
                "require \"crypto\"\nrequire \"digest\"\n\nkey = Crypto::Aes256Gcm.from_key(Crypto::Aes256Gcm.random_key)\nif key.is_a?(Crypto::Aes256Gcm)\n  sealed = key.seal_string(\"hello\")\n  puts key.open_string(sealed) if sealed.is_a?(Array(UInt8))\nend\nk = Crypto::Pkcs5.pbkdf2_hmac(\"pw\", \"salt\", 2, Digest::Algorithm::Sha256, key_size: 4)\nputs k.is_a?(Array(UInt8))\np = Crypto::Bcrypt::Password.create(\"pw\", 4)\nputs p.is_a?(Crypto::Bcrypt::Password) && p.verify(\"pw\")\n",
            ),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(codes(&out).is_empty(), "{:?}", codes(&out));
    let run = rain(&["run", "src/main.rn"], &dir);
    assert_eq!(String::from_utf8_lossy(&run.stdout), "hello\ntrue\ntrue\n");
}

/// A dependency's `template` can't read files outside its own folder,
/// by path or through a symlink (it would compile, say,
/// `~/.ssh/id_ed25519` into the app). Templates inside it still work,
/// `../templates/x.ecr` from `src/` included.
#[test]
fn templates_stay_inside_the_drop() {
    let dir = scratch(
        "template_escape",
        &[
            ("secret.txt", "SECRET KEY\n"),
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  dep:\n    path: ../dep\n",
            ),
            ("app/src/main.rn", "require \"dep\"\n\nputs Dep.page\n"),
            ("dep/rain.yml", "name: dep\nedition: \"2026\"\n"),
            ("dep/templates/page.ecr", "page <%= 1 + 1 %>\n"),
            (
                "dep/src/dep.rn",
                "def page : String = template(\"../templates/page.ecr\")\n",
            ),
        ],
    );
    let out = rain(&["run"], &dir.join("app"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "page 2\n");

    let secret = dir.join("secret.txt");
    std::os::unix::fs::symlink(&secret, dir.join("dep/src/link.ecr")).unwrap();
    for (call, why) in [
        ("../../secret.txt", "outside the drop's folder"),
        (secret.to_str().unwrap(), "isn't a relative path"),
        ("link.ecr", "once symlinks are followed"),
    ] {
        std::fs::write(
            dir.join("dep/src/dep.rn"),
            format!("def page : String = template({call:?})\n"),
        )
        .unwrap();
        let out = rain(&["build"], &dir.join("app"));
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{call}: {stderr}");
        assert!(
            stderr.contains("E0218") && stderr.contains(why),
            "{call}: {stderr}"
        );
        assert!(!dir.join("app/bin/app").exists());
    }
}

/// `rain dev` swaps an edited one-line function in and the program keeps
/// its state (it used to restart), while its signature, its inferred type
/// and a default after one holding a bracket still count as declarations.
#[test]
fn dev_swaps_one_line_functions() {
    let dir = scratch(
        "dev_one_line",
        &[
            ("rain.yml", "name: app\nedition: \"2026\"\n"),
            (
                "src/app.rn",
                "struct Tag\n  getter n : Int64\n\n  def text : String = \"t#{kind}\"\n\n  private def kind = @n\nend\n\ndef label(n : Int64) : String = \"one #{n}\"\n\ndef mark(a : String = \")\",\n         n : Int64 = 1) : String = \"#{a}#{n}\"\n\ni = 0\nwhile i < 100000\n  i += 1\n  puts \"#{i}: #{label(i)} #{Tag.new(n: 7).text} #{mark}\"\n  _ = sleep(20.milliseconds)\nend\n",
            ),
        ],
    );
    let file = dir.join("src/app.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev"])
        .current_dir(&dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let printed = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    {
        use std::io::BufRead;
        let stdout = child.stdout.take().unwrap();
        let b = std::sync::Arc::clone(&printed);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = b.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
    }
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&file).unwrap();
        assert!(t.contains(from), "{from}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, t.replacen(from, to, 1)).unwrap();
    };
    // The count on the first line printed from now on that holds `text`.
    let count = |text: &str| -> u64 {
        let from = printed.lock().unwrap().len();
        let end = wait_for(&printed, text, from);
        let s = printed.lock().unwrap();
        let line = s[..end].rsplit('\n').next().unwrap();
        line.split(':').next().unwrap().parse().unwrap()
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let at = wait_for_build(&log, 0);
        let before = count(" t7 )1");
        edit("\"one #{n}\"", "\"two, longer #{n}\"");
        let at = wait_for(&log, "swapped 1 function (label)", at);
        let after = count("two, longer");
        assert!(after > before, "{before} then {after}");
        // Errors leave the old code running.
        edit("\"two, longer #{n}\"", "\"two #{m}\"");
        let at = wait_for(&log, "the old code keeps running", at);
        edit("\"two #{m}\"", "\"three #{n}\"");
        let at = wait_for(&log, "swapped 1 function (label)", at);
        let third = count("three ");
        assert!(third > after, "{after} then {third}");
        // A method in a type, and from one line to several.
        edit("\"t#{kind}\"", "\"u#{kind}\"");
        let at = wait_for(&log, "swapped 1 function (Tag#text)", at);
        edit(
            " : String = \"three #{n}\"",
            " : String\n  \"four #{n}\"\nend",
        );
        let at = wait_for(&log, "swapped 1 function (label)", at);
        let fourth = count("four ");
        assert!(fourth > third, "{third} then {fourth}");
        assert!(!log.lock().unwrap().contains("restarting"));
        // An inferred type changes: the callers do too.
        edit("private def kind = @n", "private def kind = \"k\"");
        count(" uk )1");
        // A default on the second line, after one that is a bracket.
        edit("n : Int64 = 1)", "n : Int64 = 2)");
        wait_for(&log, "restarting: declarations changed", at);
        count(" uk )2");
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        eprintln!("{}", log.lock().unwrap());
        std::panic::resume_unwind(e);
    }
}

/// `rain dev` reads a dependency from its interface file; an edit to the
/// dependency makes a full build that reads it from source (never a patch
/// of the old trees), and an interface change restarts the program.
#[test]
fn dev_rebuilds_dependencies_read_from_interface_files() {
    let dir = scratch(
        "dev_interfaces",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  lib:\n    path: ../lib\n",
            ),
            (
                "app/src/main.rn",
                "require \"lib\"\n\ni = 0\nwhile i < 100000\n  puts Lib.word\n  _ = sleep(20.milliseconds)\n  i += 1\nend\n",
            ),
            ("lib/rain.yml", "name: lib\nedition: \"2026\"\n"),
            (
                "lib/src/lib.rn",
                "# A word.\ndef word : String\n  \"one\"\nend\n",
            ),
        ],
    );
    let app = dir.join("app");
    let cache = dir.join(".cache");
    // A check first writes lib's interface file.
    let out = Command::new(rain_bin())
        .args(["check"])
        .current_dir(&app)
        .env("RAIN_CACHE_DIR", &cache)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file = dir.join("lib/src/lib.rn");
    let mut child = Command::new(rain_bin())
        .args(["dev"])
        .current_dir(&app)
        .env("RAIN_TIMINGS", "1")
        .env("RAIN_CACHE_DIR", &cache)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let log = collect_stderr(&mut child);
    let printed = {
        use std::io::BufRead;
        let buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let stdout = child.stdout.take().unwrap();
        let b = std::sync::Arc::clone(&buf);
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout)
                .lines()
                .map_while(Result::ok)
            {
                let mut s = b.lock().unwrap();
                s.push_str(&line);
                s.push('\n');
            }
        });
        buf
    };
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&file).unwrap();
        assert!(t.contains(from), "{from}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&file, t.replacen(from, to, 1)).unwrap();
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let at = wait_for_build(&log, 0);
        let s = log.lock().unwrap().clone();
        assert!(
            s.contains("drops from interface files (lib core)"),
            "lib wasn't read from its interface file:\n{s}"
        );
        wait_for(&printed, "one\n", 0);
        // A body edit: a full build reads lib from source.
        edit("\"one\"", "\"two\"");
        let out_at = printed.lock().unwrap().len();
        wait_for(&printed, "two\n", out_at);
        let s = log.lock().unwrap().clone();
        assert!(
            s[at..].contains("timing: signatures"),
            "no full build ran:\n{s}"
        );
        assert!(
            s[at..].contains("from source (app lib)"),
            "lib wasn't read from source:\n{s}"
        );
        // An interface change: the program restarts.
        edit(
            "def word : String\n  \"two\"",
            "def word(n : Int64 = 1) : String\n  \"three\"",
        );
        wait_for(&log, "restarting: declarations changed", at);
        let out_at = printed.lock().unwrap().len();
        wait_for(&printed, "three\n", out_at);
    }));
    let _ = child.kill();
    let _ = child.wait();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn query_refs_finds_drop_private_declarations() {
    // SPEC §3: `private(drop)` methods and `private` constants are found
    // like any other, from every file of the drop.
    let dir = scratch(
        "query_drop_private",
        &[
            ("rain.yml", "name: pool\nedition: \"2026\"\n"),
            (
                "src/main.rn",
                "require \"./slots\"\n\np = Pool.new\nputs p.take!\nputs MAX_SLOTS\n",
            ),
            (
                "src/slots.rn",
                "class Pool\n  private(drop) getter size : Int64 = 0\n\n  private(drop) def take! : Int64\n    @size += 1\n  end\nend\n\nprivate MAX_SLOTS = 4\n",
            ),
        ],
    );
    for (name, line) in [("Pool#take!", 4), ("MAX_SLOTS", 5)] {
        let out = rain_cached(&["query", "refs", name, "--format=json"], &dir);
        assert!(
            out.status.success(),
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v = json(&out);
        let places: Vec<(String, u64)> = v["references"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["file"].as_str().unwrap().to_string(),
                    r["line"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(places, [("src/main.rn".to_string(), line)], "{name}");
    }
}

/// `rain new` makes a program, and `--lib` a library, that pass `rain
/// check` (no warnings) and `rain test` as written.
#[test]
fn new_program_and_library() {
    let dir = scratch("new_drops", &[]);
    std::fs::create_dir_all(&dir).unwrap();
    let out = rain(&["new", "greeter"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(
        printed
            .contains("Created the program greeter (rain.yml, src/main.rn, AGENTS.md, .gitignore)"),
        "{printed}"
    );
    assert!(printed.contains("cd greeter\n  rain dev"), "{printed}");
    let program = dir.join("greeter");
    // Agents are told to edit by definition.
    let agents = std::fs::read_to_string(program.join("AGENTS.md")).unwrap();
    assert!(agents.contains("## Editing"), "{agents}");
    assert!(agents.contains("rain query show"), "{agents}");
    assert!(agents.contains("rain edit"), "{agents}");
    // Its primer is a program that compiles and runs.
    let primer = agents
        .split("```rain\n")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .expect("a primer");
    std::fs::write(dir.join("primer.rn"), primer).unwrap();
    let out = rain(&["run", "primer.rn"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("-4\n-3\n"));
    assert_eq!(
        std::fs::read_to_string(program.join("rain.yml")).unwrap(),
        "name: greeter\nedition: \"2026\"\n"
    );
    assert!(
        std::fs::read_to_string(program.join(".gitignore"))
            .unwrap()
            .contains("/.rain/")
    );
    let out = rain(&["check"], &program);
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("warning"));
    let out = rain(&["run"], &program);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Hello, world!\n");
    // Piped, a cold or warm build prints nothing else.
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");

    let out = rain(&["new", "--lib", "shared"], &dir);
    assert!(out.status.success());
    let library = dir.join("shared");
    assert!(library.join("src/shared.rn").is_file());
    assert!(!library.join("src/main.rn").exists());
    let out = rain(&["check"], &library);
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("L0004"));
    let out = rain(&["test"], &library);
    let printed = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{printed}");
    assert!(printed.contains("2 tests: 2 passed, 0 failed"), "{printed}");
}

#[test]
fn new_refuses_bad_names_and_used_folders() {
    let dir = scratch("new_refusals", &[("taken/file.txt", "x")]);
    let out = rain(&["new", "my-app"], &dir);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("`rain new my_app`"));
    assert!(!dir.join("my-app").exists());
    let out = rain(&["new", "json"], &dir);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("standard drop"));
    let out = rain(&["new", "taken"], &dir);
    assert_eq!(out.status.code(), Some(1));
    assert!(!dir.join("taken/rain.yml").exists());
    // An empty folder is fine.
    std::fs::create_dir_all(dir.join("empty")).unwrap();
    assert!(rain(&["new", "empty"], &dir).status.success());
    assert!(dir.join("empty/src/main.rn").is_file());
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}

/// A `dev` contract clause runs in dev builds and is left out of release
/// builds (SPEC §3, "Contracts").
#[test]
fn dev_contract_clauses_are_left_out_of_release_builds() {
    let dir = scratch(
        "dev_contracts",
        &[(
            "f.rn",
            "def check(x : Int64) : Int64\n  dev expects x > 0, \"dev only\"\n  expects x > -10\n  x\nend\n\nputs check(-1)\n",
        )],
    );
    let dev = rain(&["run", "f.rn"], &dir);
    assert_eq!(dev.status.code(), Some(101));
    assert!(
        String::from_utf8_lossy(&dev.stderr)
            .contains("panic[R0115]: `check` expects `x > 0` (dev only)")
    );
    let release = rain(&["run", "--release", "f.rn"], &dir);
    assert_eq!(
        release.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&release.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&release.stdout), "-1\n");
    // A clause that isn't `dev` still runs in release builds.
    std::fs::write(
        dir.join("g.rn"),
        "def check(x : Int64) : Int64\n  expects x > 0\n  x\nend\n\nputs check(-1)\n",
    )
    .unwrap();
    let release = rain(&["run", "--release", "g.rn"], &dir);
    assert_eq!(release.status.code(), Some(101));
}

/// `contracts: release: dev-only` makes every clause of the drop a `dev`
/// one, and `rain audit` says so.
#[test]
fn dev_only_contracts_drop() {
    let dir = scratch(
        "dev_only_contracts",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ncontracts:\n  release: dev-only\n",
            ),
            (
                "app/src/main.rn",
                "def check(x : Int64) : Int64\n  expects x > 0\n  x\nend\n\nputs check(-1)\n",
            ),
        ],
    );
    let app = dir.join("app");
    let dev = rain(&["run", "."], &app);
    assert_eq!(dev.status.code(), Some(101));
    let release = rain(&["run", "--release", "."], &app);
    assert_eq!(
        release.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&release.stderr)
    );
    let audit = rain(&["audit"], &app);
    let text = String::from_utf8_lossy(&audit.stdout);
    assert!(
        text.contains(
            "contracts: 1 clause, left out of release builds (`contracts: release: dev-only`)"
        ),
        "{text}"
    );
}

/// `rain audit` lists each clause as proved or checked while running, in
/// text and JSON: proved only when every place that checks it is (each
/// return, each method that inherits it), and never in generic code the
/// program doesn't use.
#[test]
fn audit_lists_proved_and_checked_clauses() {
    let dir = scratch(
        "audit_clauses",
        &[(
            "f.rn",
            "def withdraw(balance : Int64, amount : Int64) : Int64\n  expects amount >= 0\n  expects amount <= balance, \"not that much\"\n  ensures result >= 0\n  dev ensures result <= 100\n  balance - amount\nend\n\ndef early(a : Int64) : Int64\n  ensures result >= 0\n  return a if a < 5\n  a\nend\n\nabstract class Base\n  def run(a : Int64) : Int64\n    expects a >= 0\n    ensures a >= -1\n    a\n  end\nend\n\nclass Child < Base\n  override def run(a : Int64) : Int64\n    expects a >= -5\n    a\n  end\nend\n\ndef unused(x : T) : Int64 forall T\n  ensures result >= 0\n  1\nend\n\nputs withdraw(5, 3)\nputs early(7)\nputs Child.new.run(2)\n",
        )],
    );
    let out = rain(&["audit", "f.rn"], &dir);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        text,
        "f\n  capabilities: all (a file run on its own, without rain.yml)\n  \
         contracts: 9 clauses: 1 proved, 8 checked while running\n    \
         checked: expects amount >= 0 at f.rn:2:3\n    \
         checked: expects amount <= balance at f.rn:3:3\n    \
         proved: ensures result >= 0 at f.rn:4:3\n    \
         checked: dev ensures result <= 100 at f.rn:5:3\n    \
         checked: ensures result >= 0 at f.rn:10:3\n    \
         checked: expects a >= 0 at f.rn:17:5\n    \
         checked: ensures a >= -1 at f.rn:18:5\n    \
         checked: expects a >= -5 at f.rn:25:5\n    \
         checked: ensures result >= 0 at f.rn:31:3\n"
    );
    let out = rain(&["audit", "--format=json", "f.rn"], &dir);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let k = &v["drops"][0]["contracts"];
    assert_eq!(k["clauses"], 9);
    assert_eq!(k["release"], "checked");
    assert_eq!(k["proved"], 1);
    assert_eq!(k["checked"], 8);
    assert_eq!(
        k["list"][2],
        serde_json::json!({
            "kind": "ensures", "clause": "result >= 0", "file": "f.rn",
            "line": 4, "col": 3, "dev": false, "status": "proved",
        })
    );
    assert_eq!(k["list"][3]["dev"], true);
    assert_eq!(k["list"][3]["status"], "checked");
}

/// `rain doc --brief` shows each declaration's contract clauses below it,
/// inherited ones marked with where they're from (SPEC §3, "Contracts").
#[test]
fn doc_shows_contract_clauses() {
    let dir = scratch(
        "doc_contracts",
        &[(
            "f.rn",
            "module Shape\n  abstract def scale(by : Float64) : Float64\n    expects by > 0.0, \"positive\"\nend\n\nstruct Square\n  include Shape\n  getter side : Float64\n  invariant side >= 0.0\n\n  def scale(factor : Float64) : Float64\n    side * factor\n  end\nend\n\ndef half(x : Int64) : Int64\n  dev expects x % 2 == 0\n  ensures result * 2 == x\n  x // 2\nend\n\nputs half(4)\n",
        )],
    );
    let out = rain(&["doc", "--brief", "f.rn"], &dir);
    let text = String::from_utf8_lossy(&out.stdout);
    for want in [
        "  abstract def scale(by : Float64) : Float64\n    expects by > 0.0, \"positive\"\n",
        "struct Square\n  include Shape\n  invariant side >= 0.0\n",
        "    expects by > 0.0, \"positive\"  # from Shape#scale (by is factor)\n",
        "def half(x : Int64) : Int64\n  dev expects x % 2 == 0\n  ensures result * 2 == x\n",
    ] {
        assert!(text.contains(want), "missing {want:?} in:\n{text}");
    }
}

/// Two folders sharing one cache (the content store, docs/check-cache.md):
/// an error only one folder's code has (generic code compiled for a type
/// only its code makes) stays reported there, check after check, whatever
/// the other folder saves in between.
#[test]
fn store_keeps_one_folders_errors_from_another() {
    let files = [
        (
            "rain.yml",
            "name: app\nedition: \"2026\"\ncapabilities: []\n",
        ),
        ("src/main.rn", "require \"./own\"\n\nputs show_box\n"),
        ("src/own.rn", OWN),
    ];
    let a = scratch("store_two_a", &files);
    let b = scratch("store_two_b", &files);
    let cache = a.join("../store_two_cache");
    let _ = std::fs::remove_dir_all(&cache);
    let check = |d: &Path| -> Vec<String> {
        let out = Command::new(rain_bin())
            .args(["check", "--format=json"])
            .current_dir(d)
            .env("RAIN_CACHE_DIR", &cache)
            .output()
            .unwrap();
        codes(&out)
    };
    assert!(check(&a).is_empty());
    assert!(check(&b).is_empty());
    let p = a.join("src/own.rn");
    let t = std::fs::read_to_string(&p).unwrap();
    std::fs::write(
        &p,
        t.replace("show(Carton.new(1))", "show(Carton.new(\"a\"))"),
    )
    .unwrap();
    assert_eq!(check(&a), ["E0314"]);
    assert!(check(&b).is_empty());
    assert_eq!(check(&a), ["E0314"], "after the other folder's save");
    assert_eq!(check(&a), ["E0314"], "again");
}

/// A signature edit re-checks the code that uses what changed, and keeps
/// the rest's records (phase 3: a record holds under another fingerprint
/// of its drop when what it uses is declared as it was): each step
/// reports exactly what a full check does, and the untouched functions
/// are reused.
#[test]
fn signature_edits_recheck_only_their_users() {
    let main = "\
require \"./lib\"

puts scaled(2)
puts label(3)
puts total([1_i64, 2_i64])
puts uses_inlined
";
    let lib = "\
def scale(n : Int64) : Int64
  n * 10
end

def scaled(n : Int64) : Int64
  scale(n) + 1
end

def label(n : Int64) : String
  \"n=#{n}\"
end

def total(xs : Array(Int64)) : Int64
  sum = 0_i64
  xs.each { |x| sum += x }
  sum
end

private def bump(x : Int64) : Int64
  x + 1
end

def first_bumped(xs : Array(T)) : Int64 forall T
  bump(xs.size) + 0_i64
end

def each_bumped(n : Int64, & : Int64 -> Nil) : Nil
  yield(bump(n) + 0_i64)
end

def uses_inlined : Int64
  t = first_bumped([1, 2])
  each_bumped(3_i64) { |v| t += v }
  t
end
";
    let dir = scratch(
        "signature_edits",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\ncapabilities: []\n",
            ),
            ("src/main.rn", main),
            ("src/lib.rn", lib),
        ],
    );
    let path = dir.join("src/lib.rn");
    let edit = |from: &str, to: &str| {
        let t = std::fs::read_to_string(&path).unwrap();
        assert!(t.contains(from), "{from}");
        std::fs::write(&path, t.replacen(from, to, 1)).unwrap();
    };
    let (warm, cold, _, _) = check_both(&dir, "start");
    assert_eq!(warm, cold);
    assert!(warm.contains("\"errors\":0"), "{warm}");
    // A parameter added, with a default: its caller is checked again.
    edit(
        "def scale(n : Int64) : Int64",
        "def scale(n : Int64, by : Int64 = 10) : Int64",
    );
    let (warm, cold, reused, _) = check_both(&dir, "default added");
    assert_eq!(warm, cold, "default added");
    assert!(reused > 0, "nothing reused after a signature edit");
    // A parameter's type changed: the caller now fails, in both.
    edit(
        "def scale(n : Int64, by : Int64 = 10) : Int64",
        "def scale(n : String, by : Int64 = 10) : Int64",
    );
    edit("  n * 10\n", "  n.size * by\n");
    let (warm, cold, reused, _) = check_both(&dir, "type changed");
    assert_eq!(warm, cold, "type changed");
    assert!(warm.contains("E0403"), "{warm}");
    assert!(reused > 0, "nothing reused after a signature edit");
    // A return type changed: what reads it checks again.
    edit(
        "def scale(n : String, by : Int64 = 10) : Int64",
        "def scale(n : Int64, by : Int64 = 10) : Int32",
    );
    edit("  n.size * by\n", "  (n * by).to_i32\n");
    let (warm, cold, _, _) = check_both(&dir, "return changed");
    assert_eq!(warm, cold, "return changed");
    assert!(warm.contains("\"E0"), "{warm}");
    // A private helper that inlined code calls changes return type: the
    // generic and yielding functions calling it keep their text, and
    // what inlines them in the same drop checks again.
    edit(
        "private def bump(x : Int64) : Int64\n  x + 1\n",
        "private def bump(x : Int64) : String\n  \"#{x}\"\n",
    );
    let (warm, cold, _, _) = check_both(&dir, "helper changed");
    assert_eq!(warm, cold, "helper changed");
    assert!(warm.contains("\"E0"), "{warm}");
    edit(
        "private def bump(x : Int64) : String\n  \"#{x}\"\n",
        "private def bump(x : Int64) : Int64\n  x + 1\n",
    );
    let (warm, cold, _, _) = check_both(&dir, "helper back");
    assert_eq!(warm, cold, "helper back");
    // And back.
    edit(
        "def scale(n : Int64, by : Int64 = 10) : Int32",
        "def scale(n : Int64) : Int64",
    );
    edit("  (n * by).to_i32\n", "  n * 10\n");
    let (warm, cold, reused, _) = check_both(&dir, "back");
    assert_eq!(warm, cold, "back");
    assert!(reused > 0);
}

/// The clone lint (L0010): applying every fix `rain fix` offers for it
/// leaves a program that checks cleanly and prints the same, and the
/// lint's own test file (which also holds the clones it must leave alone)
/// is the program.
#[test]
fn unneeded_clone_fixes_check_and_run_the_same() {
    let src = std::fs::read_to_string(repo().join("tests/compile-fail/lints/unneeded_clones.rn"))
        .unwrap();
    let dir = scratch("unneeded_clones_fix", &[("main.rn", &src)]);
    let before = rain(&["run", "main.rn"], &dir);
    assert!(
        before.status.success(),
        "{}",
        String::from_utf8_lossy(&before.stderr)
    );
    let warned = rain(&["check", "--format=json", "main.rn"], &dir);
    let n = codes(&warned).iter().filter(|c| *c == "L0010").count();
    assert_eq!(n, src.matches("# warning[L0010]").count());
    let fixed = rain(&["fix", "main.rn"], &dir);
    assert!(
        fixed.status.success(),
        "{}",
        String::from_utf8_lossy(&fixed.stderr)
    );
    let after_src = std::fs::read_to_string(dir.join("main.rn")).unwrap();
    assert_eq!(
        src.matches(".clone").count() - after_src.matches(".clone").count(),
        n,
        "{after_src}"
    );
    let check = rain(&["check", "--format=json", "main.rn"], &dir);
    assert!(
        codes(&check).is_empty(),
        "{}",
        String::from_utf8_lossy(&check.stdout)
    );
    let after = rain(&["run", "main.rn"], &dir);
    assert!(after.status.success());
    assert_eq!(
        String::from_utf8_lossy(&before.stdout),
        String::from_utf8_lossy(&after.stdout)
    );
}

/// `unneeded_clones: false` in rain.yml turns L0010 off for a drop; past
/// five, human output counts the rest in one line (JSON lists each), and
/// the warnings come back on every check (the cache keeps no record of a
/// function with one).
#[test]
fn unneeded_clones_switch_and_summary() {
    let body: String = (0..7)
        .map(|i| format!("def f{i}(s : String) : Int64\n  t = s.clone\n  t.size\nend\n\n"))
        .collect::<String>()
        + "puts f0(\"a\")\n";
    let dir = scratch(
        "unneeded_clones_on",
        &[
            ("rain.yml", "name: app\nedition: \"2026\"\n"),
            ("src/main.rn", &body),
        ],
    );
    for _ in 0..2 {
        let out = rain(&["check", "--format=json"], &dir);
        assert_eq!(codes(&out), vec!["L0010"; 7]);
        assert!(out.status.success());
        let human = String::from_utf8_lossy(&rain(&["check"], &dir).stderr).into_owned();
        assert_eq!(human.matches("warning[L0010]: this").count(), 5, "{human}");
        assert!(
            human.contains("warning[L0010]: 2 more not shown (clone that isn't needed, 7 in all); `rain fix` fixes them all"),
            "{human}"
        );
    }
    let dir = scratch(
        "unneeded_clones_off",
        &[
            (
                "rain.yml",
                "name: app\nedition: \"2026\"\nunneeded_clones: false\n",
            ),
            ("src/main.rn", &body),
        ],
    );
    let out = rain(&["check", "--format=json"], &dir);
    assert!(
        codes(&out).is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

/// A function saved as clean where L0010 didn't look at it (its drop
/// turned the lint off, or was checked as a dependency) is still reported
/// once the lint covers its drop: with the check cache as without it.
#[test]
fn unneeded_clones_after_a_check_without_the_lint() {
    let check = |dir: &Path, cache: &Path| {
        let out = Command::new(rain_bin())
            .args(["check", "--format=json"])
            .current_dir(dir)
            .env("RAIN_CACHE_DIR", cache)
            .output()
            .unwrap();
        assert!(out.status.success());
        let mut found = codes(&out);
        found.retain(|c| c == "L0010");
        found.len()
    };
    let on = "name: app\nedition: \"2026\"\n";
    let off = "name: app\nedition: \"2026\"\nunneeded_clones: false\n";
    let body = "def f(s : String) : Int64\n  t = s.clone\n  t.size\nend\n\nputs f(\"a\")\n";
    let dir = scratch(
        "unneeded_clones_off_then_on",
        &[("rain.yml", off), ("src/main.rn", body)],
    );
    let cache = dir.join(".cache");
    for (manifest, want) in [(off, 0), (off, 0), (on, 1), (on, 1), (off, 0), (on, 1)] {
        std::fs::write(dir.join("rain.yml"), manifest).unwrap();
        assert_eq!(check(&dir, &cache), want, "{manifest}");
    }

    let dir = scratch(
        "unneeded_clones_dependency",
        &[
            ("lib/rain.yml", "name: lib1\nedition: \"2026\"\n"),
            (
                "lib/src/lib1.rn",
                "module Lib1\n  def self.f(s : String) : Int64\n    t = s.clone\n    t.size\n  end\n\n  def self.g(n : Int64) : Int64 = n + 1\nend\n",
            ),
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  lib1:\n    path: ../lib\n",
            ),
            (
                "app/src/main.rn",
                "require \"lib1\"\n\nputs Lib1.f(\"a\") + Lib1.g(1)\n",
            ),
        ],
    );
    let cache = dir.join(".cache");
    for (drop, want) in [("app", 0), ("lib", 1), ("app", 0), ("lib", 1)] {
        assert_eq!(check(&dir.join(drop), &cache), want, "{drop}");
    }
}

const TOUCH_SHAPES: &str = "module Shape\n  abstract def area : Float64\nend\n\nstruct Circle\n  include Shape\n  getter r : Float64\n\n  def area : Float64\n    _ = File.write(\"log\", \"area\")\n    3.0 * r * r\n  end\nend\n\nstruct Square\n  include Shape\n  getter side : Float64\n\n  def area : Float64 = side * side\nend\n";

const TOUCH_WEATHER: &str = "require \"./shapes\"\n\nstruct Weather\n  getter city : String\n\n  def self.fetch(city : String) : Int64\n    l = TcpListener.bind(\"127.0.0.1\", 0)\n    case l\n    in TcpListener then l.port\n    in IoError then -1\n    end\n  end\n\n  def self.cached(city : String) : String\n    case r = File.read(\"cache/#{city}\")\n    in String then r\n    in IoError then \"\"\n    end\n  end\n\n  def self.refresh(city : String) : Int64\n    old = Weather.cached(city)\n    Weather.fetch(city) + old.size\n  end\n\n  def label : String = \"weather for #{city}\"\nend\n\ndef total(shapes : Array(Shape)) : Float64\n  sum = 0.0\n  shapes.each { |s| sum += s.area }\n  sum\nend\n\ndef home_later : Int64 -> String\n  ->(n : Int64) { ENV[\"HOME\"]? || \"\" }\nend\n\nputs Weather.refresh(\"oslo\")\nputs total([Circle.new(1.0)] of Shape)\nputs home_later.call(1)\n";

fn touches_project(name: &str) -> PathBuf {
    scratch(
        name,
        &[
            (
                "rain.yml",
                "name: weather\nedition: \"2026\"\ncapabilities: [net, fs.read, fs.write, env]\n",
            ),
            ("src/weather.rn", TOUCH_WEATHER),
            ("src/shapes.rn", TOUCH_SHAPES),
        ],
    )
}

/// What each function touches (docs/query.md, "What functions touch"):
/// `rain query signatures` and `rain doc --brief` show it, through calls,
/// dynamic dispatch and procs; together it's what `rain audit` lists.
#[test]
fn signatures_show_what_functions_touch() {
    let dir = touches_project("signatures_touches");
    let out = rain_cached(&["query", "signatures", "src/weather.rn"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "# a function with no `# touches:` line touches no capability (fs.read, fs.write, net, env, exec, ffi); `rain query touches NAME` shows the calls that do\n\
         struct Weather\n  getter city : String\n  def self.new(city : String) : Weather\n  \
         def self.fetch(city : String) : Int64\n    # touches: net\n  \
         def self.cached(city : String) : String\n    # touches: fs.read\n  \
         def self.refresh(city : String) : Int64\n    # touches: fs.read, net\n  \
         def label : String\nend\n\
         def total(shapes : Array(Shape)) : Float64\n  # touches: fs.read, fs.write\n\
         def home_later : Int64 -> String\n  # touches: env\n"
    );
    let v = json(&rain_cached(
        &["query", "signatures", "--format=json", "src/shapes.rn"],
        &dir,
    ));
    // The interface's method touches what its implementations do.
    assert_eq!(
        v["types"][0]["methods_touches"],
        serde_json::json!([["fs.read", "fs.write"]])
    );
    assert_eq!(v["types"][2]["methods_touches"], serde_json::json!([[]]));
    assert_eq!(v["types"][1]["constructor_touches"], serde_json::json!([]));
    // `rain doc --brief` is the same printer.
    let text = String::from_utf8_lossy(&rain_cached(&["doc", "--brief"], &dir).stdout).into_owned();
    assert!(
        text.contains("  def self.fetch(city : String) : Int64\n    # touches: net\n"),
        "{text}"
    );
    // Every function's together is what `rain audit` lists as used.
    let all = json(&rain_cached(&["doc", "--brief", "--format=json"], &dir));
    let mut union: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut add = |list: &serde_json::Value| {
        for f in list.as_array().into_iter().flatten() {
            for c in f.as_array().into_iter().flatten() {
                union.insert(c.as_str().unwrap().to_string());
            }
        }
    };
    add(&all["functions_touches"]);
    for t in all["types"].as_array().unwrap() {
        add(&t["methods_touches"]);
    }
    let audit = json(&rain_cached(&["audit", "--format=json"], &dir));
    let used: std::collections::BTreeSet<String> = audit["drops"][0]["uses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["capability"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(union, used);
    // The same from a warm cache that left bodies out, and after the index
    // is gone.
    let first =
        String::from_utf8_lossy(&rain_cached(&["query", "signatures"], &dir).stdout).into_owned();
    std::fs::write(
        dir.join("src/weather.rn"),
        TOUCH_WEATHER.replace("weather for", "the weather for"),
    )
    .unwrap();
    let again =
        String::from_utf8_lossy(&rain_cached(&["query", "signatures"], &dir).stdout).into_owned();
    assert_eq!(first, again);
    let _ = std::fs::remove_dir_all(dir.join(".cache/index"));
    let out = rain_cached(&["query", "signatures"], &dir);
    assert_eq!(first, String::from_utf8_lossy(&out.stdout));
}

/// `rain query touches NAME`: each capability with the calls down to the
/// code that uses it (docs/query.md).
#[test]
fn query_touches_shows_the_calls() {
    let dir = touches_project("query_touches");
    let out = rain_cached(&["query", "touches", "Weather.refresh"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Weather.refresh touches fs.read, net\n\
         \n\
         fs.read   src/weather.rn:22:11    Weather.cached(city)\n            \
         src/weather.rn:15:14  File.read(\"cache/#{city}\")        (std/os)\n\
         net       src/weather.rn:23:5     Weather.fetch(city)\n            \
         src/weather.rn:7:9    TcpListener.bind(\"127.0.0.1\", 0)  (std/os)\n"
    );
    // Through an interface call: what it can run.
    let out = rain_cached(&["query", "touches", "total"], &dir);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("fs.write  src/weather.rn:31:28    s.area\n            src/shapes.rn:9:7     def area : Float64         (could run Circle#area)\n            src/shapes.rn:10:9    File.write(\"log\", \"area\")  (std/os)\n"),
        "{text}"
    );
    let v = json(&rain_cached(
        &["query", "touches", "total", "--format=json"],
        &dir,
    ));
    assert_eq!(v["version"], 1);
    let f = &v["functions"][0];
    assert_eq!(f["key"], "weather|total/1");
    assert_eq!(f["touches"], serde_json::json!(["fs.read", "fs.write"]));
    let steps = &f["chains"][1]["steps"];
    assert_eq!(f["chains"][1]["capability"], "fs.write");
    assert_eq!(steps[0]["via"], "call");
    assert_eq!(steps[1]["via"], "dispatch");
    assert_eq!(steps[1]["callee"], "Circle#area");
    assert_eq!(steps[2]["via"], "std");
    assert_eq!(steps[2]["library"], "std/os");
    assert_eq!(steps[2]["line"], 10);
    // Nothing, and names that aren't functions.
    let out = rain_cached(&["query", "touches", "Weather#label"], &dir);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "Weather#label touches nothing\n"
    );
    let out = rain_cached(&["query", "touches", "Weather"], &dir);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("isn't a function or method"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = rain_cached(&["query", "touches", "nope"], &dir);
    assert!(String::from_utf8_lossy(&out.stderr).contains("nothing is named `nope`"));
}
