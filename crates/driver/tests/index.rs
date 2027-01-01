//! The definition index (docs/index.md): what `rain check` writes, that it
//! comes out the same when rebuilt, its hashes, the queries that read it,
//! and readers while another process writes.

mod tmp;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Runs `rain` in `dir` with the cache `cache` and extra environment.
fn rain_env(args: &[&str], dir: &Path, cache: &Path, env: &[(&str, &str)]) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .env("RAIN_CACHE_DIR", cache)
        .env_remove("RAIN_INDEX")
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

fn rain(args: &[&str], dir: &Path) -> Output {
    rain_env(args, dir, &dir.join(".cache"), &[])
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

fn json(s: &str) -> serde_json::Value {
    serde_json::from_str(s).unwrap_or_else(|e| panic!("not JSON ({e}):\n{s}"))
}

/// A fresh drop with the given files.
fn scratch(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tmp::fresh(format!("index/{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    dir
}

const MAIN: &str = "\
require \"./cart\"

# Tax for an amount.
# In cents.
def tax_for(amount : Int64) : Int64
  amount // 10
end

def total_with_tax(c : Cart) : Int64 = c.total + tax_for(c.total)

puts total_with_tax(Cart.new([1_i64, 2_i64]))

test \"tax\" do
  assert_eq(tax_for(100), 10)
end
";

const CART: &str = "\
LIMIT = 100_i64

# A cart.
struct Cart
  getter items : Array(Int64)

  def total : Int64
    sum = 0_i64
    @items.each { |x| sum += x }
    sum < LIMIT ? sum : LIMIT
  end

  def count : Int64 = @items.size
end

def even?(n : Int64) : Bool = n == 0 ? true : odd?(n - 1)
def odd?(n : Int64) : Bool = n == 0 ? false : even?(n - 1)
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

/// The index database of the drop at `dir` (its cache's only one).
fn db_file(dir: &Path) -> PathBuf {
    let root = dir.join(".cache").join("index");
    let entries: Vec<PathBuf> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1, "one index: {entries:?}");
    entries[0].join("index.db")
}

/// Every row of every table, in a fixed order.
fn dump(file: &Path) -> String {
    let db = rusqlite::Connection::open(file).unwrap();
    let mut out = String::new();
    for (table, order) in [
        ("meta", "key"),
        ("files", "path"),
        ("definitions", "key"),
        ("dependencies", "from_key, to_drop, to_kind, to_name"),
    ] {
        let mut q = db
            .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
            .unwrap();
        let n = q.column_count();
        let rows = q
            .query_map([], |r| {
                Ok((0..n)
                    .map(|i| match r.get_ref(i).unwrap() {
                        rusqlite::types::ValueRef::Text(t) => {
                            format!("{:?}", String::from_utf8_lossy(t))
                        }
                        v => format!("{v:?}"),
                    })
                    .collect::<Vec<_>>()
                    .join("|"))
            })
            .unwrap();
        for r in rows {
            let r = r.unwrap();
            // What the rows were worked out from (the core library from
            // source or from its interface file) isn't part of them.
            if table == "meta" && r.starts_with("\"inputs\"") {
                continue;
            }
            out.push_str(&format!("{table}: {r}\n"));
        }
    }
    out
}

fn by_key<'a>(listing: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
    listing["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == key)
        .unwrap_or_else(|| panic!("no {key} in {listing}"))
}

#[test]
fn check_writes_every_definition() {
    let dir = shop("check_writes_every_definition");
    ok(&["check"], &dir);
    let v = json(&ok(
        &["query", "definitions", "--format=json", "--from-index"],
        &dir,
    ));
    assert_eq!(v["version"], 2);
    assert_eq!(v["format"], "rain-definitions");
    assert_eq!(v["drop"], "shop");
    let keys: Vec<&str> = v["definitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "shop|LIMIT",
            "shop|Cart",
            "shop|Cart#total/0",
            "shop|Cart#count/0",
            "shop|even?/1",
            "shop|odd?/1",
            "shop|tax_for/1",
            "shop|total_with_tax/1",
            "shop|test \"tax\"",
        ]
    );
    let tax = by_key(&v, "shop|tax_for/1");
    assert_eq!(tax["name"], "tax_for");
    assert_eq!(tax["kind"], "def");
    assert_eq!(tax["file"], "src/main.rn");
    assert_eq!(
        tax["span"],
        serde_json::json!({"line": 5, "col": 1, "end_line": 7, "end_col": 4})
    );
    assert_eq!(tax["doc"], serde_json::json!({"line": 3, "end_line": 4}));
    let cart = by_key(&v, "shop|Cart");
    assert_eq!(cart["kind"], "struct");
    assert_eq!(cart["doc"], serde_json::json!({"line": 3, "end_line": 3}));
    assert_eq!(by_key(&v, "shop|Cart#total/0")["kind"], "method");
    assert_eq!(by_key(&v, "shop|LIMIT")["kind"], "constant");
    assert_eq!(by_key(&v, "shop|test \"tax\"")["kind"], "test");
    // Dependencies after name resolution, other drops' by name and drop.
    let deps = |key: &str| -> Vec<String> {
        by_key(&v, key)["dependencies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                format!(
                    "{} {}|{}",
                    d["kind"].as_str().unwrap(),
                    d["drop"].as_str().unwrap(),
                    d["name"].as_str().unwrap()
                )
            })
            .collect()
    };
    let total_with_tax = deps("shop|total_with_tax/1");
    for want in [
        "function shop|Cart#total/0",
        "function shop|tax_for/1",
        "type shop|Cart",
        "function core|Int64#+/1",
    ] {
        assert!(
            total_with_tax.iter().any(|d| d == want),
            "{want} in {total_with_tax:?}"
        );
    }
    assert!(deps("shop|Cart#total/0").contains(&"constant shop|LIMIT".to_string()));
    assert!(deps("shop|Cart#count/0").contains(&"type shop|Cart".to_string()));
    assert!(deps("shop|Cart").contains(&"type core|Array".to_string()));
    // Recursion: each names the other, not itself.
    assert!(deps("shop|even?/1").contains(&"function shop|odd?/1".to_string()));
    assert!(!deps("shop|even?/1").contains(&"function shop|even?/1".to_string()));
    // Hashes: twenty hex digits each, and distinct definition hashes for
    // a recursive pair.
    for d in v["definitions"].as_array().unwrap() {
        for h in [
            "text_hash",
            "body_hash",
            "signature_hash",
            "definition_hash",
        ] {
            let s = d[h].as_str().unwrap();
            assert_eq!(s.len(), 20, "{h} of {}", d["key"]);
            assert!(s.chars().all(|c| c.is_ascii_hexdigit()));
        }
    }
    assert_ne!(
        by_key(&v, "shop|even?/1")["definition_hash"],
        by_key(&v, "shop|odd?/1")["definition_hash"]
    );
    // One file's definitions.
    let one = json(&ok(
        &["query", "definitions", "src/cart.rn", "--format=json"],
        &dir,
    ));
    assert!(
        one["definitions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|d| d["file"] == "src/cart.rn")
    );
    // Human output: a line each.
    let text = ok(&["query", "definitions", "--from-index"], &dir);
    assert!(text.contains("src/main.rn:5:1 def tax_for  "), "{text}");
    assert_eq!(text.lines().count(), 9);
}

