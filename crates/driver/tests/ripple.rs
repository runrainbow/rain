//! `rain ripple` (docs/ripple.md): after a change, every definition that
//! depends on what changed, innermost first, with why and the tests that
//! reach it; review marks that survive until something under them changes.

mod tmp;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Runs `rain` in `dir` with the cache `dir/.cache` and extra environment.
fn rain_env(args: &[&str], dir: &Path, env: &[(&str, &str)]) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", dir.join(".cache"))
        .env_remove("RAIN_INDEX")
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn rain(args: &[&str], dir: &Path) -> Output {
    rain_env(args, dir, &[])
}

/// Runs `rain` and requires it to succeed: its stdout.
fn ok(args: &[&str], dir: &Path) -> String {
    let out = rain(args, dir);
    assert!(
        out.status.success(),
        "rain {args:?} failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Runs `rain` and requires it to fail with exit 1: its stderr.
fn fails(args: &[&str], dir: &Path, env: &[(&str, &str)]) -> String {
    let out = rain_env(args, dir, env);
    assert_eq!(
        out.status.code(),
        Some(1),
        "rain {args:?}:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stderr).unwrap()
}

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("not JSON ({e}):\n{s}"))
}

/// `rain ripple --format=json`.
fn ripple(dir: &Path, extra: &[&str]) -> serde_json::Value {
    let mut args = vec!["ripple", "--format=json"];
    args.extend_from_slice(extra);
    json(&ok(&args, dir))
}

/// A fresh drop with the given files.
fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tmp::fresh(format!("ripple/{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    dir
}

/// Replaces `from` (which must be there once) with `to` in `dir/file`.
fn edit(dir: &Path, file: &str, from: &str, to: &str) {
    let p = dir.join(file);
    let text = std::fs::read_to_string(&p).unwrap();
    assert_eq!(text.matches(from).count(), 1, "`{from}` in {file}");
    std::fs::write(&p, text.replace(from, to)).unwrap();
}

const MAIN: &str = "\
require \"./cart\"

def tax_for(amount : Int64) : Int64
  amount // 10
end

def total_with_tax(c : Cart) : Int64 = c.total + tax_for(c.total)

def receipt(c : Cart) : String = \"total: #{total_with_tax(c)}\"

def unrelated : Int64 = 7

puts receipt(Cart.new([1_i64, 2_i64]))

test \"tax\" do
  assert_eq(tax_for(100), 10)
end

test \"receipt\" do
  assert_eq(receipt(Cart.new([10_i64])), \"total: 11\")
end

test \"unrelated\" do
  assert_eq(unrelated, 7)
end
";

const CART: &str = "\
struct Cart
  getter items : Array(Int64)

  def total : Int64
    sum = 0_i64
    @items.each { |x| sum += x }
    sum
  end
end
";

fn shop(name: &str) -> PathBuf {
    scratch(
        name,
        &[
            ("rain.yml", "name: shop\nedition: \"2026\"\n"),
            ("src/main.rn", MAIN),
            ("src/cart.rn", CART),
        ],
    )
}

/// The names of a list's items (or `done`), in order.
fn names(v: &serde_json::Value, field: &str) -> Vec<String> {
    v[field]
        .as_array()
        .unwrap_or_else(|| panic!("no `{field}` in {v}"))
        .iter()
        .map(|i| i["name"].as_str().unwrap().to_string())
        .collect()
}

fn item<'a>(v: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == name)
        .unwrap_or_else(|| panic!("no item `{name}` in {v}"))
}

fn item_names(list: &serde_json::Value, field: &str) -> Vec<String> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|t| t[field].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn a_body_change_lists_callers_innermost_first() {
    let dir = shop("body_change");
    // The first `rain ripple` starts the list: nothing has changed.
    let v = ripple(&dir, &[]);
    assert_eq!(v["items"], serde_json::json!([]), "{v}");
    assert_eq!(v["changed"], serde_json::json!([]), "{v}");

    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    let v = ripple(&dir, &[]);
    assert_eq!(v["version"], 1);
    assert_eq!(v["format"], "rain-ripple");
    assert_eq!(v["drop"], "shop");
    let changed = &v["changed"][0];
    assert_eq!(changed["name"], "tax_for");
    assert_eq!(changed["key"], "shop|tax_for/1");
    assert_eq!(changed["change"], "body");
    assert_eq!(changed["file"], "src/main.rn");
    assert_eq!(changed["span"]["line"], 3);
    // Callers before their callers; tests and the untouched function
    // aren't items.
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
    let t = item(&v, "total_with_tax");
    assert_eq!(t["reason"], "review");
    assert_eq!(t["depth"], 1);
    assert_eq!(t["edited"], false);
    assert_eq!(item_names(&t["via"], "name"), ["tax_for"]);
    assert_eq!(item_names(&t["tests"], "name"), ["test \"receipt\""]);
    let r = item(&v, "receipt");
    assert_eq!(r["depth"], 2);
    assert_eq!(item_names(&r["via"], "name"), ["total_with_tax"]);
    // Every test that reaches the change, to run first.
    assert_eq!(
        item_names(&v["tests"], "name"),
        ["test \"tax\"", "test \"receipt\""]
    );
    assert_eq!(v["done"], serde_json::json!([]));

    // The plain text says the same for a person.
    let text = ok(&["ripple"], &dir);
    let pos = |s: &str| {
        text.find(s)
            .unwrap_or_else(|| panic!("no `{s}` in:\n{text}"))
    };
    assert!(pos("tax_for") < pos("total_with_tax"), "{text}");
    assert!(pos("total_with_tax") < pos("receipt  "), "{text}");
    assert!(text.contains("2 to review"), "{text}");
    assert!(text.contains("body"), "{text}");
    assert!(text.contains("uses tax_for"), "{text}");
    assert!(text.contains("rain ripple --done NAME"), "{text}");
    assert!(!text.contains("unrelated"), "{text}");
}

#[test]
fn an_edit_checked_before_the_first_ripple_is_still_listed() {
    // The index keeps the version from before each change until a list
    // starts, so `rain check` (or `rain test`) between the edit and the
    // first `rain ripple` doesn't hide it.
    let dir = shop("checked_before");
    ok(&["check"], &dir);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    ok(&["check"], &dir);
    ok(&["check"], &dir);
    let v = ripple(&dir, &[]);
    assert_eq!(v["since"]["from"], "index");
    assert_eq!(v["since"]["started"], true);
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
    // The list is kept: the next run continues it.
    let v = ripple(&dir, &[]);
    assert_eq!(v["since"]["started"], false);
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
}

#[test]
fn a_signature_change_says_signature() {
    let dir = shop("signature_change");
    ripple(&dir, &[]);
    // A new parameter with a default: callers still check, but what they
    // call changed its signature (and key: `tax_for/1` is `tax_for/2`).
    edit(
        &dir,
        "src/main.rn",
        "def tax_for(amount : Int64) : Int64\n  amount // 10",
        "def tax_for(amount : Int64, rate : Int64 = 10) : Int64\n  amount // rate",
    );
    let v = ripple(&dir, &[]);
    let changed = &v["changed"][0];
    assert_eq!(changed["name"], "tax_for");
    assert_eq!(changed["key"], "shop|tax_for/2");
    assert_eq!(changed["change"], "signature and body");
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
    assert_eq!(item(&v, "total_with_tax")["reason"], "signature");
    // Further out, only the meaning can have changed.
    assert_eq!(item(&v, "receipt")["reason"], "review");
    let text = ok(&["ripple"], &dir);
    assert!(text.contains("signature"), "{text}");

    // A change the checker rejects: the errors come first, and nothing
    // in the list changes.
    edit(
        &dir,
        "src/main.rn",
        "def tax_for(amount : Int64, rate : Int64 = 10) : Int64",
        "def tax_for(amount : Int64, rate : Int64) : Int64",
    );
    let err = fails(&["ripple"], &dir, &[]);
    assert!(err.contains("E0"), "{err}");
    assert!(err.contains("checks cleanly"), "{err}");
}

#[test]
fn done_checks_one_off_and_a_change_under_it_reopens_it() {
    let dir = shop("done_reopens");
    ripple(&dir, &[]);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    let v = ripple(&dir, &["--done", "total_with_tax"]);
    assert_eq!(
        item_names(&v["checked_off"], "key"),
        ["shop|total_with_tax/1"]
    );
    assert_eq!(names(&v, "items"), ["receipt"]);
    assert_eq!(names(&v, "done"), ["total_with_tax"]);
    // Another session (another process) sees the same list.
    let v = ripple(&dir, &[]);
    assert_eq!(names(&v, "items"), ["receipt"]);
    assert_eq!(names(&v, "done"), ["total_with_tax"]);
    let text = ok(&["ripple"], &dir);
    assert!(text.contains("1 done"), "{text}");

    // Keys work as well as names; a name that isn't listed is an error.
    let err = fails(&["ripple", "--done", "unrelated"], &dir, &[]);
    assert!(err.contains("`unrelated` isn't on the list"), "{err}");
    let err = fails(&["ripple", "--done", "nothing_like_it"], &dir, &[]);
    assert!(err.contains("isn't on the list"), "{err}");
    // Checking off one that's done already says so and changes nothing.
    let v = ripple(&dir, &["--done", "shop|total_with_tax/1"]);
    assert_eq!(names(&v, "items"), ["receipt"]);
    let v = ripple(&dir, &["--done", "total_with_tax/1"]);
    assert_eq!(names(&v, "items"), ["receipt"]);
    assert!(
        v["notes"].to_string().contains("checked off already"),
        "{v}"
    );

    // Something under the done item changes again: it's back.
    edit(&dir, "src/main.rn", "amount // 5", "amount // 4");
    let v = ripple(&dir, &[]);
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
    assert_eq!(v["done"], serde_json::json!([]));
}

#[test]
fn changing_a_done_item_reopens_it() {
    let dir = shop("done_item_changes");
    ripple(&dir, &[]);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    ripple(&dir, &["--done", "total_with_tax"]);
    // The reviewer edits the item afterwards: it's open again, marked as
    // edited.
    edit(
        &dir,
        "src/main.rn",
        "c.total + tax_for(c.total)",
        "tax_for(c.total) + c.total",
    );
    let v = ripple(&dir, &[]);
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
    assert_eq!(item(&v, "total_with_tax")["edited"], true);
    // An edited item is also a change of its own.
    let changed = item_names(&v["changed"], "name");
    assert_eq!(changed, ["tax_for", "total_with_tax"]);
}

#[test]
fn done_all_and_repeated_done_catch_the_list_up() {
    let dir = shop("done_all");
    ripple(&dir, &[]);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    // Several at once.
    let v = ripple(&dir, &["--done", "total_with_tax", "--done", "receipt"]);
    assert_eq!(v["items"], serde_json::json!([]));
    // Nothing left: the list starts again from here.
    assert_eq!(v["caught_up"], true);
    let v = ripple(&dir, &[]);
    assert_eq!(v["changed"], serde_json::json!([]));
    assert_eq!(v["done"], serde_json::json!([]));

    // A new change is listed from there; --done-all checks everything off.
    edit(&dir, "src/cart.rn", "    sum\n", "    sum * 2\n");
    let v = ripple(&dir, &[]);
    assert_eq!(item_names(&v["changed"], "name"), ["Cart#total"]);
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
    let v = ripple(&dir, &["--done-all"]);
    assert_eq!(
        item_names(&v["checked_off"], "name"),
        ["total_with_tax", "receipt"]
    );
    assert_eq!(v["caught_up"], true);
    assert_eq!(ripple(&dir, &[])["items"], serde_json::json!([]));
}

#[test]
fn since_a_snapshot() {
    let dir = shop("since_snapshot");
    ok(&["query", "snapshot", "before.db"], &dir);
    edit(&dir, "src/cart.rn", "    sum\n", "    sum * 2\n");
    // Several checks in between don't matter: the snapshot is the start.
    ok(&["check"], &dir);
    let v = ripple(&dir, &["--since", "before.db"]);
    assert_eq!(v["since"]["from"], "snapshot");
    assert_eq!(v["since"]["snapshot"], "before.db");
    assert_eq!(item_names(&v["changed"], "name"), ["Cart#total"]);
    assert_eq!(item(&v, "total_with_tax")["reason"], "review");
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
    // The list goes on from the snapshot.
    let v = ripple(&dir, &[]);
    assert_eq!(v["since"]["from"], "snapshot");
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"]);
    // A file that isn't a snapshot.
    std::fs::write(dir.join("junk.db"), "hello").unwrap();
    let err = fails(&["ripple", "--since", "junk.db"], &dir, &[]);
    assert!(err.contains("junk.db"), "{err}");
}

#[test]
fn calls_through_an_abstract_method_reach_the_implementation() {
    let dir = scratch(
        "dispatch",
        &[
            ("rain.yml", "name: calc\nedition: \"2026\"\n"),
            (
                "src/calc.rn",
                "\
abstract class Shape
  abstract def area : Int64
end

class Square < Shape
  getter side : Int64

  def area : Int64 = side * side
end

def area_of(s : Shape) : Int64 = s.area

def report(s : Shape) : String = \"area #{area_of(s)}\"

test \"areas\" do
  assert_eq(area_of(Square.new(3)), 9)
end
",
            ),
        ],
    );
    ripple(&dir, &[]);
    edit(&dir, "src/calc.rn", "side * side", "side * side * 1");
    let v = ripple(&dir, &[]);
    assert_eq!(item_names(&v["changed"], "name"), ["Square#area"]);
    assert_eq!(names(&v, "items"), ["area_of", "report"]);
    assert_eq!(
        item_names(&item(&v, "area_of")["tests"], "name"),
        ["test \"areas\""]
    );
}

#[test]
fn a_change_in_a_dependency_drop() {
    let dir = scratch(
        "dependency_drop",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  geo:\n    path: ../geo\n",
            ),
            (
                "app/src/main.rn",
                "require \"geo\"\n\ndef far(n : Int64) : Bool = Geo.dist(n) > 10\n\ndef label(n : Int64) : String = far(n) ? \"far\" : \"near\"\n\ndef plain : Int64 = 1\n\nputs label(3)\n",
            ),
            ("geo/rain.yml", "name: geo\nedition: \"2026\"\n"),
            ("geo/src/geo.rn", "def dist(n : Int64) : Int64 = n * 2\n"),
        ],
    );
    let app = dir.join("app");
    ripple(&app, &[]);
    edit(&dir, "geo/src/geo.rn", "n * 2", "n * 3");
    let v = ripple(&app, &[]);
    assert_eq!(item_names(&v["drops_changed"], "drop"), ["geo"]);
    // What names something in it, then what names those.
    assert_eq!(names(&v, "items"), ["far", "label"]);
    assert_eq!(item(&v, "far")["reason"], "dependency");
    assert_eq!(item(&v, "label")["reason"], "review");
    let text = ok(&["ripple"], &app);
    assert!(text.contains("in drop `geo`"), "{text}");
    assert!(text.contains("dist/1  body"), "{text}");
}

