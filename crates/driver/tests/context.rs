//! `rain context FILE` (docs/context.md): the surface a file relies on,
//! even while it, or another file of its drop, doesn't compile.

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

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

const APP_YML: &str = "name: app\nedition: \"2026\"\ncapabilities: [net]\ndependencies:\n  lib:\n    path: ../lib\n    capabilities: [net]\n  badlib:\n    path: ../badlib\n";

const MAIN: &str =
    "require \"json\"\nrequire \"lib\"\nrequire \"./helpers\"\n\nputs Lib.make(\"x\").hello\n";

const HELPERS: &str = "require \"./models\"\n\n# Doubles a number: the helper the totals below would use, if they\n# needed one.\nprivate def double(x : Int64) : Int64 = x * 2\n\ndef total(p : Point) : Int64 = p.x + p.y\n";

const MODELS: &str = "# A point.\nstruct Point\n  getter x : Int64\n  getter y : Int64\nend\n";

const LIB: &str = "\
# A greeting.
#
# More about greetings, which the context leaves out.
struct Greeting
  # Who is greeted.
  getter name : String

  # Says hello.
  def hello : String = \"hi #{@name}\"

  private def secret : Int64 = 1
end

# Not for other drops.
private struct Hidden
  getter n : Int64
end

private def hidden_helper : Int64 = 2

# Makes a greeting.
def make(own name : String) : Greeting = Greeting.new(name)
";

const BADLIB: &str = "\
# Works.
def good(n : Int64) : Int64 = n + 1

def bad(x : Nope) : Int64 = 1
";

/// The test project: `app` (requires json, lib, ./helpers), `lib`
/// (capabilities [net]), and `badlib` (an unknown type in a signature).
fn project(name: &str, main: &str, extra: &[(&str, &str)]) -> PathBuf {
    let mut files: Vec<(&str, &str)> = vec![
        ("app/rain.yml", APP_YML),
        ("app/src/main.rn", main),
        ("app/src/helpers.rn", HELPERS),
        ("app/src/models.rn", MODELS),
        (
            "lib/rain.yml",
            "name: lib\nedition: \"2026\"\ncapabilities: [net]\n",
        ),
        ("lib/src/lib.rn", LIB),
        ("badlib/rain.yml", "name: badlib\nedition: \"2026\"\n"),
        ("badlib/src/badlib.rn", BADLIB),
    ];
    files.extend_from_slice(extra);
    scratch(name, &files)
}

/// The section of `text` for `require`, up to the next section.
fn section<'a>(text: &'a str, require: &str) -> &'a str {
    let head = format!("# == require \"{require}\":");
    let start = text
        .find(&head)
        .unwrap_or_else(|| panic!("no section {require}:\n{text}"));
    let rest = &text[start..];
    // Sections end at a blank line.
    let end = rest.find("\n\n").map_or(rest.len(), |e| e + 1);
    &rest[..end]
}

/// The estimate on the last line (`# ~N tokens ...`).
fn total_tokens(text: &str) -> usize {
    let last = text.lines().last().unwrap();
    last.trim_start_matches("# ~")
        .split(' ')
        .next()
        .unwrap()
        .parse()
        .unwrap_or_else(|_| panic!("no total in {last:?}"))
}