/// A listing's `files` as (path, text hash) pairs.
fn listed_files(v: &serde_json::Value) -> Vec<(String, String)> {
    v["files"]
        .as_array()
        .unwrap_or_else(|| panic!("no files in {v}"))
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap().to_string(),
                f["text_hash"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// What a reader works out from a file's bytes to compare with the
/// listing (docs/index.md, "The listing"): the first 20 hex digits of
/// SHA-256 of the bytes.
fn text_hash_of(file: &Path) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(std::fs::read(file).unwrap());
    digest[..10].iter().map(|b| format!("{b:02x}")).collect()
}

/// The pairs for `paths` in `dir` as they are on disk now.
fn on_disk(dir: &Path, paths: &[&str]) -> Vec<(String, String)> {
    paths
        .iter()
        .map(|p| (p.to_string(), text_hash_of(&dir.join(p))))
        .collect()
}

#[test]
fn listing_says_which_file_texts_it_was_made_from() {
    let main = format!("require \"./notes\"\n{MAIN}");
    let dir = scratch(
        "listing_says_which_file_texts_it_was_made_from",
        &[
            ("rain.yml", "name: shop\nedition: \"2026\"\n"),
            ("src/main.rn", &main),
            ("src/cart.rn", CART),
            // A file with no definitions is listed too.
            ("src/notes.rn", "# Nothing but a comment.\n"),
        ],
    );
    let all = ["src/cart.rn", "src/main.rn", "src/notes.rn"];
    let listing = |args: &[&str]| json(&ok(args, &dir));
    let checked = listing(&["query", "definitions", "--format=json"]);
    assert_eq!(listed_files(&checked), on_disk(&dir, &all));
    let indexed = listing(&["query", "definitions", "--format=json", "--from-index"]);
    assert_eq!(listed_files(&indexed), on_disk(&dir, &all));
    // One file's listing: that file only.
    let one = listing(&["query", "definitions", "src/cart.rn", "--format=json"]);
    assert_eq!(listed_files(&one), on_disk(&dir, &["src/cart.rn"]));

    // An edit nothing has checked: `--from-index` still says the old text,
    // so a reader sees the index is stale.
    let before = on_disk(&dir, &all);
    let cart = CART.replace("@items.size", "@items.size + 0");
    std::fs::write(dir.join("src/cart.rn"), &cart).unwrap();
    let stale = listing(&["query", "definitions", "--format=json", "--from-index"]);
    assert_eq!(listed_files(&stale), before);
    assert_ne!(listed_files(&stale), on_disk(&dir, &all));
    // Checking brings it up to date.
    let fresh = listing(&["query", "definitions", "--format=json"]);
    assert_eq!(listed_files(&fresh), on_disk(&dir, &all));
    let now = on_disk(&dir, &all);

    // A half-typed edit doesn't check, so the index (and `--from-index`)
    // keeps the last clean check's texts.
    std::fs::write(dir.join("src/cart.rn"), format!("{cart}\ndef broken(\n")).unwrap();
    let out = rain(&["query", "definitions", "--format=json"], &dir);
    assert!(!out.status.success());
    let kept = listing(&["query", "definitions", "--format=json", "--from-index"]);
    assert_eq!(listed_files(&kept), now);
    assert_ne!(listed_files(&kept), on_disk(&dir, &all));

    // A file no longer required leaves the list.
    std::fs::write(dir.join("src/cart.rn"), &cart).unwrap();
    std::fs::write(dir.join("src/main.rn"), MAIN).unwrap();
    std::fs::remove_file(dir.join("src/notes.rn")).unwrap();
    let fewer = listing(&["query", "definitions", "--format=json"]);
    assert_eq!(
        listed_files(&fewer),
        on_disk(&dir, &["src/cart.rn", "src/main.rn"])
    );
}

#[test]
fn rebuilt_index_is_the_same() {
    let dir = shop("rebuilt_index_is_the_same");
    ok(&["check"], &dir);
    let file = db_file(&dir);
    let first = dump(&file);
    // The second check reads the core library from its interface file,
    // written by the first: the same rows.
    ok(&["check"], &dir);
    let first = {
        let again = dump(&file);
        let strip = |s: &str| {
            s.lines()
                .filter(|l| !l.starts_with("meta: \"inputs\""))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(strip(&again), strip(&first));
        again
    };
    // Unchanged: nothing worked out or written, the same rows.
    let out = rain_env(
        &["check"],
        &dir,
        &dir.join(".cache"),
        &[("RAIN_TIMINGS", "1")],
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("index: unchanged"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(dump(&file), first);
    // Deleted, while the check cache leaves every clean body out: the
    // records' references stand in for them.
    std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    let out = rain_env(
        &["check"],
        &dir,
        &dir.join(".cache"),
        &[("RAIN_TIMINGS", "1")],
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cache reused"), "{err}");
    assert_eq!(dump(&file), first, "rebuilt with the check cache");
    // From nothing at all.
    std::fs::remove_dir_all(dir.join(".cache")).unwrap();
    ok(&["check"], &dir);
    assert_eq!(dump(&file), first, "rebuilt from an empty cache");
    // Without interface files (the core library from source).
    std::fs::remove_dir_all(dir.join(".cache")).unwrap();
    let out = rain_env(
        &["check"],
        &dir,
        &dir.join(".cache"),
        &[("RAIN_INTERFACES", "0")],
    );
    assert!(out.status.success());
    let other = dump(&file);
    // The core library then counts by the compiler's version, so only
    // definition hashes may differ.
    let strip = |s: &str| -> Vec<String> {
        s.lines()
            .filter(|l| !l.starts_with("meta: \"inputs\"") && !l.starts_with("files:"))
            .map(|l| {
                if l.starts_with("definitions:") {
                    let parts: Vec<&str> = l.split('|').collect();
                    parts[..parts.len() - 2].join("|")
                } else {
                    l.to_string()
                }
            })
            .collect()
    };
    assert_eq!(strip(&other), strip(&first));
    // RAIN_INDEX=0 writes none.
    std::fs::remove_dir_all(dir.join(".cache")).unwrap();
    let out = rain_env(
        &["check"],
        &dir,
        &dir.join(".cache"),
        &[("RAIN_INDEX", "0")],
    );
    assert!(out.status.success());
    assert!(!dir.join(".cache").join("index").exists());
}

#[test]
fn only_changed_definitions_are_written() {
    let dir = shop("only_changed_definitions_are_written");
    ok(&["check"], &dir);
    let before = json(&ok(
        &["query", "definitions", "--format=json", "--from-index"],
        &dir,
    ));
    // A body nothing else names: only its row is written again; the type
    // around it and what follows in the file only move.
    let cart = CART.replace("@items.size", "@items.size + 0");
    std::fs::write(dir.join("src/cart.rn"), &cart).unwrap();
    let out = rain_env(
        &["check"],
        &dir,
        &dir.join(".cache"),
        &[("RAIN_TIMINGS", "1")],
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("index: 1 definitions written, 3 moved"),
        "{err}"
    );
    let after = json(&ok(
        &["query", "definitions", "--format=json", "--from-index"],
        &dir,
    ));
    let h = |v: &serde_json::Value, k: &str, which: &str| by_key(v, k)[which].clone();
    assert_ne!(
        h(&before, "shop|Cart#count/0", "body_hash"),
        h(&after, "shop|Cart#count/0", "body_hash")
    );
    assert_eq!(
        h(&before, "shop|Cart#count/0", "signature_hash"),
        h(&after, "shop|Cart#count/0", "signature_hash")
    );
    for k in [
        "shop|Cart",
        "shop|Cart#total/0",
        "shop|tax_for/1",
        "shop|total_with_tax/1",
    ] {
        assert_eq!(
            h(&before, k, "definition_hash"),
            h(&after, k, "definition_hash"),
            "{k}"
        );
    }
}

#[test]
fn definition_hashes_follow_what_they_name() {
    let dir = shop("definition_hashes_follow_what_they_name");
    let before = json(&ok(&["query", "definitions", "--format=json"], &dir));
    std::fs::write(
        dir.join("src/main.rn"),
        MAIN.replace("amount // 10", "amount // 8"),
    )
    .unwrap();
    let after = json(&ok(&["query", "definitions", "--format=json"], &dir));
    let h = |v: &serde_json::Value, k: &str, which: &str| by_key(v, k)[which].clone();
    // The edited body.
    assert_ne!(
        h(&before, "shop|tax_for/1", "body_hash"),
        h(&after, "shop|tax_for/1", "body_hash")
    );
    assert_ne!(
        h(&before, "shop|tax_for/1", "text_hash"),
        h(&after, "shop|tax_for/1", "text_hash")
    );
    assert_eq!(
        h(&before, "shop|tax_for/1", "signature_hash"),
        h(&after, "shop|tax_for/1", "signature_hash")
    );
    // Everything that names it, directly or not, has a new definition
    // hash, with the same body.
    for k in [
        "shop|tax_for/1",
        "shop|total_with_tax/1",
        "shop|test \"tax\"",
    ] {
        assert_ne!(
            h(&before, k, "definition_hash"),
            h(&after, k, "definition_hash"),
            "{k}"
        );
    }
    assert_eq!(
        h(&before, "shop|total_with_tax/1", "body_hash"),
        h(&after, "shop|total_with_tax/1", "body_hash")
    );
    // The rest is as it was.
    for k in [
        "shop|Cart",
        "shop|Cart#total/0",
        "shop|LIMIT",
        "shop|even?/1",
    ] {
        assert_eq!(
            h(&before, k, "definition_hash"),
            h(&after, k, "definition_hash"),
            "{k}"
        );
    }
    // A comment above, moving everything down: no hash changes, spans do.
    std::fs::write(
        dir.join("src/main.rn"),
        format!("# moved\n\n{}", MAIN.replace("amount // 10", "amount // 8")),
    )
    .unwrap();
    let moved = json(&ok(&["query", "definitions", "--format=json"], &dir));
    for d in after["definitions"].as_array().unwrap() {
        let k = d["key"].as_str().unwrap();
        for which in [
            "text_hash",
            "body_hash",
            "signature_hash",
            "definition_hash",
        ] {
            assert_eq!(h(&after, k, which), h(&moved, k, which), "{k} {which}");
        }
    }
    assert_eq!(by_key(&moved, "shop|tax_for/1")["span"]["line"], 7);
}

#[test]
fn changed_lists_added_removed_renamed_and_changed() {
    let dir = shop("changed_lists_added_removed_renamed_and_changed");
    let old = ok(&["query", "definitions", "--format=json"], &dir);
    std::fs::write(dir.join("old.json"), &old).unwrap();
    let snap = dir.join("old.db");
    ok(&["query", "snapshot", snap.to_str().unwrap()], &dir);
    assert!(
        !rain(&["query", "snapshot", snap.to_str().unwrap()], &dir)
            .status
            .success(),
        "an existing file is kept"
    );
    let main = MAIN.replace("amount // 10", "amount // 8").replace(
        "def total_with_tax(c : Cart) : Int64",
        "def total_with_tax(c : Cart, extra : Int64 = 0) : Int64",
    );
    let cart = CART
        .replace("def count : Int64", "def size : Int64")
        .replace(
            "def odd?(n : Int64) : Bool = n == 0 ? false : even?(n - 1)\n",
            "def odd?(n : Int64) : Bool = !even?(n)\ndef zero : Int64 = 0\n",
        )
        .replace("LIMIT = 100_i64\n", "");
    let cart = cart.replace("sum < LIMIT ? sum : LIMIT", "sum");
    std::fs::write(dir.join("src/main.rn"), main).unwrap();
    std::fs::write(dir.join("src/cart.rn"), cart).unwrap();
    for against in ["old.json", "old.db"] {
        let v = json(&ok(&["query", "changed", against, "--format=json"], &dir));
        let keys = |list: &str| -> Vec<String> {
            v[list]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| d["key"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(keys("added"), ["shop|zero/0"], "{v}");
        assert_eq!(keys("removed"), ["shop|LIMIT"]);
        assert_eq!(v["renamed"][0]["from"]["key"], "shop|Cart#count/0");
        assert_eq!(v["renamed"][0]["to"]["key"], "shop|Cart#size/0");
        assert_eq!(v["renamed"][0]["signature_changed"], false);
        // A new parameter changes the key (`/2`): the same body under it.
        assert_eq!(v["renamed"][1]["from"]["key"], "shop|total_with_tax/1");
        assert_eq!(v["renamed"][1]["to"]["key"], "shop|total_with_tax/2");
        assert_eq!(v["renamed"][1]["signature_changed"], true);
        assert_eq!(v["renamed"].as_array().unwrap().len(), 2);
        let changed: Vec<(String, bool, bool)> = v["changed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                (
                    d["key"].as_str().unwrap().to_string(),
                    d["body"].as_bool().unwrap(),
                    d["signature"].as_bool().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            changed,
            [
                ("shop|Cart#total/0".to_string(), true, false),
                ("shop|odd?/1".to_string(), true, false),
                ("shop|tax_for/1".to_string(), true, false),
            ]
        );
        let through = keys("dependencies_changed");
        assert!(through.contains(&"shop|even?/1".to_string()), "{through:?}");
        assert!(
            through.contains(&"shop|test \"tax\"".to_string()),
            "{through:?}"
        );
    }
    // Two listings, and no change.
    std::fs::write(
        dir.join("new.json"),
        ok(&["query", "definitions", "--format=json"], &dir),
    )
    .unwrap();
    assert_eq!(
        ok(&["query", "changed", "new.json", "new.json"], &dir),
        "no definitions changed\n"
    );
    let text = ok(&["query", "changed", "old.json", "new.json"], &dir);
    assert!(
        text.contains("renamed  method Cart#count -> Cart#size"),
        "{text}"
    );
    assert!(
        text.contains("changed  def tax_for (body; src/main.rn:5:1)"),
        "{text}"
    );
    // Not a listing.
    std::fs::write(dir.join("junk.json"), "{}").unwrap();
    let out = rain(&["query", "changed", "junk.json"], &dir);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("isn't a definition listing"));
}

#[test]
fn dependents_and_callers() {
    let dir = shop("dependents_and_callers");
    let names = |out: &str| -> Vec<String> {
        json(out)["dependents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap().to_string())
            .collect()
    };
    let direct = ok(&["query", "dependents", "tax_for", "--format=json"], &dir);
    assert_eq!(names(&direct), ["total_with_tax", "test \"tax\""]);
    let all = ok(
        &[
            "query",
            "dependents",
            "LIMIT",
            "--all",
            "--format=json",
            "--from-index",
        ],
        &dir,
    );
    assert_eq!(names(&all), ["Cart#total", "total_with_tax"]);
    assert_eq!(json(&all)["dependents"][1]["depth"], 2);
    // A type: its methods and what names it.
    let cart = ok(
        &[
            "query",
            "dependents",
            "Cart",
            "--format=json",
            "--from-index",
        ],
        &dir,
    );
    assert_eq!(names(&cart), ["Cart#total", "Cart#count", "total_with_tax"]);
    // Callers: calls only.
    let callers = ok(
        &[
            "query",
            "callers",
            "Cart#total",
            "--format=json",
            "--from-index",
        ],
        &dir,
    );
    assert_eq!(names(&callers), ["total_with_tax"]);
    let out = rain(&["query", "callers", "LIMIT", "--from-index"], &dir);
    assert!(!out.status.success());
    // Another drop's name.
    let size = ok(
        &[
            "query",
            "callers",
            "Array#size",
            "--format=json",
            "--from-index",
        ],
        &dir,
    );
    assert_eq!(names(&size), ["Cart#count"]);
    let text = ok(
        &["query", "dependents", "tax_for", "--all", "--from-index"],
        &dir,
    );
    assert_eq!(
        text,
        "src/main.rn:9:1 def total_with_tax\nsrc/main.rn:13:1 test test \"tax\"\n"
    );
    let out = rain(&["query", "dependents", "nope", "--from-index"], &dir);
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("nothing in the definition index is named `nope`")
    );
}

#[test]
fn readers_work_while_another_process_writes() {
    let dir = shop("readers_work_while_another_process_writes");
    ok(&["check"], &dir);
    let file = db_file(&dir);
    let before = ok(
        &["query", "definitions", "--format=json", "--from-index"],
        &dir,
    );
    // Another process holds the write lock, mid-update.
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch("BEGIN IMMEDIATE; DELETE FROM dependencies; DELETE FROM definitions;")
        .unwrap();
    // Readers see the last committed rows.
    assert_eq!(
        ok(
            &["query", "definitions", "--format=json", "--from-index"],
            &dir
        ),
        before
    );
    // A check waits a little, then leaves the index for the next check.
    std::fs::write(
        dir.join("src/main.rn"),
        MAIN.replace("amount // 10", "amount // 8"),
    )
    .unwrap();
    let out = rain_env(
        &["check"],
        &dir,
        &dir.join(".cache"),
        &[("RAIN_TIMINGS", "1")],
    );
    assert!(out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("index not updated"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    db.execute_batch("ROLLBACK").unwrap();
    drop(db);
    let after = json(&ok(&["query", "definitions", "--format=json"], &dir));
    assert_ne!(json(&before), after);
    assert_eq!(by_key(&after, "shop|tax_for/1")["key"], "shop|tax_for/1");
}

#[test]
fn queries_report_errors_and_a_missing_index() {
    let dir = shop("queries_report_errors_and_a_missing_index");
    let out = rain(&["query", "definitions", "--from-index"], &dir);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("run `rain check` first"));
    std::fs::write(
        dir.join("src/main.rn"),
        MAIN.replace("amount // 10", "amount // nope"),
    )
    .unwrap();
    let out = rain(&["query", "definitions"], &dir);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E0"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

// ---------------------------------------------------------------------
// `rain test --cached` (docs/testing.md, "Cached tests").

const LIB: &str = "\
abstract class Shape
  abstract def area : Int64
end

class Square < Shape
  getter side : Int64

  def area : Int64 = side * side
end

struct Money
  getter cents : Int64

  def to_s : String = \"$#{cents}\"
end

def double(n : Int64) : Int64 = n * 2

def triple(n : Int64) : Int64 = n * 3

def area_of(s : Shape) : Int64 = s.area

def now_seconds : Int64 = Os.clock_mono // 1_000_000_000
";

const TESTS: &str = "\
test \"doubles\" do
  assert_eq(double(2), 4)
end

test \"triples\" do
  assert_eq(triple(2), 6)
end

test \"areas\" do
  assert_eq(area_of(Square.new(3)), 9)
end

test \"money\" do
  assert_eq(\"#{Money.new(5)}\", \"$5\")
end

test \"clock\" do
  assert(now_seconds > 0)
end

property \"doubling is even\" do |n : Int32|
  assert_eq(double(n.to_i64) % 2, 0)
end
";

fn tested(name: &str, manifest_extra: &str) -> PathBuf {
    scratch(
        name,
        &[
            (
                "rain.yml",
                &format!("name: calc\nedition: \"2026\"\n{manifest_extra}"),
            ),
            ("src/calc.rn", &format!("{LIB}\n{TESTS}")),
        ],
    )
}

/// `rain test --format=json`'s tests: name, whether cached, and the
/// cache's note.
fn run_tests(dir: &Path, args: &[&str]) -> (Vec<(String, bool, String)>, serde_json::Value) {
    let mut all = vec!["test", "--format=json", "--jobs", "1"];
    all.extend_from_slice(args);
    let v = json(&ok(&all, dir));
    let tests = v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["name"].as_str().unwrap().to_string(),
                t["cached"].as_bool().unwrap_or(false),
                t["cache"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    (tests, v["summary"].clone())
}

fn cached_names(tests: &[(String, bool, String)]) -> Vec<&str> {
    tests.iter().filter(|t| t.1).map(|t| t.0.as_str()).collect()
}

#[test]
fn cached_tests_rerun_only_what_changed() {
    let dir = tested("cached_tests_rerun_only_what_changed", "");
    // Plain `rain test` is as before: no cache fields.
    let v = json(&ok(&["test", "--format=json"], &dir));
    assert!(v["summary"].get("cached").is_none(), "{v}");
    assert!(v["tests"][0].get("cached").is_none());
    let (first, summary) = run_tests(&dir, &["--cached"]);
    assert_eq!(first.len(), 6);
    assert!(cached_names(&first).is_empty(), "{first:?}");
    assert_eq!(summary["cached"], 0);
    // Unchanged: every test that doesn't reach the monotonic clock (real
    // in tests, unlike the wall clock) is cached.
    let (second, summary) = run_tests(&dir, &["--cached"]);
    assert_eq!(
        cached_names(&second),
        ["doubles", "triples", "areas", "money", "doubling is even"]
    );
    assert_eq!(summary["cached"], 5);
    assert_eq!(summary["passed"], 6);
    let clock = second.iter().find(|t| t.0 == "clock").unwrap();
    assert_eq!(clock.2, "outside world: time");
    // Human output says which.
    let text = ok(&["test", "--cached", "--jobs", "1"], &dir);
    assert!(text.contains("doubles ... ok (cached)"), "{text}");
    assert!(
        text.contains("6 tests: 6 passed (5 cached), 0 failed"),
        "{text}"
    );
    assert!(
        text.contains("1 test reaches the world outside the program (time)"),
        "{text}"
    );
    // One function's body: only the test reaching it runs.
    std::fs::write(
        dir.join("src/calc.rn"),
        format!("{}\n{TESTS}", LIB.replace("n * 3", "n + n + n")),
    )
    .unwrap();
    let (t, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(
        cached_names(&t),
        ["doubles", "areas", "money", "doubling is even"]
    );
    // A method reached through an abstract method.
    std::fs::write(
        dir.join("src/calc.rn"),
        format!(
            "{}\n{TESTS}",
            LIB.replace("n * 3", "n + n + n")
                .replace("side * side", "side * side + 0")
        ),
    )
    .unwrap();
    let (t, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(
        cached_names(&t),
        ["doubles", "triples", "money", "doubling is even"]
    );
    // A method the compiler calls (interpolation's `to_s`).
    std::fs::write(
        dir.join("src/calc.rn"),
        format!(
            "{}\n{TESTS}",
            LIB.replace("n * 3", "n + n + n")
                .replace("side * side", "side * side + 0")
                .replace("\"$#{cents}\"", "\"$\" + cents.to_s")
        ),
    )
    .unwrap();
    let (t, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(
        cached_names(&t),
        ["doubles", "triples", "areas", "doubling is even"]
    );
    // Another seed is other inputs for a property test.
    let (t, _) = run_tests(&dir, &["--cached", "--seed", "7"]);
    assert!(!cached_names(&t).contains(&"doubling is even"), "{t:?}");
    // `--release` is other flags.
    let (t, _) = run_tests(&dir, &["--cached", "--release"]);
    assert!(cached_names(&t).is_empty(), "{t:?}");
}

#[test]
fn failing_tests_always_run() {
    let dir = tested("failing_tests_always_run", "");
    std::fs::write(
        dir.join("src/calc.rn"),
        format!("{}\n{TESTS}", LIB.replace("n * 2", "n * 2 + 1")),
    )
    .unwrap();
    for _ in 0..2 {
        let out = rain(&["test", "--cached", "--format=json", "--jobs", "1"], &dir);
        assert!(!out.status.success());
        let v = json(&String::from_utf8_lossy(&out.stdout));
        let doubles = v["tests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "doubles")
            .unwrap()
            .clone();
        assert_eq!(doubles["passed"], false);
        assert_eq!(doubles["cached"], false);
    }
}

#[test]
fn rain_yml_makes_cached_tests_the_default() {
    let dir = tested(
        "rain_yml_makes_cached_tests_the_default",
        "test:\n  cached: true\n  cache_outside: [time]\n",
    );
    let (first, _) = run_tests(&dir, &[]);
    assert!(cached_names(&first).is_empty());
    // The drop accepts the clock: that test is cached too.
    let (second, _) = run_tests(&dir, &[]);
    assert_eq!(cached_names(&second).len(), 6, "{second:?}");
    // `--no-cache` runs them all.
    let (third, summary) = run_tests(&dir, &["--no-cache"]);
    assert!(cached_names(&third).is_empty());
    assert!(summary.get("cached").is_none());
}

/// A C function its drop marks `@[NoOutside]` doesn't make a test always
/// run (decision 3a); one without the mark does, and `rain audit` names
/// the marked ones.
#[test]
fn c_functions_marked_no_outside_keep_tests_cached() {
    let dir = scratch(
        "c_functions_marked_no_outside",
        &[
            (
                "rain.yml",
                "name: cfun\nedition: \"2026\"\ncapabilities: [ffi]\n",
            ),
            (
                "src/cfun.rn",
                "lib LibC
  @[NoOutside]
  fun abs(n : Int32) : Int32
  fun getpid : Int32
end

def magnitude(n : Int32) : Int32
  unsafe do
    LibC.abs(n)
  end
end

def pid : Int32
  unsafe do
    LibC.getpid
  end
end

test \"marked\" do
  assert magnitude(-3) == 3
end

test \"unmarked\" do
  assert pid > 0
end
",
            ),
        ],
    );
    let (first, _) = run_tests(&dir, &["--cached"]);
    assert!(cached_names(&first).is_empty(), "{first:?}");
    let (second, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(cached_names(&second), ["marked"], "{second:?}");
    let unmarked = second.iter().find(|t| t.0 == "unmarked").unwrap();
    assert_eq!(unmarked.2, "outside world: ffi", "{second:?}");
    let audit = ok(&["audit"], &dir);
    assert!(
        audit.contains("(@[NoOutside]; cached tests may use them): abs"),
        "{audit}"
    );
}

/// A test sees a fixed wall clock, seeded random bytes and an empty
/// environment, so reading them doesn't stop its result being cached; a test
/// that asks for the real ones always runs (cache phase 4, decision 4a).
#[test]
fn tests_see_a_fixed_clock_seeded_randomness_and_no_environment() {
    let dir = scratch(
        "tests_see_a_world_of_their_own",
        &[
            (
                "rain.yml",
                "name: world\nedition: \"2026\"\ncapabilities: [env, fs.read]\n",
            ),
            (
                "src/world.rn",
                "def stamp : String = Time.utc.to_s(\"%Y-%m-%d %H:%M:%S.%6N\")
def token : String = Random.secure_hex(8)
def home : String? = ENV[\"HOME\"]?

test \"clock\" do
  assert stamp == \"2027-01-01 00:00:00.000000\"
  _ = sleep(1.milliseconds)
  assert stamp == \"2027-01-01 00:00:00.001001\"
  Time.advance_test_clock(1.hour)
  assert stamp == \"2027-01-01 01:00:00.001002\"
end

test \"random\" do
  first = token
  assert first == \"ea67a04d46f3a26e\"
  assert token != first
end

test \"env\" do
  assert home.nil?
  assert ENV.keys.empty?
  ENV.set(\"HOME\", \"/x\")
  assert home == \"/x\"
  ENV.delete(\"HOME\")
  assert home.nil?
end

test \"zone\" do
  assert Time::Location.local.name == \"UTC\"
end

test \"real\" do
  Time.use_real_clock
  Random.use_real_source
  ENV.use_real
  assert !home.nil?
  assert !stamp.starts_with?(\"2027-01-01 00:00:00\")
  assert token != \"ea67a04d46f3a26e\"
end
",
            ),
        ],
    );
    // `run_tests` requires every test to pass; the first run caches none.
    let (first, _) = run_tests(&dir, &["--cached"]);
    assert!(cached_names(&first).is_empty(), "{first:?}");
    let (second, _) = run_tests(&dir, &["--cached"]);
    // The zone test reads zone files no more than its own (in-memory)
    // files.
    assert_eq!(
        cached_names(&second),
        ["clock", "random", "env", "zone"],
        "{second:?}"
    );
    let real = second.iter().find(|t| t.0 == "real").unwrap();
    assert_eq!(real.2, "outside world: env, random, time", "{second:?}");
    // `rain audit` lists the test that asks for the real world (guardrail 3).
    let audit = ok(&["audit"], &dir);
    assert!(
        audit.contains("test \"real\" at src/world.rn:")
            && audit.contains("uses the real clock, environment, random instead of the test's own"),
        "{audit}"
    );
    assert!(!audit.contains("test \"clock\""), "{audit}");
}

/// A test has files of its own, in memory:
/// it reads its drop's files, what it writes stays in
/// memory, and it can be cached without `cache_outside`, until a real file
/// it read changes. `File.use_real` gives it the real ones, and a test that
/// can run programs has them from its start.
#[test]
fn tests_have_files_of_their_own() {
    let dir = scratch(
        "tests_have_files_of_their_own",
        &[
            (
                "rain.yml",
                "name: files\nedition: \"2026\"\ncapabilities: [env, exec, fs.read, fs.write]\n",
            ),
            ("test/fixtures/greeting.txt", "hello\n"),
            (
                "src/files.rn",
                "def fixture : String = \"test/fixtures/greeting.txt\"

test \"memory\" do
  dir = File.join(Dir.tempdir, \"made\")
  assert Dir.mkdir(dir).nil?
  path = File.join(dir, \"a.txt\")
  assert File.write(path, \"one\").nil?
  assert File.write(path, \"two\", mode: \"a\").nil?
  assert File.read(path) == \"onetwo\"
  assert File.symlink(path, File.join(dir, \"link\")).nil?
  assert File.read(File.join(dir, \"link\")) == \"onetwo\"
  assert Dir.children(dir) == [\"a.txt\", \"link\"]
  # The test's clock gives files their times.
  info = File.info(path)
  assert info.is_a?(File::Info) && info.modification_time.year == 2027
  # Errors and permissions are the real ones'.
  missing = File.read(File.join(dir, \"missing\"))
  assert missing.is_a?(IoError) && missing.not_found?
  assert File.chmod(path, 0o444).nil?
  assert File.write(path, \"three\").is_a?(IoError)
  # Its names are the same on every run.
  puts File.tempname(\"t\", \".txt\")
end

test \"fixture\" do
  assert File.read(fixture) == \"hello\\n\"
  assert File.write(fixture, \"changed\").nil?
  assert File.read(fixture) == \"changed\"
  assert File.delete(fixture).nil?
  assert !File.exists?(fixture)
  assert !File.exists?(\"/etc/hosts\")
end

test \"real\" do
  File.use_real
  assert File.exists?(fixture)
end

test \"runs a program\" do
  path = File.join(Dir.tempdir, \"rain-files-test-#{Random.secure_hex(4)}.txt\")
  assert File.write(path, \"seen\").nil?
  r = Process.run(\"cat\", [path])
  assert r.is_a?(ProcessResult) && r.output == \"seen\"
  assert File.delete(path).nil?
end
",
            ),
        ],
    );
    let (first, _) = run_tests(&dir, &["--cached"]);
    assert!(cached_names(&first).is_empty(), "{first:?}");
    // Nothing the tests wrote reached the drop.
    let fixture = dir.join("test/fixtures/greeting.txt");
    assert_eq!(std::fs::read_to_string(&fixture).unwrap(), "hello\n");
    assert!(!dir.join("made").exists());
    let v = json(&ok(&["test", "--format=json", "--filter", "memory"], &dir));
    assert_eq!(
        v["tests"][0]["output"], "/tmp/t-20270101-0-tc4c384q.txt\n",
        "{v}"
    );
    let (second, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(cached_names(&second), ["memory", "fixture"], "{second:?}");
    let note = |tests: &[(String, bool, String)], name: &str| {
        tests.iter().find(|t| t.0 == name).unwrap().2.clone()
    };
    assert_eq!(note(&second, "real"), "outside world: fs.read");
    assert_eq!(
        note(&second, "runs a program"),
        "outside world: exec, fs.read, fs.write, time",
        "{second:?}"
    );
    // A real file the test read changed: it runs again.
    std::fs::write(&fixture, "hello\n").unwrap();
    let (third, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(cached_names(&third), ["memory", "fixture"], "{third:?}");
    std::fs::write(dir.join("test/fixtures/other.txt"), "x").unwrap();
    std::fs::write(&fixture, "hi\n").unwrap();
    let out = rain(&["test", "--cached", "--format=json", "--jobs", "1"], &dir);
    let v = json(&String::from_utf8_lossy(&out.stdout));
    let fixture_test = v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "fixture")
        .unwrap()
        .clone();
    assert_eq!(fixture_test["cached"], false, "{v}");
    assert_eq!(fixture_test["passed"], false, "{v}");
    assert_eq!(cached_names(&run_tests_names(&v)), ["memory"], "{v}");
    // `rain audit` lists the test that asks for the real files.
    let audit = ok(&["audit"], &dir);
    assert!(
        audit.contains("test \"real\" at src/files.rn:")
            && audit.contains("uses the real files instead of the test's own"),
        "{audit}"
    );
}

/// The tests of a `rain test --format=json` answer, as [`run_tests`]
/// gives them.
fn run_tests_names(v: &serde_json::Value) -> Vec<(String, bool, String)> {
    v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["name"].as_str().unwrap().to_string(),
                t["cached"].as_bool().unwrap_or(false),
                t["cache"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

/// The world a test sees is only in programs `rain test` builds: a program
/// `rain build` makes, release or dev, has none of its code or data,
/// and moving the
/// clock there panics.
#[test]
fn built_programs_have_no_test_world() {
    let dir = scratch(
        "built_programs_have_no_test_world",
        &[
            ("rain.yml", "name: shipped\nedition: \"2026\"\n"),
            (
                "src/shipped.rn",
                "if ARGV.includes?(\"advance\")
  Time.advance_test_clock(1.hour)
end
puts Random.secure_hex(8)
puts Time.utc.year

test \"seeded\" do
  assert Random.secure_hex(8) == \"ea67a04d46f3a26e\"
end
",
            ),
        ],
    );
    // The test world's clock start (2027-01-01) and seed, as they sit in
    // its data.
    let start = (1_798_761_600_i64 * 1_000_000_000).to_le_bytes();
    let seed = 0x5241_494e_5445_5354_u64.to_le_bytes();
    let has = |bytes: &[u8], pat: &[u8]| bytes.windows(pat.len()).any(|w| w == pat);
    // A test binary has them (so the search finds what it looks for).
    let (t, _) = run_tests(&dir, &[]);
    assert_eq!(t.len(), 1);
    let test_bin = std::fs::read_dir(dir.join(".cache/test"))
        .unwrap()
        .flatten()
        .map(|e| e.path().join("shipped"))
        .find(|p| p.is_file())
        .expect("the test binary");
    let bytes = std::fs::read(&test_bin).unwrap();
    assert!(has(&bytes, &start) && has(&bytes, &seed));
    for flags in [&["build"][..], &["build", "--fast"][..]] {
        ok(flags, &dir);
        let bin = dir.join("bin/shipped");
        let bytes = std::fs::read(&bin).unwrap();
        assert!(
            !has(&bytes, &start),
            "{flags:?}: the test clock's start is in the program"
        );
        assert!(
            !has(&bytes, &seed),
            "{flags:?}: the test seed is in the program"
        );
        if let Ok(out) = Command::new("nm").arg("-a").arg(&bin).output() {
            let names = String::from_utf8_lossy(&out.stdout);
            assert!(!names.contains("test_world"), "{flags:?}:\n{names}");
        }
        // Its random bytes and clock are the real ones.
        let out = Command::new(&bin).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.starts_with("ea67a04d46f3a26e"), "{flags:?}: {text}");
        assert!(text.contains("\n20"), "{flags:?}: {text}");
        // Moving the clock outside a test panics.
        let out = Command::new(&bin).arg("advance").output().unwrap();
        assert_eq!(out.status.code(), Some(101), "{flags:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("moves only a test's own clock"),
            "{flags:?}: {err}"
        );
    }
}

#[test]
fn fuzz_tests_are_never_cached() {
    let dir = scratch(
        "fuzz_tests_are_never_cached",
        &[
            ("rain.yml", "name: fz\nedition: \"2026\"\n"),
            (
                "src/fz.rn",
                "def first(data : Array(UInt8)) : Int64 = data.size\n\nfuzz \"never panics\" do |data : Array(UInt8)|\n  first(data)\nend\n",
            ),
        ],
    );
    for _ in 0..2 {
        let (t, _) = run_tests(&dir, &["--cached"]);
        assert_eq!(t, [("never panics".to_string(), false, "fuzz".to_string())]);
    }
}

#[test]
fn refs_and_affected_check_only_what_matters() {
    let dir = shop("refs_and_affected_check_only_what_matters");
    let names = [
        "tax_for",
        "Cart",
        "Cart#total",
        "Cart#items",
        "Cart.new",
        "LIMIT",
        "odd?",
        "Int64#+",
    ];
    // With no records every body is checked: the answers to match.
    let full: Vec<String> = names
        .iter()
        .map(|n| ok(&["query", "refs", n, "--format=json"], &dir))
        .collect();
    ok(&["check"], &dir);
    for (n, want) in names.iter().zip(&full) {
        let out = rain_env(
            &["query", "refs", n, "--format=json"],
            &dir,
            &dir.join(".cache"),
            &[("RAIN_TIMINGS", "1")],
        );
        assert_eq!(&String::from_utf8_lossy(&out.stdout), want, "refs {n}");
        // Bodies that don't name it were left out.
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("query left out "),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let left_out = |args: &[&str]| -> usize {
        let out = rain_env(args, &dir, &dir.join(".cache"), &[("RAIN_TIMINGS", "1")]);
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .find(|l| l.contains("query left out "))
            .unwrap_or_else(|| panic!("{err}"));
        line.split("left out ")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap()
            .parse()
            .unwrap()
    };
    assert!(left_out(&["query", "refs", "LIMIT"]) > 1000);
    // Nothing changed: `affected` checks almost nothing either (intrinsics
    // without records don't count as changed).
    assert!(left_out(&["query", "affected"]) > 1000);
    // An edit inside a body: what changed, its callers (whose bodies are
    // unchanged and were left out by the check), and the tests reaching it.
    std::fs::write(
        dir.join("src/cart.rn"),
        CART.replace("sum += x", "sum += x + 0"),
    )
    .unwrap();
    let v = json(&ok(&["query", "affected", "--format=json"], &dir));
    let list = |k: &str| -> Vec<String> {
        v[k].as_array()
            .unwrap()
            .iter()
            .map(|x| x["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(list("changed"), ["Cart#total"]);
    assert_eq!(list("callers"), ["total_with_tax", "main"]);
    assert_eq!(v["declarations_changed"], false);
    std::fs::write(
        dir.join("src/main.rn"),
        MAIN.replace("amount // 10", "amount // 8"),
    )
    .unwrap();
    let v = json(&ok(&["query", "affected", "--format=json"], &dir));
    let list = |k: &str| -> Vec<String> {
        v[k].as_array()
            .unwrap()
            .iter()
            .map(|x| x["name"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(list("changed"), ["tax_for", "Cart#total"]);
    assert_eq!(list("callers"), ["total_with_tax", "main"]);
    assert_eq!(list("tests"), ["tax"]);
    // A declaration's change: every text compared as before.
    std::fs::write(
        dir.join("src/cart.rn"),
        CART.replace("def count : Int64", "def count(k : Int64 = 1) : Int64"),
    )
    .unwrap();
    let v = json(&ok(&["query", "affected", "--format=json"], &dir));
    assert_eq!(v["declarations_changed"], true);
    assert!(
        v["changed"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["name"] == "Cart#count"),
        "{v}"
    );
}

#[test]
fn undoing_an_edit_finds_the_earlier_result() {
    let dir = tested("undoing_an_edit_finds_the_earlier_result", "");
    run_tests(&dir, &["--cached"]);
    std::fs::write(
        dir.join("src/calc.rn"),
        format!("{}\n{TESTS}", LIB.replace("n * 3", "n + n + n")),
    )
    .unwrap();
    let (t, _) = run_tests(&dir, &["--cached"]);
    assert!(!cached_names(&t).contains(&"triples"));
    std::fs::write(dir.join("src/calc.rn"), format!("{LIB}\n{TESTS}")).unwrap();
    let (t, _) = run_tests(&dir, &["--cached"]);
    assert!(cached_names(&t).contains(&"triples"), "{t:?}");
}

#[test]
fn dispatch_reaches_only_types_that_can_exist() {
    // Two implementations of one abstract method; only one reads a (real)
    // file.
    let src = "\
abstract class Source
  abstract def read : String
end

class Fixed < Source
  def read : String = \"fixed\"
end

class FromFile < Source
  getter path : String

  def read : String
    File.use_real
    File.exists?(path) ? \"yes\" : \"no\"
  end
end

def first_of(s : Source) : String = s.read

test \"fixed\" do
  assert_eq(first_of(Fixed.new), \"fixed\")
end

test \"from a file\" do
  assert_eq(first_of(FromFile.new(\"/no/such/file\")), \"no\")
end
";
    let dir = scratch(
        "dispatch_reaches_only_types_that_can_exist",
        &[
            (
                "rain.yml",
                "name: src\nedition: \"2026\"\ncapabilities: [fs.read]\n",
            ),
            ("src/src.rn", src),
        ],
    );
    let (first, _) = run_tests(&dir, &["--cached"]);
    let note = |name: &str| first.iter().find(|t| t.0 == name).unwrap().2.clone();
    assert_eq!(note("fixed"), "miss", "{first:?}");
    assert_eq!(note("from a file"), "outside world: fs.read");
    let (second, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(cached_names(&second), ["fixed"]);
}

/// Audit T-4: a snapshot shipped in a drop is
/// opened with SQLite, and a "table" in it can be a view whose SQL runs on
/// every read. One over an endless recursive query hung `rain query
/// changed` (read-only `rain mcp` runs it) while it took all the memory
/// there was. Views, triggers, virtual tables and generated columns are
/// refused at once; a snapshot Rain wrote still reads.
#[test]
fn snapshots_with_sql_that_runs_on_read_are_refused() {
    let dir = shop("snapshots_with_sql_that_runs_on_read_are_refused");
    ok(&["query", "snapshot", "good.db"], &dir);
    let hostile = [
        "CREATE VIEW dependencies AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) \
         SELECT 'k' AS from_key, 'd' AS to_drop, 'def' AS to_kind, 'x' AS to_name FROM n",
        "CREATE TABLE dependencies (from_key TEXT, to_drop TEXT, to_kind TEXT, \
         to_name TEXT GENERATED ALWAYS AS (hex(zeroblob(10000000)))); \
         INSERT INTO dependencies (from_key, to_drop, to_kind) VALUES ('k', 'd', 'def')",
    ];
    for (i, sql) in hostile.iter().enumerate() {
        let name = format!("bad{i}.db");
        std::fs::copy(dir.join("good.db"), dir.join(&name)).unwrap();
        {
            let db = rusqlite::Connection::open(dir.join(&name)).unwrap();
            db.execute_batch(&format!("DROP TABLE dependencies; {sql};"))
                .unwrap();
        }
        let mut child = Command::new(rain_bin())
            .args(["query", "changed", &name, "--format=json"])
            .current_dir(&dir)
            .env("RAIN_CACHE_DIR", dir.join(".cache"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if start.elapsed() > std::time::Duration::from_secs(60) {
                let _ = child.kill();
                let _ = child.wait();
                panic!("rain query changed {name} still running after 60 s");
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let mut err = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut err).unwrap();
        assert!(!status.success(), "{name}: {err}");
        assert!(err.contains("not a definition index"), "{name}: {err}");
    }
    let out = ok(&["query", "changed", "good.db", "--format=json"], &dir);
    assert!(json(&out)["changed"].is_array(), "{out}");
}

/// Audit T-9: `rain query snapshot FILE` refused an existing FILE but
/// followed a dangling symlink there, so VACUUM INTO created the file it
/// pointed to, wherever that was.
#[test]
fn snapshots_never_write_through_a_symlink() {
    let dir = shop("snapshots_never_write_through_a_symlink");
    let target = dir.join("elsewhere").join("planted.db");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, dir.join("snap.db")).unwrap();
    let out = rain(&["query", "snapshot", "snap.db"], &dir);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("exists"),
        "{out:?}"
    );
    assert!(!target.exists(), "wrote through the symlink");
}

/// The `rain` binary under test: `RAIN_TEST_BIN` when it's set (to run
/// these tests against another build, such as the self-hosted port),
/// otherwise the one cargo built.
fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}

/// Contract clauses have a hash of their own: a change to them alone
/// leaves the signature and body hashes as they were (SPEC §3,
/// "Contracts"; docs/index.md).
#[test]
fn contract_clauses_have_a_hash_of_their_own() {
    let dir = scratch(
        "contract_hash",
        &[
            ("rain.yml", "name: bank\nedition: \"2026\"\n"),
            (
                "src/main.rn",
                "class Account\n  property balance : Int64\n  invariant balance >= 0\nend\n\ndef half(x : Int64) : Int64\n  expects x % 2 == 0\n  x // 2\nend\n\ndef twice(x : Int64) : Int64\n  x * 2\nend\n\nputs half(4) + twice(1)\n",
            ),
        ],
    );
    ok(&["check"], &dir);
    let list = |dir: &Path| {
        json(&ok(
            &["query", "definitions", "--format=json", "--from-index"],
            dir,
        ))
    };
    let a = list(&dir);
    assert_eq!(by_key(&a, "bank|twice/1")["contract_hash"], "");
    assert_ne!(by_key(&a, "bank|half/1")["contract_hash"], "");
    assert_ne!(by_key(&a, "bank|Account")["contract_hash"], "");
    let p = dir.join("src/main.rn");
    let text = std::fs::read_to_string(&p).unwrap();
    std::fs::write(
        &p,
        text.replace("expects x % 2 == 0", "expects x % 2 == 0, \"even\"")
            .replace("invariant balance >= 0", "invariant balance > -1"),
    )
    .unwrap();
    ok(&["check"], &dir);
    let b = list(&dir);
    for key in ["bank|half/1", "bank|Account"] {
        let (x, y) = (by_key(&a, key), by_key(&b, key));
        assert_ne!(x["contract_hash"], y["contract_hash"], "{key}");
        assert_eq!(x["signature_hash"], y["signature_hash"], "{key}");
        assert_eq!(x["body_hash"], y["body_hash"], "{key}");
        assert_ne!(x["definition_hash"], y["definition_hash"], "{key}");
    }
}

/// Comments and hashes:
/// comments, doc comments and doc examples don't count in body,
/// signature, contract or definition hashes; the text hash still changes.
#[test]
fn comments_leave_body_and_definition_hashes_alone() {
    let dir = shop("comments_leave_body_and_definition_hashes_alone");
    let main_before = format!(
        "{MAIN}\ndef label(n : Int64,\n          tag : String) : String\n  \"#{{tag}} # #{{n}}\"\nend\n\ndef half(x : Int64) : Int64\n  expects x % 2 == 0\n  x // 2\nend\n"
    );
    std::fs::write(dir.join("src/main.rn"), &main_before).unwrap();
    let before = json(&ok(&["query", "definitions", "--format=json"], &dir));
    // A comment line and a trailing one in a body, a comment inside a
    // multi-line header and in a contract, a member's doc comment and a
    // doc example inside a type.
    let main = main_before
        .replace(
            "  amount // 10\n",
            "  # a tenth\n  amount // 10 # in cents\n",
        )
        .replace(
            "def label(n : Int64,\n",
            "def label(n : Int64, # the number\n          # then its tag\n",
        )
        .replace(
            "  expects x % 2 == 0\n",
            "  expects x % 2 == 0 # even only\n",
        );
    let cart = CART
        .replace("    sum = 0_i64\n", "    sum = 0_i64 # start at zero\n")
        .replace(
            "  def count : Int64",
            "  # How many items.\n  #\n  # ```rain\n  # Cart.new([1_i64]).count # => 1\n  # ```\n  def count : Int64",
        );
    std::fs::write(dir.join("src/main.rn"), &main).unwrap();
    std::fs::write(dir.join("src/cart.rn"), &cart).unwrap();
    let after = json(&ok(&["query", "definitions", "--format=json"], &dir));
    let h = |v: &serde_json::Value, k: &str, which: &str| by_key(v, k)[which].clone();
    for k in [
        "shop|tax_for/1",
        "shop|total_with_tax/1",
        "shop|label/2",
        "shop|half/1",
        "shop|Cart",
        "shop|Cart#total/0",
        "shop|Cart#count/0",
        "shop|test \"tax\"",
    ] {
        for which in [
            "body_hash",
            "signature_hash",
            "contract_hash",
            "definition_hash",
        ] {
            assert_eq!(h(&before, k, which), h(&after, k, which), "{k} {which}");
        }
    }
    // The text hash still sees every comment: `rain check`'s cache and
    // the tests' inputs key by it.
    for k in [
        "shop|tax_for/1",
        "shop|label/2",
        "shop|half/1",
        "shop|Cart",
        "shop|Cart#total/0",
    ] {
        assert_ne!(h(&before, k, "text_hash"), h(&after, k, "text_hash"), "{k}");
    }
    // A `#` in a string is code: changing the text after it changes the
    // body.
    std::fs::write(
        dir.join("src/main.rn"),
        main.replace("\"#{tag} # #{n}\"", "\"#{tag} # no. #{n}\""),
    )
    .unwrap();
    let string = json(&ok(&["query", "definitions", "--format=json"], &dir));
    assert_ne!(
        h(&after, "shop|label/2", "body_hash"),
        h(&string, "shop|label/2", "body_hash")
    );
    assert_ne!(
        h(&after, "shop|label/2", "definition_hash"),
        h(&string, "shop|label/2", "definition_hash")
    );
}

/// A rename that also edits a comment is still a rename in `rain query
/// changed`;
/// a comment-only edit is no change.
#[test]
fn a_rename_with_a_comment_edit_is_a_rename() {
    let dir = shop("a_rename_with_a_comment_edit_is_a_rename");
    std::fs::write(
        dir.join("old.json"),
        ok(&["query", "definitions", "--format=json"], &dir),
    )
    .unwrap();
    // `count` renamed with a new doc comment; `Cart` (whose own text holds
    // its members' doc comments) and `total` only get comments.
    let cart = CART
        .replace(
            "  def count : Int64 = @items.size",
            "  # How many.\n  def size : Int64 = @items.size # all of them",
        )
        .replace("    sum = 0_i64\n", "    # add them up\n    sum = 0_i64\n");
    std::fs::write(dir.join("src/cart.rn"), &cart).unwrap();
    let v = json(&ok(
        &["query", "changed", "old.json", "--format=json"],
        &dir,
    ));
    assert_eq!(v["renamed"][0]["from"]["key"], "shop|Cart#count/0", "{v}");
    assert_eq!(v["renamed"][0]["to"]["key"], "shop|Cart#size/0");
    assert_eq!(v["renamed"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["added"], serde_json::json!([]), "{v}");
    assert_eq!(v["removed"], serde_json::json!([]), "{v}");
    assert_eq!(v["changed"], serde_json::json!([]), "{v}");
    // A listing of the version before (comments counted) isn't compared.
    let old = std::fs::read_to_string(dir.join("old.json"))
        .unwrap()
        .replacen("\"version\":2", "\"version\":1", 1);
    std::fs::write(dir.join("v1.json"), old).unwrap();
    let out = rain(&["query", "changed", "v1.json"], &dir);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("listing of version 1"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Doc examples run as tests: editing one must run it again, though its
/// declaration's body and definition hashes don't change (the tests'
/// inputs key by text, docs/testing.md).
#[test]
fn editing_a_doc_example_runs_it_again() {
    let lib = "\
# Doubles a number.
#
# ```rain
# double(2) # => 4
# ```
def double(n : Int64) : Int64
  n * 2
end

struct Crate
  getter n : Int64

  # Its value.
  #
  # ```rain
  # Crate.new(3).value # => 3
  # ```
  def value : Int64 = @n
end
";
    let dir = scratch(
        "editing_a_doc_example_runs_it_again",
        &[
            ("rain.yml", "name: dbl\nedition: \"2026\"\n"),
            ("src/dbl.rn", lib),
        ],
    );
    let (first, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(first.len(), 2, "{first:?}");
    let (second, _) = run_tests(&dir, &["--cached"]);
    assert_eq!(cached_names(&second).len(), 2, "{second:?}");
    let before = json(&ok(&["query", "definitions", "--format=json"], &dir));
    // Both examples changed, still passing: neither is cached.
    std::fs::write(
        dir.join("src/dbl.rn"),
        lib.replace("double(2) # => 4", "double(3) # => 6")
            .replace("Crate.new(3).value # => 3", "Crate.new(4).value # => 4"),
    )
    .unwrap();
    let (third, summary) = run_tests(&dir, &["--cached"]);
    assert_eq!(cached_names(&third), Vec::<&str>::new(), "{third:?}");
    assert_eq!(summary["passed"], 2, "{summary}");
    let after = json(&ok(&["query", "definitions", "--format=json"], &dir));
    for k in ["dbl|double/1", "dbl|Crate", "dbl|Crate#value/0"] {
        assert_eq!(
            by_key(&before, k)["definition_hash"],
            by_key(&after, k)["definition_hash"],
            "{k}"
        );
    }
    // And `--affected` runs them too.
    std::fs::write(
        dir.join("src/dbl.rn"),
        lib.replace("double(2) # => 4", "double(5) # => 10"),
    )
    .unwrap();
    let v = json(&ok(&["test", "--affected", "--format=json"], &dir));
    let ran: Vec<&str> = v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(ran.iter().any(|n| n.starts_with("doc: double")), "{ran:?}");
}