#[test]
fn without_the_index() {
    let dir = shop("without_index");
    // RAIN_INDEX=0 turns the index off, and with it `rain ripple`.
    let err = fails(&["ripple"], &dir, &[("RAIN_INDEX", "0")]);
    assert!(err.contains("RAIN_INDEX=0"), "{err}");

    // The index deleted while a list is open: the list keeps its start
    // and its marks (they're kept apart from the index).
    ripple(&dir, &[]);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    ripple(&dir, &["--done", "total_with_tax"]);
    std::fs::remove_dir_all(dir.join(".cache").join("index")).unwrap();
    let v = ripple(&dir, &[]);
    assert_eq!(names(&v, "items"), ["receipt"]);
    assert_eq!(names(&v, "done"), ["total_with_tax"]);

    // No list and no index: nothing earlier is known, and it says so.
    let dir = shop("without_index_or_list");
    ok(&["check"], &dir);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    std::fs::remove_dir_all(dir.join(".cache").join("index")).unwrap();
    let v = ripple(&dir, &[]);
    assert_eq!(v["items"], serde_json::json!([]));
    let notes = v["notes"].to_string();
    assert!(notes.contains("no definition index"), "{notes}");
    let text = ok(&["ripple"], &dir);
    assert!(text.contains("nothing to review"), "{text}");
}