#[test]
fn context_lists_each_require_in_order() {
    let dir = project("ctx_basic", MAIN, &[]);
    let out = rain(&["context", "src/main.rn"], &dir.join("app"));
    let text = stdout(&out);
    assert!(out.status.success(), "{}{text}", stderr(&out));
    assert!(
        text.starts_with("# rain context: src/main.rn in drop app\n"),
        "{text}"
    );
    assert!(
        text.contains("# app's rain.yml lists capabilities: net\n"),
        "{text}"
    );
    assert!(text.contains("--prelude adds it"), "{text}");
    let json_at = text.find("require \"json\"").unwrap();
    let lib_at = text.find("require \"lib\"").unwrap();
    let helpers_at = text.find("require \"./helpers\"").unwrap();
    assert!(json_at < lib_at && lib_at < helpers_at, "{text}");

    // A standard drop: names as the file writes them, no grant needed.
    let json = section(&text, "json");
    assert!(json.contains(": std/json, a standard drop;"), "{json}");
    assert!(json.contains("# capabilities: none to grant"), "{json}");
    assert!(
        json.contains("\ndef Json.parse(text : String) : Json::Any | Json::ParseError\n"),
        "{json}"
    );
    assert!(json.contains("\nenum Json::Any\n"), "{json}");

    // A path dependency: public declarations only, the first paragraph of
    // each doc comment, and its capabilities.
    let lib = section(&text, "lib");
    assert!(lib.contains(": drop lib, path ../lib;"), "{lib}");
    assert!(
        lib.contains("# capabilities: lib's rain.yml lists net; app grants it net\n"),
        "{lib}"
    );
    assert!(
        lib.contains("# A greeting.\nstruct Lib::Greeting\n"),
        "{lib}"
    );
    assert!(!lib.contains("More about greetings"), "{lib}");
    assert!(
        lib.contains("  # Who is greeted.\n  getter name : String\n"),
        "{lib}"
    );
    assert!(
        lib.contains("  def self.new(name : String) : Lib::Greeting\n"),
        "{lib}"
    );
    assert!(
        lib.contains("  # Says hello.\n  def hello : String\n"),
        "{lib}"
    );
    assert!(
        lib.contains("# Makes a greeting.\ndef Lib.make(own name : String) : Lib::Greeting\n"),
        "{lib}"
    );
    for private in ["secret", "Hidden", "hidden_helper", "Not for other drops"] {
        assert!(!lib.contains(private), "{private} in {lib}");
    }

    // A file of the same drop: its drop-private declarations too, and
    // types from files the entry doesn't require named with their file.
    let helpers = section(&text, "./helpers");
    assert!(
        helpers.contains(": src/helpers.rn in this drop;"),
        "{helpers}"
    );
    assert!(
        helpers.contains("# Doubles a number: the helper the totals below would use, if they\n# needed one.\nprivate def double(x : Int64) : Int64\n"),
        "{helpers}"
    );
    assert!(
        helpers.contains("\ndef total(p : Point) : Int64\n"),
        "{helpers}"
    );
    assert!(
        helpers.contains("# types from requires this file doesn't make: Point (src/models.rn)\n"),
        "{helpers}"
    );
    assert!(!helpers.contains("# capabilities"), "{helpers}");
    assert!(text.ends_with("budget none; cut: nothing\n"), "{text}");
    // No bodies.
    assert!(!text.contains("hi #{"), "{text}");
}

#[test]
fn context_is_deterministic_and_relative() {
    let dir = project("ctx_determinism", MAIN, &[]);
    let a = rain(&["context", "src/main.rn"], &dir.join("app"));
    let b = rain(&["context", "src/main.rn"], &dir.join("app"));
    assert_eq!(stdout(&a), stdout(&b));
    // From elsewhere, paths are still relative to the drop.
    let c = rain(&["context", "app/src/main.rn"], &dir);
    assert_eq!(stdout(&a), stdout(&c));
    let d = rain(&["context", "--format=json", "app/src/main.rn"], &dir);
    let e = rain(
        &["context", "--format=json", "src/main.rn"],
        &dir.join("app"),
    );
    assert_eq!(stdout(&d), stdout(&e));
    let root = dir.to_string_lossy().into_owned();
    assert!(!stdout(&a).contains(&root) && !stdout(&d).contains(&root));
}

#[test]
fn context_defaults_to_the_entry_file() {
    let dir = project("ctx_entry", MAIN, &[]);
    let a = rain(&["context"], &dir.join("app"));
    let b = rain(&["context", "src/main.rn"], &dir.join("app"));
    assert!(a.status.success(), "{}", stderr(&a));
    assert_eq!(stdout(&a), stdout(&b));
}

