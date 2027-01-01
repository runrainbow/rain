//! `rain query show` and `rain edit` end to end (docs/edit.md).

mod tmp;

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn rain_bin() -> String {
    std::env::var("RAIN_TEST_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_rain").to_string())
}

fn rain(args: &[&str], dir: &Path) -> Output {
    Command::new(rain_bin())
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// A fresh drop `shop` with the given files (path, contents).
fn shop(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = tmp::fresh(format!("edit/{name}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("rain.yml"), "name: shop\nedition: \"2026\"\n").unwrap();
    for (path, text) in files {
        let p = dir.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    dir
}

fn json_of(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

const SHOP: &str = "\
# Tax on an amount.
def tax_for(amount : Int32) : Int32
  amount // 10
end

def total(amount : Int32) : Int32
  amount + tax_for(amount)
end

def main
  puts total(100)
end
";

#[test]
fn show_takes_several_keys_and_gives_callers_with_their_hashes() {
    let dir = shop("show_many", &[("src/shop.rn", SHOP)]);
    // One key: the definition itself, as before.
    let one = json_of(&rain(&["query", "show", "--format=json", "total/1"], &dir));
    assert_eq!(one["key"], "total/1");
    // Several: a list; a key that isn't there is listed, the rest come.
    let out = rain(
        &[
            "query",
            "show",
            "--format=json",
            "total/1",
            "main",
            "nope/3",
        ],
        &dir,
    );
    assert!(out.status.success());
    let v = json_of(&out);
    assert_eq!(v["definitions"][0]["hash"], one["hash"]);
    assert_eq!(v["definitions"][1]["key"], "main/0");
    assert_eq!(v["missing"][0]["key"], "nope/3");
    // Callers come from the index the last check left.
    assert!(rain(&["check"], &dir).status.success());
    let v = json_of(&rain(
        &["query", "show", "--format=json", "--callers", "tax_for/1"],
        &dir,
    ));
    assert_eq!(v["callers"]["tax_for/1"][0]["key"], "total/1", "{v}");
    assert_eq!(v["callers"]["tax_for/1"][0]["hash"], one["hash"]);
    // The human form shows each one's text.
    let h = text(&rain(&["query", "show", "--callers", "tax_for/1"], &dir));
    assert!(h.contains("callers of `tax_for/1`:"), "{h}");
    assert!(h.contains("amount + tax_for(amount)"), "{h}");
    // No key found at all is an error.
    let out = rain(&["query", "show", "nope/3"], &dir);
    assert!(!out.status.success());
    // Each call was counted in the drop.
    let u: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/edit-usage.json")).unwrap())
            .unwrap();
    assert_eq!(u["show"]["calls"], 5, "{u}");
    assert_eq!(u["show"]["with_callers"], 2, "{u}");
    assert_eq!(u["show"]["not_found"], 1, "{u}");
    // And not with RAIN_EDIT_USAGE=0.
    let out = Command::new(rain_bin())
        .args(["query", "show", "total/1"])
        .current_dir(&dir)
        .env("RAIN_EDIT_USAGE", "0")
        .output()
        .unwrap();
    assert!(out.status.success());
    let again: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join(".rain/edit-usage.json")).unwrap())
            .unwrap();
    assert_eq!(again, u);
}

const FLAGS: &str = "\
def greet(loud : Bool) : String
  loud ? \"HI\" : \"hi\"
end

def main
  puts greet(true)
end
";

#[test]
fn edit_answers_with_fixes_and_applies_them_with_fix() {
    let dir = shop("fixes", &[("src/shop.rn", FLAGS)]);
    let hash = |dir: &Path| {
        json_of(&rain(&["query", "show", "--format=json", "main/0"], dir))["hash"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let edits = format!(
        "--edits=[{{\"key\": \"main/0\", \"expect\": \"{}\", \"text\": \"def main\\n  puts greet(false)\\nend\"}}]",
        hash(&dir)
    );
    let out = rain(&["edit", "--format=json", &edits], &dir);
    let v = json_of(&out);
    assert!(out.status.success(), "{v}");
    assert_eq!(v["fixes"]["from"][0]["code"], "L0002", "{v}");
    assert_eq!(v["fixes"]["edits"][0]["op"], "replace");
    // The human form says so.
    let edits = format!(
        "--edits=[{{\"key\": \"main/0\", \"expect\": \"{}\", \"text\": \"def main\\n  puts greet(true)\\nend\"}}]",
        hash(&dir)
    );
    let out = rain(&["edit", "--fix", &edits], &dir);
    assert!(out.status.success());
    let h = text(&out);
    assert!(h.contains("fixed: L0002"), "{h}");
    let src = std::fs::read_to_string(dir.join("src/shop.rn")).unwrap();
    assert!(src.contains("puts greet(loud: true)"), "{src}");
    // --fix needs the check.
    let out = rain(&["edit", "--fix", "--no-check", &edits], &dir);
    assert!(!out.status.success());
}

#[test]
fn rename_updates_references_and_lists_what_it_could_not() {
    let src = SHOP.replace(
        "# Tax on an amount.",
        "# Tax on an amount (see tax_for's test).",
    );
    let dir = shop("rename", &[("src/shop.rn", &src)]);
    let hash = json_of(&rain(
        &["query", "show", "--format=json", "tax_for/1"],
        &dir,
    ))["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let edits = format!(
        "--edits=[{{\"op\": \"rename\", \"key\": \"tax_for/1\", \"expect\": \"{hash}\", \"to\": \"tax_on\"}}]"
    );
    let out = rain(&["edit", &edits], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let h = text(&out);
    assert!(
        h.contains("renamed `tax_for/1` to `tax_on/1`: 1 reference updated, 1 file changed"),
        "{h}"
    );
    assert!(h.contains("not updated: src/shop.rn:1:"), "{h}");
    let src = std::fs::read_to_string(dir.join("src/shop.rn")).unwrap();
    assert!(src.contains("amount + tax_on(amount)"), "{src}");
    assert!(src.contains("(see tax_for's test)"), "{src}");
}

#[test]
fn signature_adds_a_parameter_at_every_call_site() {
    let dir = shop("signature", &[("src/shop.rn", SHOP)]);
    let hash = json_of(&rain(
        &["query", "show", "--format=json", "tax_for/1"],
        &dir,
    ))["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let edits = format!(
        "--edits=[{{\"op\": \"signature\", \"key\": \"tax_for/1\", \"expect\": \"{hash}\", \"params\": [{{\"name\": \"amount\"}}, {{\"name\": \"rate\", \"type\": \"Int32\", \"value\": \"10\"}}]}}]"
    );
    let out = rain(&["edit", "--format=json", &edits], &dir);
    let v = json_of(&out);
    assert!(out.status.success(), "{v}");
    assert_eq!(v["edits"][0]["new_key"], "tax_for/2", "{v}");
    let src = std::fs::read_to_string(dir.join("src/shop.rn")).unwrap();
    assert!(
        src.contains("def tax_for(amount : Int32, rate : Int32) : Int32"),
        "{src}"
    );
    assert!(src.contains("amount + tax_for(amount, 10)"), "{src}");
}

#[test]
fn move_puts_a_definition_in_another_file_with_its_requires() {
    let dir = shop(
        "move",
        &[
            (
                "src/shop.rn",
                "require \"./tax\"\n\ndef main\n  puts tax_for(10)\nend\n",
            ),
            (
                "src/tax.rn",
                "def tax_for(amount : Int64) : Int64\n  amount // 10\nend\n",
            ),
        ],
    );
    let hash = json_of(&rain(
        &["query", "show", "--format=json", "tax_for/1"],
        &dir,
    ))["hash"]
        .as_str()
        .unwrap()
        .to_string();
    let edits = format!(
        "--edits=[{{\"op\": \"move\", \"key\": \"tax_for/1\", \"expect\": \"{hash}\", \"file\": \"src/rates.rn\"}}]"
    );
    let out = rain(&["edit", "--format=json", &edits], &dir);
    let v = json_of(&out);
    assert!(out.status.success(), "{v}");
    assert_eq!(v["edits"][0]["file"], "src/rates.rn", "{v}");
    assert_eq!(
        std::fs::read_to_string(dir.join("src/rates.rn")).unwrap(),
        "def tax_for(amount : Int64) : Int64\n  amount // 10\nend\n"
    );
    let main = std::fs::read_to_string(dir.join("src/shop.rn")).unwrap();
    assert!(main.contains("require \"./rates\""), "{main}");
    assert_eq!(v["check"]["errors"], 0, "{v}");
}

#[test]
fn a_small_edit_is_one_command_without_json() {
    let dir = shop("small", &[("src/main.rn", SHOP)]);
    let args = [
        "edit",
        "--def",
        "tax_for",
        "--old",
        "amount // 10",
        "--new",
        "-1 * amount",
    ];
    let out = rain(&args, &dir);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("replace_in `tax_for/1` in src/main.rn"));
    assert!(
        text(&out).contains("callers of `tax_for/1`") || text(&out).contains("check: 0 errors")
    );
    let now = std::fs::read_to_string(dir.join("src/main.rn")).unwrap();
    assert_eq!(now, SHOP.replace("amount // 10", "-1 * amount"));
    // Again: it isn't there now, and the answer shows what is.
    let out = rain(&args, &dir);
    assert_eq!(out.status.code(), Some(1));
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(err.contains("isn't in `tax_for/1`"), "{err}");
    assert!(err.contains("-1 * amount"), "{err}");
    // Each --old needs its --new.
    let out = rain(&["edit", "--def", "tax_for", "--old", "1"], &dir);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs its --new"));
}

#[test]
fn a_lone_file_and_rains_own_std_are_edited_in_place() {
    let dir = tmp::fresh("edit/lone");
    let tls = dir.join("std/tls");
    std::fs::create_dir_all(tls.join("test")).unwrap();
    std::fs::create_dir_all(dir.join("crates/driver/src")).unwrap();
    std::fs::write(dir.join("rain.yml"), "name: rain\nedition: \"2026\"\n").unwrap();
    std::fs::write(dir.join("crates/driver/src/core.rs"), "").unwrap();
    std::fs::write(tls.join("socket.rn"), SHOP).unwrap();
    std::fs::write(tls.join("test/a_test.rn"), "test \"a\" do\nend\n").unwrap();
    std::fs::write(dir.join("one.rn"), SHOP).unwrap();
    // The folder an agent works in, as std/tls is in Rain's repository.
    let edit = |dir: &Path, path: &str, new: &str| {
        let out = rain(
            &[
                "edit",
                "--def",
                "tax_for",
                "--old",
                "amount // 10",
                "--new",
                new,
                "--path",
                path,
                "--format=json",
            ],
            dir,
        );
        (out.status.success(), json_of(&out))
    };
    let (ok, v) = edit(&tls, ".", "amount // 20");
    assert!(ok, "{v}");
    assert_eq!(v["check"]["not_checked"][0], "socket.rn");
    assert!(v["check"]["why"].as_str().unwrap().contains("cargo build"));
    // A file on its own is checked on its own, not as the empty drop its
    // folder's rain.yml makes.
    let (ok, v) = edit(&dir, "one.rn", "nope");
    assert!(!ok);
    assert_eq!(v["check"]["errors"], 1, "{v}");
    assert_eq!(v["edits"][0]["file"], "one.rn");
}

/// A program that writes a type's name every way there is.
const ENVS: &str = r##"require "./http"

# An Environment holds symbols.
class Environment
  getter names : Array(String)
  getter parent : Environment?

  def self.empty : Environment
    Environment.new([] of String, nil)
  end

  def child : Environment
    Environment.new(@names.clone, nil)
  end

  # ```rain
  # Shop::Environment.names_of(nil) # => 0
  # ```
  def self.names_of(parent : Environment?) : Int64
    parent ? parent.names.size : 0_i64
  end
end

# Declared again: the same type.
class Environment
  DEPTH = 3

  struct Slot
    getter at : Int64
  end
end

struct Holder(T)
  getter value : T
end

enum Kind
  Environment(depth : Int64)
  Other
end

alias Envs = Array(Environment)

def depth_of(env : Environment, all : Hash(String, Array(Environment))) : Int64
  slot = Environment::Slot.new(1)
  slot.at + ::Environment::DEPTH + all.size + env.names.size
end

def pick(which : Environment | String) : String
  case which
  in Environment then "env"
  in String      then "text"
  end
end

def kind_name(kind : Kind) : String
  case kind
  in Environment then "kind"
  in Other       then "other"
  end
end

def main
  envs = [] of Environment
  envs << Environment.empty
  held = Holder(Environment).new(Environment.empty)
  by_name = {} of String => Array(Environment)
  puts "Environment: #{Environment.empty.names.size}"
  puts depth_of(held.value, by_name)
  puts pick(Environment.empty)
  puts kind_name(Kind::Environment.new(2))
  puts kind_name(Kind::Environment(2))
  puts Http::Environment.new(80).port
  puts Shop::Environment.empty.names.size
  puts envs.size
end
"##;

const HTTP: &str = "\
module Http
  struct Environment
    getter port : Int64
  end

  def self.default : Environment
    Environment.new(80)
  end
end
";

#[test]
fn rename_a_type_everywhere_it_is_named() {
    let test = "test \"an environment\" do\n  env = Shop::Environment.empty\n  assert env.names.size == 0\nend\n";
    let files = [
        ("src/shop.rn", ENVS),
        ("src/http.rn", HTTP),
        ("test/shop_test.rn", test),
        ("src/loose.rn", "def loose(env : Environment)\nend\n"),
    ];
    let dir = shop("rename_type", &files);
    let before = rain(&["run"], &dir);
    assert!(
        before.status.success(),
        "{}",
        String::from_utf8_lossy(&before.stderr)
    );
    let out = rain(
        &[
            "rename",
            "Environment",
            "SymbolEnvironment",
            "--format=json",
        ],
        &dir,
    );
    let v = json_of(&out);
    assert!(out.status.success(), "{v}");
    let e = &v["edits"][0];
    assert_eq!(e["op"], "rename", "{v}");
    assert_eq!(e["new_key"], "SymbolEnvironment", "{v}");
    assert_eq!(e["files"], 2, "{v}");
    // The warnings that were there (no doc examples) are only counted.
    assert!(v["check"]["warnings"].as_u64().unwrap() > 0, "{v}");
    assert_eq!(v["check"]["diagnostics"], serde_json::json!([]), "{v}");
    assert!(v["fixes"].is_null(), "{v}");
    // What it should be: the text with every other thing called that kept.
    let keep = |s: &str| {
        s.replace("Environment", "SymbolEnvironment")
            .replace("# An SymbolEnvironment", "# An Environment")
            .replace("\"SymbolEnvironment:", "\"Environment:")
            .replace("# Shop::SymbolEnvironment", "# Shop::Environment")
            .replace("  SymbolEnvironment(depth", "  Environment(depth")
            .replace(
                "in SymbolEnvironment then \"kind\"",
                "in Environment then \"kind\"",
            )
            .replace("Kind::SymbolEnvironment", "Kind::Environment")
            .replace("Http::SymbolEnvironment", "Http::Environment")
    };
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    assert_eq!(read("src/shop.rn"), keep(ENVS));
    assert_eq!(read("src/http.rn"), HTTP);
    assert_eq!(read("test/shop_test.rn"), keep(test));
    let left: Vec<String> = e["not_updated"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            format!(
                "{}:{} {}",
                l["file"].as_str().unwrap(),
                l["line"],
                l["in"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        left,
        [
            "src/shop.rn:3 comment",
            "src/shop.rn:17 doc example, which `rain test` runs",
            "src/shop.rn:68 string",
            "src/loose.rn:1 file the checker doesn't read"
        ],
        "{v}"
    );
    let after = rain(&["run"], &dir);
    assert_eq!(
        text(&after),
        text(&before),
        "{}",
        String::from_utf8_lossy(&after.stderr)
    );
    // Back again: the same files as before.
    let out = rain(&["rename", "SymbolEnvironment", "Environment"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for (f, was) in &files[..3] {
        assert_eq!(read(f), *was, "{f}");
    }
}

#[test]
fn rename_a_type_refuses_names_that_would_mean_something_else() {
    let src = "\
struct Label
  getter text : String
end

struct Note
  getter text : String
end

struct Tag(Item)
  getter item : Item
end

module Geo
  struct Point
    getter x : Int64
  end

  struct Place
    getter at : Point
    getter label : Label
  end

  module Inner
    struct Mark
      getter at : Point
    end

    struct Spot
      getter at : Point
    end
  end
end

enum Shape
  Circle
  Square
end

def main
  place = Geo::Place.new(Geo::Point.new(1), Label.new(\"a\"))
  puts place.at.x
  puts place.label.text
  puts Note.new(\"n\").text
  puts Tag.new(1).item
  puts Geo::Inner::Spot.new(Geo::Point.new(2)).at.x
  puts Geo::Inner::Mark.new(Geo::Point.new(2)).at.x
  puts Shape::Circle.to_s
end
";
    let dir = shop("rename_type_refused", &[("src/shop.rn", src)]);
    let refused = |old: &str, new: &str, why: &str| {
        let out = rain(&["rename", old, new], &dir);
        assert!(!out.status.success(), "{old} to {new}");
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(err.contains(why), "{old} to {new}: {err}");
        let now = std::fs::read_to_string(dir.join("src/shop.rn")).unwrap();
        assert_eq!(now, src, "{old} to {new}");
    };
    refused(
        "Label",
        "Note",
        "`Note` is defined already, at src/shop.rn:5",
    );
    refused("Label", "Label", "it's called `Label` already");
    refused("Label", "String", "`String` is a core type's name");
    refused("Label", "label", "starts with a capital letter");
    refused("Label", "Item", "a type parameter's name at src/shop.rn:9");
    // `Label` in Geo::Place would be the point.
    refused(
        "Geo::Point",
        "Label",
        "`Label` at src/shop.rn:20 means something else",
    );
    // `Point` in Geo::Inner::Spot would be Inner's own Mark.
    refused("Geo::Point", "Mark", "would mean `Geo::Inner::Mark`");
    refused("Geo::Point", "Other::Dot", "changes only the last name");
    refused("Shape::Circle", "Round", "members can't be renamed yet");
    refused("Nothing", "Else", "no definition `Nothing`");
    // The same name in a namespace of its own is fine.
    let out = rain(&["rename", "Geo::Point", "Geo::Note"], &dir);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let now = std::fs::read_to_string(dir.join("src/shop.rn")).unwrap();
    assert!(
        now.contains("Geo::Place.new(Geo::Note.new(1), Label.new"),
        "{now}"
    );
    assert!(now.contains("  puts Note.new"), "{now}");
}

#[test]
fn rename_a_drops_main_type_keeps_its_namespace() {
    // `Shop` is a type and the drop's namespace.
    let src = "\
struct Shop
  getter name : String
end

struct Till
  getter sum : Int64
end

def open_shop(own name : String) : Shop
  Shop.new(name)
end

def main
  puts open_shop(\"a\").name
  puts Shop::Till.new(1).sum
  puts Shop.open_shop(\"b\").name
end
";
    let test = "test \"a shop\" do\n  shop : Shop = Shop.new(\"x\")\n  assert shop.name == \"x\"\n  assert Shop::Till.new(2).sum == 2\n  assert Shop.open_shop(\"y\").name == \"y\"\nend\n";
    let dir = shop(
        "rename_main_type",
        &[("src/shop.rn", src), ("test/shop_test.rn", test)],
    );
    let out = rain(&["rename", "Shop", "Store"], &dir);
    assert!(
        out.status.success(),
        "{}{}",
        text(&out),
        String::from_utf8_lossy(&out.stderr)
    );
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    let now = read("src/shop.rn");
    assert!(now.contains("struct Store\n"), "{now}");
    assert!(now.contains(": Store\n  Store.new(name)"), "{now}");
    assert!(
        now.contains("puts Shop::Till.new(1).sum\n  puts Shop.open_shop"),
        "{now}"
    );
    assert_eq!(
        read("test/shop_test.rn"),
        test.replace(
            "shop : Shop = Shop.new",
            "shop : Shop::Store = Shop::Store.new"
        )
    );
    let out = rain(&["test"], &dir);
    assert!(
        out.status.success(),
        "{}{}",
        text(&out),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn rename_takes_functions_constants_aliases_and_enums_too() {
    let src = "\
LIMIT = 3

alias Names = Array(String)

enum Colour
  Red
  Blue
end

module Sized
  abstract def count_all : Int64
end

abstract class Animal
  abstract def name : String
end

class Dog < Animal
  def name : String
    \"dog\"
  end
end

struct Cart
  include Sized

  getter items : Names

  def count_all : Int64
    @items.size
  end

  def total : Int64
    @items.size + LIMIT
  end
end

def name_of(animal : Animal) : String
  animal.name
end

def tax_for(cart : Cart) : Int64
  cart.total
end

def main
  puts tax_for(Cart.new([\"a\"]))
  puts Colour::Red.to_s
  puts name_of(Dog.new)
end
";
    let dir = shop("rename_others", &[("src/shop.rn", src)]);
    for (old, new, now) in [
        (
            "tax_for",
            "tax_on",
            "renamed `tax_for/1` to `tax_on/1`: 1 reference updated",
        ),
        (
            "Cart#total",
            "sum",
            "renamed `Cart#total/0` to `Cart#sum/0`: 1 reference",
        ),
        (
            "Cart#sum/0",
            "Cart#count/0",
            "renamed `Cart#sum/0` to `Cart#count/0`: 1 reference",
        ),
        ("LIMIT", "MOST", "renamed `LIMIT` to `MOST`: 1 reference"),
        (
            "Names",
            "Labels",
            "renamed `Names` to `Labels`: 1 reference",
        ),
        (
            "Sized",
            "Counted",
            "renamed `Sized` to `Counted`: 1 reference",
        ),
        (
            "Animal",
            "Creature",
            "renamed `Animal` to `Creature`: 2 references",
        ),
        (
            "Colour",
            "Color",
            "renamed `Colour` to `Color`: 1 reference",
        ),
    ] {
        // Checked once, after the last.
        let out = rain(&["rename", old, new, "--no-check"], &dir);
        let h = text(&out);
        assert!(
            out.status.success(),
            "{h}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(h.contains(now), "{h}");
    }
    let out = rain(&["rename", "tax_on", "tax_of"], &dir);
    assert!(text(&out).contains("check: 0 errors"), "{}", text(&out));
}

#[test]
fn rename_a_type_in_a_template() {
    let src = "\
struct Cart
  getter n : Int64

  def self.empty : Cart
    Cart.new(0)
  end

  def page : String
    template(\"views/page.ecr\")
  end
end

puts Cart.new(3).page
";
    let page = "<p><%= Cart.empty.n %> of <%= @n %> in the Cart</p>\n";
    let dir = shop(
        "rename_in_template",
        &[("src/shop.rn", src), ("src/views/page.ecr", page)],
    );
    let out = rain(&["rename", "Cart", "Basket", "--format=json"], &dir);
    let v = json_of(&out);
    assert!(out.status.success(), "{v}");
    assert_eq!(
        v["written"],
        serde_json::json!(["src/shop.rn", "src/views/page.ecr"]),
        "{v}"
    );
    assert!(v["check"]["not_checked"].is_null(), "{v}");
    assert_eq!(
        std::fs::read_to_string(dir.join("src/views/page.ecr")).unwrap(),
        page.replace("Cart.empty", "Basket.empty")
    );
}

#[test]
fn rename_in_a_file_of_its_own_says_where_the_old_name_is() {
    let dir = shop("rename_lone", &[]);
    std::fs::remove_file(dir.join("rain.yml")).unwrap();
    let src = "# A Cart.\nstruct Cart\n  getter n : Int64\nend\n\nputs Cart.new(3).n\n";
    std::fs::write(dir.join("a.rn"), src).unwrap();
    let out = rain(&["rename", "Cart", "Basket", "--path", "a.rn"], &dir);
    let h = text(&out);
    assert!(out.status.success(), "{h}");
    assert!(h.contains("not updated: a.rn:1:5 (in a comment)"), "{h}");
}