/// Sets the modification time of `path` and everything under it to `days`
/// days ago.
fn age_all(path: &Path, days: u64) {
    if path.is_dir() {
        for e in std::fs::read_dir(path).unwrap() {
            age_all(&e.unwrap().path(), days);
        }
    }
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(days * 24 * 3600);
    std::fs::File::open(path).unwrap().set_modified(t).unwrap();
}

#[test]
fn cache_trim_keeps_ripple_lists() {
    let dir = shop("trim_keeps");
    ripple(&dir, &[]);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    ripple(&dir, &["--done", "total_with_tax"]);
    let lists = dir.join(".cache").join("ripple");
    let status = ok(&["cache"], &dir);
    assert!(status.contains("ripple"), "{status}");
    assert!(!status.contains("not Rain's"), "{status}");
    // Unused for a month: a trim by the usual rules (which the automatic
    // one uses) removes the index but keeps the list, which can't be made
    // again.
    age_all(&dir.join(".cache"), 30);
    ok(&["cache", "trim"], &dir);
    let index = dir.join(".cache").join("index");
    assert!(
        std::fs::read_dir(&index).map_or(true, |mut d| d.next().is_none()),
        "the index stayed"
    );
    assert!(
        std::fs::read_dir(&lists).unwrap().next().is_some(),
        "the list was trimmed"
    );
    let v = ripple(&dir, &[]);
    assert_eq!(names(&v, "items"), ["receipt"]);
    assert_eq!(names(&v, "done"), ["total_with_tax"]);
    // `--git` applies the rules to them too.
    age_all(&dir.join(".cache"), 30);
    ok(&["cache", "trim", "--git"], &dir);
    assert!(std::fs::read_dir(&lists).unwrap().next().is_none());
}