#[test]
fn context_of_a_broken_file() {
    // A body that doesn't type and a syntax error after the requires.
    let main = "require \"json\"\nrequire \"lib\"\nrequire \"./helpers\"\n\ndef broken(x : Int64) : String\n  x +\nend\n\nputs Lib.make(1)\n";
    let dir = project("ctx_broken_file", main, &[]);
    let out = rain(&["context", "src/main.rn"], &dir.join("app"));
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{}{text}", stderr(&out));
    assert!(text.contains("# this file has "), "{text}");
    assert!(text.contains("its requires were read anyway"), "{text}");
    assert!(
        section(&text, "lib").contains("def Lib.make(own name : String)"),
        "{text}"
    );
    assert!(section(&text, "./helpers").contains("def total"), "{text}");
    assert!(!section(&text, "lib").contains("# errors"), "{text}");

    // The parser gives up before the requires: they're found by line.
    let main = "struct (\nrequire \"lib\"\nrequire \"./helpers\" # helpers\n";
    let dir = project("ctx_unparsed_file", main, &[]);
    let out = rain(&["context", "src/main.rn"], &dir.join("app"));
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(0), "{}{text}", stderr(&out));
    assert!(section(&text, "lib").contains("def Lib.make"), "{text}");
    assert!(section(&text, "./helpers").contains("def total"), "{text}");
}

#[test]
fn context_ignores_unrelated_broken_files() {
    let extra = [
        ("app/src/unrelated.rn", "def oops(\n  this doesn't parse\n"),
        (
            "app/src/other.rn",
            "def wrong : Int64 = \"text\"\nstruct Point\nend\n",
        ),
    ];
    let dir = project("ctx_unrelated", MAIN, &extra);
    let out = rain(&["context", "src/main.rn"], &dir.join("app"));
    let text = stdout(&out);
    assert!(out.status.success(), "{}{text}", stderr(&out));
    assert!(!text.contains("errors"), "{text}");
    assert!(
        !text.contains("unrelated") && !text.contains("other.rn"),
        "{text}"
    );
    let clean = rain(
        &["context", "src/main.rn"],
        &project("ctx_unrelated_clean", MAIN, &[]).join("app"),
    );
    assert_eq!(text, stdout(&clean));
}