#[test]
fn overloads_are_told_apart_by_key() {
    let dir = scratch(
        "overloads",
        &[
            ("rain.yml", "name: ov\nedition: \"2026\"\n"),
            (
                "src/ov.rn",
                "\
def base(n : Int64) : Int64 = n + 1

def show(a : Int64) : Int64 = base(a)

def show(a : Int64, b : Int64) : Int64 = base(a) + b

puts show(1)
puts show(1, 2)
",
            ),
        ],
    );
    ripple(&dir, &[]);
    edit(&dir, "src/ov.rn", "n + 1", "n + 2");
    let text = ok(&["ripple"], &dir);
    assert!(text.contains("show/1"), "{text}");
    assert!(text.contains("show/2"), "{text}");
    let err = fails(&["ripple", "--done", "show"], &dir, &[]);
    assert!(err.contains("ov|show/1, ov|show/2"), "{err}");
    let v = ripple(&dir, &["--done", "show/2"]);
    assert_eq!(item_names(&v["items"], "key"), ["ov|show/1"]);
}

#[test]
fn tests_in_the_test_folder_come_from_cached_runs() {
    // The `test/` folder's drop isn't in the index; `rain test --cached`
    // records what its tests reach, and the list uses that.
    let dir = scratch(
        "test_folder",
        &[
            ("rain.yml", "name: calc\nedition: \"2026\"\n"),
            (
                "src/calc.rn",
                "def base(n : Int64) : Int64 = n + 1\n\ndef twice(n : Int64) : Int64 = base(n) * 2\n",
            ),
            (
                "test/calc_test.rn",
                "test \"twice\" do\n  assert_eq(Calc.twice(1), 4)\nend\n",
            ),
        ],
    );
    ok(&["test", "--cached", "--jobs", "1"], &dir);
    ripple(&dir, &[]);
    edit(&dir, "src/calc.rn", "n + 1", "n + 2");
    let v = ripple(&dir, &[]);
    assert_eq!(names(&v, "items"), ["twice"]);
    let t = &item(&v, "twice")["tests"][0];
    assert_eq!(t["key"], "calc_test|test \"twice\"");
    assert_eq!(t["name"], "test \"twice\"");
    assert_eq!(t["file"], serde_json::Value::Null);
    assert_eq!(item_names(&v["tests"], "name"), ["test \"twice\""]);
}

#[test]
fn check_exits_1_while_items_are_left() {
    // `--check`: for CI, exit 1 while anything is
    // left to review, 0 when nothing is; the output is the same.
    let dir = shop("check_exit");
    let out = rain(&["ripple", "--check"], &dir);
    assert_eq!(out.status.code(), Some(0), "nothing changed yet");
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    let out = rain(&["ripple", "--check"], &dir);
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text, ok(&["ripple"], &dir), "the same output");
    assert!(text.contains("2 to review"), "{text}");
    let out = rain(&["ripple", "--check", "--format=json"], &dir);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        names(&json(&String::from_utf8(out.stdout).unwrap()), "items").len(),
        2
    );
    // One checked off: one left, still 1.
    let out = rain(&["ripple", "--check", "--done", "total_with_tax"], &dir);
    assert_eq!(out.status.code(), Some(1));
    // The last one checked off in the same run: 0.
    let out = rain(&["ripple", "--check", "--done", "receipt"], &dir);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(rain(&["ripple", "--check"], &dir).status.code(), Some(0));
    // Without `--check`, items left still exit 0.
    edit(&dir, "src/main.rn", "amount // 5", "amount // 4");
    assert_eq!(rain(&["ripple"], &dir).status.code(), Some(0));
    assert_eq!(rain(&["ripple", "--check"], &dir).status.code(), Some(1));
}

/// An app requiring a path dependency `geo`, whose functions it uses in
/// `far` (`Geo.dist`) and `near` (`Geo.close`, which calls `helper`).
fn geo_app(name: &str) -> PathBuf {
    scratch(
        name,
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  geo:\n    path: ../geo\n",
            ),
            (
                "app/src/main.rn",
                "require \"geo\"\n\ndef far(n : Int64) : Bool = Geo.dist(n) > 10\n\ndef near(n : Int64) : Bool = Geo.close(n)\n\ndef label(n : Int64) : String = far(n) ? \"far\" : \"near\"\n\ndef plain : Int64 = 1\n\nputs label(3)\nputs near(3)\n",
            ),
            ("geo/rain.yml", "name: geo\nedition: \"2026\"\n"),
            (
                "geo/src/geo.rn",
                "# Distances.\n\ndef dist(n : Int64) : Int64 = n * 2\n\ndef helper(n : Int64) : Int64 = n\n\ndef close(n : Int64) : Bool = helper(n) < 3\n",
            ),
        ],
    )
}

#[test]
fn a_dependency_change_lists_only_users_of_what_changed() {
    // Only what uses the changed definitions, not
    // every user of the drop.
    let dir = geo_app("dependency_by_definition");
    let app = dir.join("app");
    ripple(&app, &[]);
    edit(&dir, "geo/src/geo.rn", "n * 2", "n * 3");
    let v = ripple(&app, &[]);
    assert_eq!(names(&v, "items"), ["far", "label"], "{v}");
    assert_eq!(item(&v, "far")["reason"], "dependency");
    assert_eq!(item(&v, "label")["reason"], "review");
    let via = &item(&v, "far")["via"][0];
    assert_eq!(via["key"], "geo|dist/1");
    assert_eq!(via["drop"], "geo");
    let geo = &v["drops_changed"][0];
    assert_eq!(geo["drop"], "geo");
    assert!(geo.get("by_definition").is_none(), "{geo}");
    assert_eq!(item_names(&geo["changed"], "key"), ["geo|dist/1"]);
    assert_eq!(geo["changed"][0]["change"], "body");
    assert_eq!(geo["changed"][0]["file"], "src/geo.rn");
    assert_eq!(
        v["changed"],
        serde_json::json!([]),
        "the drop's own changes only"
    );
    let text = ok(&["ripple"], &app);
    assert!(text.contains("in drop `geo`:"), "{text}");
    assert!(text.contains("uses dist/1 (geo)"), "{text}");
    assert!(!text.contains("near "), "{text}");

    // A helper inside the drop: what uses a function that calls it.
    ripple(&app, &["--done", "far"]);
    edit(&dir, "geo/src/geo.rn", "= n\n", "= n + 1\n");
    let v = ripple(&app, &[]);
    assert_eq!(names(&v, "items"), ["near", "label"], "{v}");
    assert_eq!(
        names(&v, "done"),
        ["far"],
        "an unrelated change keeps it done"
    );
    assert_eq!(
        item_names(&item(&v, "near")["via"], "key"),
        ["geo|close/1"],
        "it names close, which reaches helper"
    );
    assert_eq!(
        item_names(&v["drops_changed"][0]["changed"], "key"),
        ["geo|dist/1", "geo|helper/1"]
    );

    // A change to what's under a done item reopens it.
    ripple(&app, &["--done-all"]);
    edit(&dir, "geo/src/geo.rn", "n * 3", "n * 4");
    assert_eq!(names(&ripple(&app, &[]), "items"), ["far", "label"]);
}

#[test]
fn a_dependency_edit_that_changes_no_definition_lists_nothing() {
    // A comment (or a new compiler build of a standard drop) changes the
    // drop's source hash but no definition's hashes.
    let dir = geo_app("dependency_comment");
    let app = dir.join("app");
    ripple(&app, &[]);
    edit(
        &dir,
        "geo/src/geo.rn",
        "# Distances.",
        "# Distances on a grid.",
    );
    let v = ripple(&app, &[]);
    assert_eq!(v["items"], serde_json::json!([]), "{v}");
    assert_eq!(v["drops_changed"], serde_json::json!([]), "{v}");
    let text = ok(&["ripple"], &app);
    assert!(text.contains("nothing changed"), "{text}");
}

#[test]
fn a_dependency_change_checked_before_the_first_ripple_is_listed() {
    // The index keeps the dependency's definitions from before it changed,
    // as it does for the drop's own.
    let dir = geo_app("dependency_before_first");
    let app = dir.join("app");
    ok(&["check"], &app);
    edit(&dir, "geo/src/geo.rn", "n * 2", "n * 3");
    ok(&["check"], &app);
    let v = ripple(&app, &[]);
    assert_eq!(v["since"]["from"], "index");
    assert_eq!(names(&v, "items"), ["far", "label"], "{v}");
}