#[test]
fn context_marks_a_required_drop_with_errors() {
    let main = "require \"badlib\"\nrequire \"lib\"\n\nputs Badlib.good(1)\n";
    let dir = project("ctx_bad_drop", main, &[]);
    let out = rain(&["context", "src/main.rn"], &dir.join("app"));
    let text = stdout(&out);
    assert!(out.status.success(), "{}{text}", stderr(&out));
    let bad = section(&text, "badlib");
    assert!(bad.contains("# errors: 1 (first: E"), "{bad}");
    assert!(bad.contains(" at src/badlib.rn:4:"), "{bad}");
    assert!(
        bad.contains("# Works.\ndef Badlib.good(n : Int64) : Int64\n"),
        "{bad}"
    );
    // Its capabilities: it lists none, and app grants it none.
    assert!(
        bad.contains("# capabilities: badlib's rain.yml lists none; app grants it none\n"),
        "{bad}"
    );
    assert!(!section(&text, "lib").contains("# errors"), "{text}");

    let out = rain(
        &["context", "--format=json", "src/main.rn"],
        &dir.join("app"),
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let errors = &v["sections"][0]["errors"];
    assert_eq!(errors["count"], 1, "{v}");
    assert_eq!(errors["first"]["file"], "src/badlib.rn", "{v}");
    assert_eq!(errors["first"]["line"], 4, "{v}");
    assert_eq!(v["sections"][1]["errors"]["count"], 0, "{v}");

    // A dependency that doesn't parse: what came before the error.
    let broken =
        "# Works.\ndef good(n : Int64) : Int64 = n + 1\n\ndef bad(x : Int64) : Int64\n  x +\nend\n";
    std::fs::write(dir.join("badlib/src/badlib.rn"), broken).unwrap();
    let out = rain(&["context", "src/main.rn"], &dir.join("app"));
    let text = stdout(&out);
    assert!(out.status.success(), "{}{text}", stderr(&out));
    let bad = section(&text, "badlib");
    assert!(
        bad.contains("# errors: 1 (first: E0101 at src/badlib.rn:6:1"),
        "{bad}"
    );
    assert!(
        bad.contains("def Badlib.good(n : Int64) : Int64\n"),
        "{bad}"
    );
    assert!(section(&text, "lib").contains("def Lib.make"), "{text}");
}

#[test]
fn context_budget_cuts_docs_then_sections_from_the_last() {
    let dir = project("ctx_budget", MAIN, &[]);
    let app = dir.join("app");
    let full = stdout(&rain(&["context", "src/main.rn"], &app));
    let total = total_tokens(&full);

    // A little under: the last require's docs go first, nothing else.
    let b = (total - 3).to_string();
    let out = stdout(&rain(&["context", "--budget", &b, "src/main.rn"], &app));
    let helpers = section(&out, "./helpers");
    assert!(helpers.contains("; docs cut =="), "{out}");
    assert!(!helpers.contains("# Doubles"), "{out}");
    assert!(helpers.contains("private def double"), "{out}");
    assert!(
        section(&out, "lib").contains("# Makes a greeting."),
        "{out}"
    );
    assert!(out.ends_with("cut: docs of \"./helpers\"\n"), "{out}");
    assert!(total_tokens(&out) <= total - 3, "{out}");

    // At every budget: docs are cut from the last require back, sections
    // collapse only once every doc is gone, also from the last back, and
    // the result fits unless every section is collapsed.
    let requires = ["json", "lib", "./helpers"];
    let mut seen_collapse = false;
    for b in (1..=total).step_by(total / 40) {
        let out = stdout(&rain(
            &["context", "--budget", &b.to_string(), "src/main.rn"],
            &app,
        ));
        let docs: Vec<bool> = requires
            .iter()
            .map(|r| {
                section(&out, r).contains("; docs cut ==")
                    || section(&out, r).contains("; collapsed ==")
            })
            .collect();
        let collapsed: Vec<bool> = requires
            .iter()
            .map(|r| section(&out, r).contains("; collapsed =="))
            .collect();
        for i in 1..requires.len() {
            assert!(
                !docs[i - 1] || docs[i],
                "docs cut out of order at {b}:\n{out}"
            );
            assert!(
                !collapsed[i - 1] || collapsed[i],
                "collapsed out of order at {b}:\n{out}"
            );
        }
        if collapsed.iter().any(|c| *c) {
            seen_collapse = true;
            assert!(
                docs.iter().all(|d| *d),
                "collapsed before every doc was cut at {b}:\n{out}"
            );
            for r in requires {
                let s = section(&out, r);
                if s.contains("; collapsed ==") {
                    assert_eq!(s.lines().count(), 1, "{s}");
                    assert!(s.contains(" declaration"), "{s}");
                }
            }
        }
        if !collapsed.iter().all(|c| *c) {
            assert!(total_tokens(&out) <= b, "over budget {b}:\n{out}");
        }
    }
    assert!(seen_collapse);

    // Past every cut: each require is still named.
    let out = stdout(&rain(&["context", "--budget", "1", "src/main.rn"], &app));
    for r in ["json", "lib", "./helpers"] {
        assert!(section(&out, r).ends_with("; collapsed ==\n"), "{out}");
    }
    assert!(
        out.contains("# note: naming every require takes ~"),
        "{out}"
    );
    assert!(out.contains("over the budget of 1\n"), "{out}");
}

#[test]
fn context_json_shape() {
    let dir = project("ctx_json", MAIN, &[]);
    let out = rain(
        &["context", "--format=json", "src/main.rn"],
        &dir.join("app"),
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["version"], 1);
    assert_eq!(v["file"], "src/main.rn");
    assert_eq!(v["drop"], "app");
    assert_eq!(v["capabilities"], serde_json::json!(["net"]));
    assert_eq!(v["tokens"]["estimate"], "bytes / 4 of the human output");
    assert!(v["tokens"]["total"].as_u64().unwrap() > 0);
    assert_eq!(v["tokens"]["budget"], serde_json::Value::Null);
    assert_eq!(v["cut"]["docs"], serde_json::json!([]));
    assert_eq!(v["cut"]["collapsed"], serde_json::json!([]));
    let s = v["sections"].as_array().unwrap();
    assert_eq!(s.len(), 3);
    assert_eq!(s[0]["kind"], "std");
    assert_eq!(s[0]["name"], "std/json");
    assert_eq!(s[0]["source"], serde_json::json!({ "std": "json" }));
    assert_eq!(s[1]["kind"], "drop");
    assert_eq!(
        s[1]["source"],
        serde_json::json!({ "drop": "lib", "path": "../lib" })
    );
    assert_eq!(
        s[1]["capabilities"],
        serde_json::json!({ "listed": ["net"], "granted": ["net"], "standard": false })
    );
    assert_eq!(s[2]["kind"], "file");
    assert_eq!(s[2]["name"], "src/helpers.rn");
    assert_eq!(
        s[2]["indirect_types"],
        serde_json::json!([{ "type": "Point", "from": "src/models.rn" }])
    );
    let greeting = &s[1]["declarations"][0];
    assert_eq!(greeting["kind"], "struct");
    assert_eq!(greeting["name"], "Lib::Greeting");
    assert_eq!(greeting["signature"], "struct Lib::Greeting");
    assert_eq!(greeting["doc"], "A greeting.");
    assert_eq!(greeting["file"], "src/lib.rn");
    assert_eq!(greeting["line"], 4);
    let hello = greeting["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "hello")
        .unwrap();
    assert_eq!(hello["kind"], "method");
    assert_eq!(hello["signature"], "def hello : String");
    assert_eq!(hello["doc"], "Says hello.");
    assert_eq!(hello["line"], 9);
    for key in [
        "declaration_count",
        "tokens",
        "docs_cut",
        "collapsed",
        "errors",
    ] {
        assert!(!s[1][key].is_null(), "{key}");
    }

    // The budget cuts the same things in JSON.
    let out = rain(
        &["context", "--format=json", "--budget", "1", "src/main.rn"],
        &dir.join("app"),
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["tokens"]["budget"], 1);
    assert_eq!(v["tokens"]["over_budget"], true);
    assert_eq!(
        v["cut"]["collapsed"],
        serde_json::json!(["json", "lib", "./helpers"])
    );
    assert_eq!(v["sections"][0]["collapsed"], true);
    assert_eq!(v["sections"][0]["declarations"], serde_json::json!([]));
}

#[test]
fn context_exit_codes() {
    let dir = project("ctx_exit", MAIN, &[]);
    let out = rain(&["context", "src/missing.rn"], &dir.join("app"));
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("can't read"), "{}", stderr(&out));

    // Every require unresolved: still named, but nothing collected.
    let dir = project("ctx_nothing", "require \"nope\"\nrequire \"./gone\"\n", &[]);
    let out = rain(&["context", "src/main.rn"], &dir.join("app"));
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(section(&text, "nope").contains("not loaded"), "{text}");
    assert!(section(&text, "nope").contains("E0211"), "{text}");
    assert!(section(&text, "./gone").contains("E0210"), "{text}");
}

/// A generic whose constraint names its own parameter (`forall T :
/// Comparable(T)`, SPEC §5's example) overflowed the stack while the
/// types its signature uses were collected (2026-11-10; the prelude's
/// `Math.min` has one).
#[test]
fn context_follows_a_constraint_naming_its_parameter() {
    let dir = scratch(
        "ctx_self_constraint",
        &[
            (
                "lib.rn",
                "# The larger.\ndef biggest(own a : T, own b : T) : T forall T : Comparable(T)\n  a > b ? a : b\nend\n",
            ),
            ("main.rn", "require \"./lib\"\n\nputs biggest(1, 2)\n"),
        ],
    );
    let out = rain(&["context", "main.rn"], &dir);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("def biggest(own a : T, own b : T) : T forall T : Comparable(T)"),
        "{text}"
    );
}

#[test]
fn context_prelude_on_request() {
    let dir = scratch("ctx_prelude", &[("a.rn", "puts 1\n")]);
    let out = rain(&["context", "a.rn"], &dir);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("# it requires nothing\n"), "{text}");
    assert!(!text.contains("struct String"), "{text}");
    let out = rain(&["context", "--prelude", "a.rn"], &dir);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}");
    let core = section(&text, "core");
    assert!(core.contains("the core prelude"), "{core}");
    assert!(core.contains("\n  def size : Int64\n"), "{core}");
    assert!(!text.contains("--prelude adds it"), "{text}");
}

/// A method that keeps a block given to it (SPEC §8) is marked, in text
/// and JSON: `Http::Server.new` keeps one as its `handler`, and so do user
/// methods and structs whose one unfilled proc parameter a block fills.
#[test]
fn context_marks_methods_that_keep_a_block() {
    let lib = "\
# Routes.
struct Router
  @on_miss : String -> String
  @before : (String -> Nil)? = nil

  # Describes a path.
  def describe(path : String, handler : String -> Int64) : String = \"#{path}: #{handler.call(path)}\"

  # Two procs: a block can't tell which.
  def both(f : Int64 -> Int64, g : Int64 -> Int64) : Int64 = f.call(g.call(1))

  # Yields instead.
  def each_route(& : String -> Nil) : Nil
    yield \"/\"
  end
end

# Applies `f` twice.
def apply_twice(x : Int64, f : Int64 -> Int64) : Int64 = f.call(f.call(x))
";
    let dir = scratch(
        "ctx_keeps_block",
        &[
            ("a.rn", "require \"http\"\nrequire \"./lib\"\n\nputs 1\n"),
            ("lib.rn", lib),
        ],
    );
    let out = rain(&["context", "a.rn"], &dir);
    let text = stdout(&out);
    assert!(out.status.success(), "{text}");
    let http = section(&text, "http");
    let new: Vec<&str> = http
        .lines()
        .filter(|l| l.starts_with("  def self.new(handler"))
        .collect();
    assert_eq!(
        new,
        [
            "  def self.new(handler : Http::Request -> Http::Response, max_body : Int64 = …, websocket : (Http::Request, Http::WebSocket) -> Nil? = …, head_timeout : Duration = …, body_timeout : Duration = …, idle_timeout : Duration = …, write_timeout : Duration = …, max_connections : Int64 = …, max_buffered : Int64 = …, websocket_origins : Array(String) = …) : Http::Server  # keeps a block: handler"
        ],
        "{http}"
    );
    assert_eq!(http.matches("# keeps a block").count(), 1, "{http}");
    let mine = section(&text, "./lib");
    let marked: Vec<&str> = mine
        .lines()
        .filter(|l| l.contains("# keeps a block"))
        .collect();
    assert_eq!(
        marked,
        [
            "  def self.new(on_miss : String -> String, before : String -> Nil? = …) : Router  # keeps a block: on_miss",
            "  def describe(path : String, handler : String -> Int64) : String  # keeps a block: handler",
            "def apply_twice(x : Int64, f : Int64 -> Int64) : Int64  # keeps a block: f",
        ],
        "{mine}"
    );

    let out = rain(&["context", "--format=json", "a.rn"], &dir);
    assert!(out.status.success(), "{}", stderr(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let server = v["sections"][0]["declarations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["name"] == "Http::Server")
        .unwrap();
    let new = server["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["kind"] == "new")
        .unwrap();
    assert_eq!(new["keeps_block"], "handler");
    assert!(!new["signature"].as_str().unwrap().contains('#'), "{new}");
    let listen = server["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "listen")
        .unwrap();
    assert!(listen.get("keeps_block").is_none(), "{listen}");
    // The same every time.
    let again = rain(&["context", "--format=json", "a.rn"], &dir);
    assert_eq!(out.stdout, again.stdout);
}

#[test]
fn context_shows_drop_private_members_only_in_their_drop() {
    // SPEC §3: `private(drop)` methods, accessors and `new`, and `private`
    // constants: shown, marked, to a file of the same drop; left out for
    // other drops, like type-private methods.
    let dir = scratch(
        "ctx_drop_private",
        &[
            ("db/rain.yml", "name: db\nedition: \"2026\"\n"),
            ("db/src/db.rn", DB),
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  db:\n    path: ../db\n",
            ),
            (
                "app/src/main.rn",
                "require \"db\"\nrequire \"./conn\"\n\nputs Db.run(\"x\")\n",
            ),
            ("app/src/conn.rn", CONN),
        ],
    );
    let out = rain(&["context", "src/main.rn"], &dir.join("app"));
    let text = stdout(&out);
    assert!(out.status.success(), "{}{text}", stderr(&out));
    assert_eq!(
        section(&text, "db"),
        "# == require \"db\": drop db, path ../db; 2 declarations, ~49 tokens ==\n\
         # capabilities: db's rain.yml lists none; app grants it none\n\
         # A connection.\n\
         class Db::Connection\n\
         \x20 # Opens one.\n\
         \x20 def self.open : Db::Connection\n\
         end\n\
         # Runs SQL.\n\
         def Db.run(sql : String) : Int64\n",
        "{text}"
    );
    assert_eq!(
        section(&text, "./conn"),
        "# == require \"./conn\": src/conn.rn in this drop; 2 declarations, ~56 tokens ==\n\
         # A pool of slots.\n\
         class Pool\n\
         \x20 private(drop) getter size : Int64\n\
         \x20 private(drop) def self.new(size : Int64 = …) : Pool\n\
         \x20 # Takes a slot.\n\
         \x20 private(drop) def take! : Int64\n\
         end\n\
         # The most slots.\n\
         private MAX_SLOTS : Int64\n",
        "{text}"
    );
}

const DB: &str = "# A connection.
class Connection
  private(drop) new
  # How deep the transactions are.
  private(drop) getter depth : Int64 = 0

  # Opens one.
  def self.open : Connection
    new
  end

  # Ends the innermost transaction; only `Transaction` calls it.
  private(drop) def finish!(commit : Bool) : Nil
    @depth -= 1
  end

  private def reset! : Nil
    @depth = 0
  end
end

private SAVEPOINTS = 8

# Runs SQL.
def run(sql : String) : Int64 = sql.size
";

const CONN: &str = "# A pool of slots.
class Pool
  private(drop) new
  private(drop) getter size : Int64 = 0

  # Takes a slot.
  private(drop) def take! : Int64
    @size += 1
  end

  private def grow! : Nil
    @size += 2
  end
end

# The most slots.
private MAX_SLOTS = 4
";

/// `rain` with a cache of the test's own, so the definition index it
/// reads is the one this test's checks wrote.
fn rain_own_cache(args: &[&str], dir: &Path, cache: &Path) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", cache)
        .output()
        .unwrap()
}

const TOUCH_YML: &str = "name: app\nedition: \"2026\"\ncapabilities: [net, fs.read, fs.write]\n";

const TOUCH_MAIN: &str =
    "require \"./store\"\nrequire \"./net\"\n\nputs Store.load(\"a\")\nputs ping\n";

const TOUCH_STORE: &str = "# Saved text.\nstruct Store\n  getter name : String\n\n  # Reads a saved text.\n  def self.load(name : String) : String\n    case r = File.read(name)\n    in String then r\n    in IoError then \"\"\n    end\n  end\n\n  def self.save(name : String, text : String) : Nil\n    _ = File.write(name, text)\n  end\n\n  def label : String = \"store #{@name}\"\nend\n";

const TOUCH_NET: &str = "require \"./store\"\n\n# Pings the service, then saves.\ndef ping : Int64\n  l = TcpListener.bind(\"127.0.0.1\", 0)\n  Store.save(\"log\", \"pinged\")\n  case l\n  in TcpListener then l.port\n  in IoError then -1\n  end\nend\n\ndef pure(n : Int64) : Int64 = n * 2\n";

/// What functions touch (docs/context.md, "What functions touch"): not
/// shown before a clean check has recorded it; then shown from the
/// definition index; unknown for functions whose code, or code they
/// reach, changed since; and still printed while the file is broken.
#[test]
fn context_shows_what_functions_touch() {
    let dir = scratch(
        "context_touches",
        &[
            ("rain.yml", TOUCH_YML),
            ("src/main.rn", TOUCH_MAIN),
            ("src/store.rn", TOUCH_STORE),
            ("src/net.rn", TOUCH_NET),
        ],
    );
    let cache = dir.join(".cache");
    // No check yet: nothing is said about any function.
    let out = rain_own_cache(&["context", "src/main.rn"], &dir, &cache);
    let text = stdout(&out);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        text.contains("# what functions touch (fs.read, fs.write, net, env, exec, ffi) isn't shown: no clean `rain check` of this drop has recorded it yet (run `rain check`)\n"),
        "{text}"
    );
    assert!(!text.contains("# touches:"), "{text}");
    let v: serde_json::Value = serde_json::from_slice(
        &rain_own_cache(&["context", "--format=json", "src/main.rn"], &dir, &cache).stdout,
    )
    .unwrap();
    assert_eq!(v["touches"]["known"], false, "{v}");
    assert!(
        v["sections"][0]["declarations"][0]["members"][2]["touches"].is_null(),
        "{v}"
    );
    // After a clean check.
    let out = rain_own_cache(&["check"], &dir, &cache);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = rain_own_cache(&["context", "src/main.rn"], &dir, &cache);
    let text = stdout(&out);
    assert!(
        text.contains("# `# touches:` lines are from the last clean `rain check`; a function without one touches no capability (fs.read, fs.write, net, env, exec, ffi)\n"),
        "{text}"
    );
    assert!(!text.contains("changed since"), "{text}");
    assert!(
        text.contains("  # Reads a saved text.\n  def self.load(name : String) : String\n    # touches: fs.read\n  def self.save(name : String, text : String)\n    # touches: fs.read, fs.write\n  def label : String\nend\n"),
        "{text}"
    );
    // Through what it calls: Store.save's files, and its own net.
    assert!(
        text.contains(
            "def ping : Int64\n  # touches: fs.read, fs.write, net\ndef pure(n : Int64) : Int64\n"
        ),
        "{text}"
    );
    let v: serde_json::Value = serde_json::from_slice(
        &rain_own_cache(&["context", "--format=json", "src/main.rn"], &dir, &cache).stdout,
    )
    .unwrap();
    assert_eq!(v["touches"]["known"], true, "{v}");
    assert_eq!(v["touches"]["changed"], serde_json::json!([]), "{v}");
    let store = &v["sections"][0]["declarations"][0];
    let member = |name: &str| {
        store["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == name)
            .cloned()
            .unwrap()
    };
    assert_eq!(member("load")["touches"], serde_json::json!(["fs.read"]));
    assert_eq!(member("label")["touches"], serde_json::json!([]));
    assert_eq!(member("name")["touches"], serde_json::json!([]));
    assert!(
        store.get("touches").is_none(),
        "a type has no touches: {store}"
    );
    // The store changes (not checked again): its functions, and `ping`,
    // which calls into it, are unknown; `pure` is still known.
    std::fs::write(
        dir.join("src/store.rn"),
        TOUCH_STORE.replace("store #{@name}", "the store #{@name}"),
    )
    .unwrap();
    let out = rain_own_cache(&["context", "src/main.rn"], &dir, &cache);
    let text = stdout(&out);
    assert!(
        text.contains("# changed since: src/store.rn; functions whose code is there, or reaches it, say unknown\n"),
        "{text}"
    );
    assert!(
        text.contains("  def self.load(name : String) : String\n    # touches: unknown, changed since the last clean `rain check`\n"),
        "{text}"
    );
    assert!(
        text.contains("def ping : Int64\n  # touches: unknown, changed since the last clean `rain check`\ndef pure(n : Int64) : Int64\n"),
        "{text}"
    );
    let v: serde_json::Value = serde_json::from_slice(
        &rain_own_cache(&["context", "--format=json", "src/main.rn"], &dir, &cache).stdout,
    )
    .unwrap();
    assert_eq!(v["touches"]["changed"], serde_json::json!(["src/store.rn"]));
    // While the file being edited is broken, the rest still shows.
    std::fs::write(dir.join("src/store.rn"), TOUCH_STORE).unwrap();
    std::fs::write(
        dir.join("src/main.rn"),
        format!("{TOUCH_MAIN}\ndef broken(\n"),
    )
    .unwrap();
    let out = rain_own_cache(&["context", "src/main.rn"], &dir, &cache);
    let text = stdout(&out);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(text.contains("# changed since: src/main.rn;"), "{text}");
    assert!(
        text.contains("    # touches: fs.read, fs.write\n"),
        "{text}"
    );
    // A drop the last check didn't have.
    std::fs::write(
        dir.join("src/main.rn"),
        format!("require \"json\"\n{TOUCH_MAIN}"),
    )
    .unwrap();
    let text = stdout(&rain_own_cache(&["context", "src/main.rn"], &dir, &cache));
    assert!(
        text.contains("# touches: unknown, this drop wasn't part of the program at the last clean `rain check`\n"),
        "{text}"
    );
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}