#[test]
fn a_list_without_a_dependency_start_starts_it_from_now() {
    // A list started before Rain kept dependency drops' definitions (its
    // `start_dep_*` tables empty) has no start for `geo`: `geo` starts
    // from now, with a note, and nothing is listed for it; later changes
    // in it are listed by definition.
    //
    let dir = geo_app("dependency_old_list");
    let app = dir.join("app");
    ripple(&app, &[]);
    let ripple_dir = app.join(".cache").join("ripple");
    let db_file = std::fs::read_dir(&ripple_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("ripple.db");
    let db = rusqlite::Connection::open(&db_file).unwrap();
    db.execute_batch("DELETE FROM start_dep_drops; DELETE FROM start_dep_definitions;")
        .unwrap();
    drop(db);
    edit(&dir, "geo/src/geo.rn", "n * 2", "n * 3");
    let v = ripple(&app, &[]);
    assert_eq!(v["items"], serde_json::json!([]), "{v}");
    assert_eq!(v["drops_changed"], serde_json::json!([]), "{v}");
    let notes = v["notes"].to_string();
    assert!(
        notes.contains("`geo`") && notes.contains("from now"),
        "{notes}"
    );
    // The note comes once: `geo` has a start now.
    let v = ripple(&app, &[]);
    assert_eq!(v["notes"], serde_json::json!([]), "{v}");
    edit(&dir, "geo/src/geo.rn", "n * 3", "n * 4");
    let v = ripple(&app, &[]);
    assert_eq!(names(&v, "items"), ["far", "label"], "{v}");
    assert_eq!(
        item(&v, "far")["via"][0],
        serde_json::json!({"key": "geo|dist/1", "name": "dist", "drop": "geo"})
    );
}

#[test]
fn a_change_two_drops_down_reaches_through_the_one_between() {
    // `units` changes; `geo`'s `dist` calls it, `app`'s `far` calls `dist`.
    let dir = scratch(
        "dependency_two_down",
        &[
            (
                "app/rain.yml",
                "name: app\nedition: \"2026\"\ndependencies:\n  geo:\n    path: ../geo\n",
            ),
            (
                "app/src/main.rn",
                "require \"geo\"\n\ndef far(n : Int64) : Bool = Geo.dist(n) > 10\n\ndef near(n : Int64) : Bool = Geo.close(n)\n\nputs far(3)\nputs near(3)\n",
            ),
            (
                "geo/rain.yml",
                "name: geo\nedition: \"2026\"\ndependencies:\n  units:\n    path: ../units\n",
            ),
            (
                "geo/src/geo.rn",
                "require \"units\"\n\ndef dist(n : Int64) : Int64 = Units.scale(n)\n\ndef close(n : Int64) : Bool = n < 3\n",
            ),
            ("units/rain.yml", "name: units\nedition: \"2026\"\n"),
            (
                "units/src/units.rn",
                "def scale(n : Int64) : Int64 = n * 2\n",
            ),
        ],
    );
    let app = dir.join("app");
    ripple(&app, &[]);
    edit(&dir, "units/src/units.rn", "n * 2", "n * 3");
    let v = ripple(&app, &[]);
    assert_eq!(names(&v, "items"), ["far"], "{v}");
    assert_eq!(item_names(&item(&v, "far")["via"], "key"), ["geo|dist/1"]);
    assert_eq!(item_names(&v["drops_changed"], "drop"), ["units"]);
}

/// Runs `rain` in `dir` with the cache `cache` (another folder's, or a
/// fresh one), standard input `input`: the output.
fn rain_in(args: &[&str], dir: &Path, cache: &Path, input: Option<&[u8]>) -> Output {
    use std::io::Write;
    let mut cmd = Command::new(rain_bin());
    cmd.args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", cache)
        .env_remove("RAIN_INDEX")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    if let Some(bytes) = input {
        stdin.write_all(bytes).unwrap();
    }
    drop(stdin);
    child.wait_with_output().unwrap()
}

fn json_in(args: &[&str], dir: &Path, cache: &Path) -> serde_json::Value {
    let out = rain_in(args, dir, cache, None);
    assert!(
        out.status.success(),
        "rain {args:?}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    json(&String::from_utf8(out.stdout).unwrap())
}

#[test]
fn export_and_import_carry_the_list_to_another_cache() {
    // So a list can move between folders and machines.
    let dir = shop("export_import");
    ripple(&dir, &[]);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    ripple(&dir, &["--done", "total_with_tax"]);
    let ex = json(&ok(&["ripple", "--export"], &dir));
    assert_eq!(ex["format"], "rain-ripple-export");
    assert_eq!(ex["version"], 1);
    assert_eq!(ex["drop"], "shop");
    assert_eq!(ex["summary"], serde_json::json!({"items": 2, "done": 1}));
    assert_eq!(ex["marks"].as_array().unwrap().len(), 1);
    assert_eq!(ex["marks"][0]["key"], "shop|total_with_tax/1");
    let start = item_names(&ex["start"]["changed"], "key");
    assert!(start.contains(&"shop|tax_for/1".to_string()), "{start:?}");
    let file = dir.join("export.json");
    std::fs::write(&file, ex.to_string()).unwrap();

    // Another cache (another machine, or a workspace in another folder):
    // the same list, with the mark.
    let other = dir.join(".cache-other");
    let v = json_in(
        &["ripple", "--format=json", "--import", "export.json"],
        &dir,
        &other,
    );
    assert_eq!(names(&v, "items"), ["receipt"], "{v}");
    assert_eq!(names(&v, "done"), ["total_with_tax"]);
    assert_eq!(item_names(&v["changed"], "name"), ["tax_for"]);
    assert!(
        v["notes"].to_string().contains("imported 1 marks (1 new)"),
        "{v}"
    );
    // Again, from standard input: nothing changes (idempotent).
    let out = rain_in(
        &["ripple", "--format=json", "--import", "-"],
        &dir,
        &other,
        Some(ex.to_string().as_bytes()),
    );
    assert!(out.status.success());
    let again = json(&String::from_utf8(out.stdout).unwrap());
    assert!(again["notes"].to_string().contains("(0 new)"), "{again}");
    assert_eq!(again["items"], v["items"]);
    assert_eq!(again["done"], v["done"]);
    assert_eq!(
        json_in(&["ripple", "--format=json"], &dir, &other)["done"],
        v["done"]
    );
    // Marks made there go back the same way.
    json_in(
        &["ripple", "--format=json", "--done", "receipt"],
        &dir,
        &other,
    );
    let back = rain_in(&["ripple", "--export"], &dir, &other, None);
    std::fs::write(&file, &back.stdout).unwrap();
    let v = ripple(&dir, &["--import", "export.json"]);
    assert_eq!(v["items"], serde_json::json!([]), "{v}");
    assert_eq!(v["caught_up"], true);
}

#[test]
fn an_imported_mark_whose_item_changed_stays_open() {
    let dir = shop("import_stale");
    ripple(&dir, &[]);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    ripple(&dir, &["--done", "total_with_tax"]);
    std::fs::write(dir.join("export.json"), ok(&["ripple", "--export"], &dir)).unwrap();
    // The item itself edited since: its mark no longer matches.
    edit(
        &dir,
        "src/main.rn",
        "c.total + tax_for(c.total)",
        "tax_for(c.total) + c.total",
    );
    let other = dir.join(".cache-other");
    let v = json_in(
        &["ripple", "--format=json", "--import", "export.json"],
        &dir,
        &other,
    );
    assert_eq!(names(&v, "items"), ["total_with_tax", "receipt"], "{v}");
    assert_eq!(item(&v, "total_with_tax")["edited"], true);
    assert_eq!(v["done"], serde_json::json!([]));
}

#[test]
fn bad_imports_are_refused_and_change_nothing() {
    let dir = shop("import_bad");
    ripple(&dir, &[]);
    edit(&dir, "src/main.rn", "amount // 10", "amount // 5");
    let before = ripple(&dir, &[]);
    let good: serde_json::Value = json(&ok(&["ripple", "--export"], &dir));
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("not JSON", b"{not json".to_vec(), "not JSON"),
        (
            "another format",
            br#"{"format": "rain-definitions", "version": 1}"#.to_vec(),
            "not a `rain ripple --export`",
        ),
        (
            "a later version",
            {
                let mut v = good.clone();
                v["version"] = 2.into();
                v.to_string().into_bytes()
            },
            "version 2",
        ),
        (
            "a mark that isn't one",
            {
                let mut v = good.clone();
                v["marks"] = serde_json::json!([{"key": 7}]);
                v.to_string().into_bytes()
            },
            "marks.key",
        ),
        (
            "a key with a tab",
            {
                let mut v = good.clone();
                v["marks"] =
                    serde_json::json!([{"key": "a\tb", "item_hash": "x", "under_hash": "y"}]);
                v.to_string().into_bytes()
            },
            "marks.key",
        ),
        (
            "another drop",
            {
                let mut v = good.clone();
                v["drop"] = "elsewhere".into();
                v.to_string().into_bytes()
            },
            "drop `elsewhere`",
        ),
        ("too large", vec![b' '; (32 << 20) + 1], "larger than"),
    ];
    for (what, bytes, says) in cases {
        std::fs::write(dir.join("bad.json"), &bytes).unwrap();
        let err = fails(&["ripple", "--import", "bad.json"], &dir, &[]);
        assert!(err.contains(says), "{what}: {err}");
    }
    let err = fails(&["ripple", "--import", "missing.json"], &dir, &[]);
    assert!(err.contains("missing.json"), "{err}");
    // Nothing was written.
    let after = ripple(&dir, &[]);
    assert_eq!(after["items"], before["items"]);
    assert_eq!(after["done"], serde_json::json!([]));
}

#[test]
fn a_new_dependency_is_listed_through_the_code_that_uses_it() {
    // Adding a dependency isn't a change inside one: the code that now
    // uses it changed, and is listed as such, with no note.
    let dir = geo_app("dependency_added");
    let app = dir.join("app");
    std::fs::create_dir_all(dir.join("units/src")).unwrap();
    std::fs::write(
        dir.join("units/rain.yml"),
        "name: units\nedition: \"2026\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("units/src/units.rn"),
        "def scale(n : Int64) : Int64 = n * 2\n",
    )
    .unwrap();
    ripple(&app, &[]);
    edit(
        &dir,
        "app/rain.yml",
        "    path: ../geo\n",
        "    path: ../geo\n  units:\n    path: ../units\n",
    );
    edit(
        &dir,
        "app/src/main.rn",
        "Geo.dist(n) > 10",
        "Units.scale(Geo.dist(n)) > 10",
    );
    edit(
        &dir,
        "app/src/main.rn",
        "require \"geo\"\n",
        "require \"geo\"\nrequire \"units\"\n",
    );
    let v = ripple(&app, &[]);
    assert_eq!(item_names(&v["changed"], "name"), ["far"], "{v}");
    assert_eq!(names(&v, "items"), ["label"]);
    assert_eq!(v["drops_changed"], serde_json::json!([]));
    assert_eq!(v["notes"], serde_json::json!([]));
}

/// A list is carried across a sync (docs/ripple.md, "Across a
/// sync"): an export before the sync, `--since` that export after it.
/// What the workspace changed stays listed; what the sync
/// brought in (main's changes, here in the drop and in a dependency drop)
/// becomes the start and isn't listed.
#[test]
fn since_an_export_keeps_own_changes_across_a_sync() {
    let root = geo_app("since_export");
    let dir = root.join("app");
    ok(&["ripple"], &dir);
    // The workspace's own change: `far` calls `dist` differently; `label`
    // uses it.
    edit(&dir, "src/main.rn", "Geo.dist(n) > 10", "Geo.dist(n) > 12");
    let v = ripple(&dir, &[]);
    assert_eq!(item_names(&v["changed"], "name"), ["far"]);
    assert_eq!(names(&v, "items"), ["label"]);
    // Export before the sync (a list with nothing open would have caught
    // up, and carry nothing).
    let export = ok(&["ripple", "--export"], &dir);
    std::fs::write(dir.join("before-sync.json"), &export).unwrap();
    // What this list changed, and its one item; not `plain` or other
    // definitions whose rows are the same.
    assert_eq!(
        item_names(&json(&export)["start"]["changed"], "key"),
        ["app|far/1", "app|label/1"]
    );
    // The sync brings main's changes: `plain` (used by nothing here but
    // a new caller) and `Geo.close`'s helper in the dependency drop.
    edit(
        &dir,
        "src/main.rn",
        "def plain : Int64 = 1",
        "def plain : Int64 = 2\n\ndef twice : Int64 = plain * 2",
    );
    edit(
        &root,
        "geo/src/geo.rn",
        "def helper(n : Int64) : Int64 = n\n",
        "def helper(n : Int64) : Int64 = n + 1\n",
    );
    // Without carrying the list over, main's changes are on it.
    let before = ripple(&dir, &[]);
    assert!(
        item_names(&before["changed"], "name").contains(&"plain".to_string()),
        "{before}"
    );
    // Carried over: only the workspace's own change, and no note about
    // the dependency drop.
    let v = ripple(&dir, &["--since", "before-sync.json"]);
    // Where it started is the exported list's start, not the file.
    assert_eq!(v["since"]["from"], "review", "{v}");
    assert_eq!(v["since"]["snapshot"], serde_json::Value::Null, "{v}");
    assert_eq!(v["since"]["started"], true, "{v}");
    assert_eq!(item_names(&v["changed"], "name"), ["far"], "{v}");
    assert_eq!(v["drops_changed"], serde_json::json!([]), "{v}");
    assert_eq!(names(&v, "items"), ["label"], "{v}");
    assert_eq!(v["notes"], serde_json::json!([]), "{v}");
    // Later changes are listed from there, in the drop and in `geo`.
    edit(&root, "geo/src/geo.rn", "n * 2", "n * 3");
    let v = ripple(&dir, &[]);
    assert_eq!(v["drops_changed"][0]["drop"], "geo", "{v}");
    assert!(names(&v, "items").contains(&"far".to_string()), "{v}");
    assert!(!names(&v, "items").contains(&"near".to_string()), "{v}");
    // An export of another drop is refused, and changes nothing.
    let other = shop("since_export_other");
    std::fs::write(other.join("x.json"), ok(&["ripple", "--export"], &other)).unwrap();
    std::fs::copy(other.join("x.json"), dir.join("x.json")).unwrap();
    let err = fails(&["ripple", "--since", "x.json"], &dir, &[]);
    assert!(err.contains("drop `shop`"), "{err}");
    // A damaged export is refused before anything is checked or written.
    std::fs::write(
        dir.join("bad.json"),
        "{\"format\": \"rain-ripple-export\", \"version\": 9}",
    )
    .unwrap();
    let err = fails(&["ripple", "--since", "bad.json"], &dir, &[]);
    assert!(err.contains("bad.json") && err.contains("version"), "{err}");
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}

/// A change to a definition's contract clauses alone is a `contract`
/// change, and what calls it is reviewed for the `contract` reason (SPEC
/// §3, "Contracts").
#[test]
fn a_changed_contract_lists_its_callers_for_the_contract_reason() {
    let dir = scratch(
        "contract_reason",
        &[
            ("rain.yml", "name: halves\nedition: \"2026\"\n"),
            (
                "src/main.rn",
                "def half(x : Int64) : Int64\n  expects x % 2 == 0\n  x // 2\nend\n\ndef quarter(x : Int64) : Int64\n  half(half(x))\nend\n\nputs quarter(8)\n",
            ),
        ],
    );
    ok(&["check"], &dir);
    ripple(&dir, &[]);
    edit(
        &dir,
        "src/main.rn",
        "  expects x % 2 == 0\n",
        "  expects x % 2 == 0\n  expects x > 0\n",
    );
    ok(&["check"], &dir);
    let v = ripple(&dir, &[]);
    assert_eq!(v["changed"][0]["change"], "contract", "{v}");
    assert_eq!(item(&v, "quarter")["reason"], "contract", "{v}");
}
