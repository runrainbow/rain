//! Parser tests: source in, s-expression dump (or error codes) out.

use rain_diagnostics::FileId;
use rain_syntax::{dump, parse};

/// Parses and dumps; panics with the messages if there are errors.
fn d(src: &str) -> String {
    let p = parse(FileId(0), src);
    if !p.errors.is_empty() {
        panic!(
            "unexpected errors for {src:?}:\n{}",
            p.errors
                .iter()
                .map(|e| format!("{} {}", e.code.id, e.message))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    dump::file(&p.file)
}

/// Error codes and messages.
fn errs(src: &str) -> Vec<(String, String)> {
    parse(FileId(0), src)
        .errors
        .into_iter()
        .map(|e| (e.code.id.to_string(), e.message))
        .collect()
}

fn codes(src: &str) -> Vec<String> {
    errs(src).into_iter().map(|(c, _)| c).collect()
}

#[test]
fn precedence() {
    assert_eq!(d("a + b * c"), "(+ a (* b c))");
    assert_eq!(d("a * b + c"), "(+ (* a b) c)");
    assert_eq!(d("a - b - c"), "(- (- a b) c)");
    assert_eq!(d("a ** b ** c"), "(** a (** b c))");
    assert_eq!(d("-a ** 2"), "(** (-u a) 2)");
    assert_eq!(d("a < b == c > d"), "(== (< a b) (> c d))");
    assert_eq!(d("a || b && c"), "(|| a (&& b c))");
    assert_eq!(d("a & b | c ^ d"), "(^ (| (& a b) c) d)");
    assert_eq!(d("a << 1 + 2"), "(<< a (+ 1 2))");
    assert_eq!(d("!a && b"), "(&& (!u a) b)");
    assert_eq!(d("x = a ? b : c"), "(= x (? a b c))");
    assert_eq!(d("x = y = 1"), "(= x (= y 1))");
    assert_eq!(d("a..b + 1"), "(.. a (+ b 1))");
    assert_eq!(d("a &+ b &* c"), "(&+ a (&* b c))");
    assert_eq!(d("(a + b) * c"), "(* (paren (+ a b)) c)");
}

#[test]
fn line_continuation() {
    assert_eq!(d("x = a +\n  b"), "(= x (+ a b))");
    assert_eq!(
        d("x = items\n  .map(&.name)\n  .sort"),
        "(= x (. (. items map (&. (. _obj name))) sort))"
    );
    assert_eq!(d("a\nb"), "a\nb");
}

#[test]
fn locals_vs_calls() {
    // `x` is a local, so `x -1` is subtraction; `foo -1` is a call.
    assert_eq!(d("x = 1\nx -1"), "(= x 1)\n(- x 1)");
    assert_eq!(d("foo -1"), "(call foo (-u 1))");
    assert_eq!(d("foo - 1"), "(- foo 1)");
    assert_eq!(
        d("def f(a : Int64)\n  a -1\nend"),
        "(def f ([a : Int64]) (- a 1))"
    );
}

#[test]
fn calls() {
    assert_eq!(d("puts \"hello\""), "(call puts \"hello\")");
    assert_eq!(d("doc.add_line!(s)"), "(. doc add_line! s)");
    assert_eq!(d("doc.add_line! \"x\""), "(. doc add_line! \"x\")");
    assert_eq!(d("list.push!(list.size)"), "(. list push! (. list size))");
    assert_eq!(
        d("move_to!(mut player.pos, player.speed)"),
        "(call move_to! (mut (. player pos)) (. player speed))"
    );
    assert_eq!(
        d("copy(src, dst, overwrite: true)"),
        "(call copy src dst overwrite: true)"
    );
    assert_eq!(d("f(*args)"), "(call f (* args))");
    assert_eq!(
        d("names = users.map(&.name)"),
        "(= names (. users map (&. (. _obj name))))"
    );
    assert_eq!(
        d("users.map(&.name.size)"),
        "(. users map (&. (. (. _obj name) size)))"
    );
    assert_eq!(d("x.empty?"), "(. x empty?)");
    assert_eq!(d("a[1]"), "([] a 1)");
    assert_eq!(d("a[1]?"), "([]? a 1)");
    assert_eq!(d("a[1] = 2"), "(= ([] a 1) 2)");
    assert_eq!(d("a.b = 2"), "(= (. a b) 2)");
    assert_eq!(d("other.@major"), "(.@ other major)");
    assert_eq!(d("x.end"), "(. x end)");
    assert_eq!(d("foo(\n  1,\n  2,\n)"), "(call foo 1 2)");
}

#[test]
fn type_arguments() {
    assert_eq!(
        d("box = Box(Int64).new(value: 1)"),
        "(= box (. (call Box (type Int64)) new value: 1))"
    );
    assert_eq!(d("s = Shape::Circle(1.0)"), "(= s (. Shape Circle 1.0))");
    assert_eq!(
        d("s = Shape::Circle(r: 1.0)"),
        "(= s (. Shape Circle r: 1.0))"
    );
    assert_eq!(
        d("ok = x.is_a?(String?)"),
        "(= ok (. x is_a? (type String?)))"
    );
    assert_eq!(d("f(Foo.new)"), "(call f (. Foo new))");
}

#[test]
fn blocks() {
    assert_eq!(
        d("items.each do |item|\n  puts item\nend"),
        "(. items each (block [item] (call puts item)))"
    );
    assert_eq!(
        d("nums.map { |n| n * n }"),
        "(. nums map (block [n] (* n n)))"
    );
    assert_eq!(
        d("scope do |s|\n  s.spawn { work }\nend"),
        "(call scope (block [s] (. s spawn (block [] work))))"
    );
    assert_eq!(d("arena do\n  x\nend"), "(call arena (block [] x))");
    assert_eq!(d("f(1) { |a, b| a }"), "(call f 1 (block [a b] a))");
    assert_eq!(
        d("h = ->(x : Int64) { x * 2 }"),
        "(= h (proc ([x : Int64]) (* x 2)))"
    );
    assert_eq!(d("h = ->{ 1 }"), "(= h (proc () 1))");
}

#[test]
fn parentheses_rule() {
    assert_eq!(codes("puts a, b"), ["E0107"]);
    assert_eq!(codes("x = compute 5"), ["E0107"]);
    assert_eq!(
        codes("items.each_slice 2 do |pair|\n  puts pair\nend"),
        ["E0107"]
    );
    assert_eq!(codes("puts compute 5"), ["E0107"]);
    assert!(codes("puts x").is_empty());
    assert!(codes("require \"json\"").is_empty());
    // The fix wraps the arguments.
    let p = parse(FileId(0), "puts a, b");
    let fix = p.errors[0].fix.as_ref().unwrap();
    let mut text = "puts a, b".to_string();
    let mut edits = fix.edits.clone();
    edits.sort_by_key(|e| std::cmp::Reverse(e.span.start));
    for e in edits {
        text.replace_range(e.span.start as usize..e.span.end as usize, &e.replacement);
    }
    assert_eq!(text, "puts(a, b)");
}

#[test]
fn literals() {
    assert_eq!(d("[1, 2, 3]"), "(array 1 2 3)");
    assert_eq!(d("[] of String"), "(array) of String");
    assert_eq!(
        d("{\"a\" => 1, \"b\" => 2}"),
        "(hash (\"a\" => 1) (\"b\" => 2))"
    );
    assert_eq!(d("{}"), "(hash)");
    assert_eq!(d("{1, \"a\"}"), "(tuple 1 \"a\")");
    assert_eq!(d("1..10"), "(.. 1 10)");
    assert_eq!(d("1...10"), "(... 1 10)");
    assert_eq!(d("x[1..]"), "([] x (.. 1 _))");
    assert_eq!(d("'x'"), "'x'");
    assert_eq!(d("\"hi #{name}!\""), "(str \"hi \" #{name} \"!\")");
    assert_eq!(d("render(:debug)"), "(call render :debug)");
    assert_eq!(
        d("x = <<-TEXT\n  a #{b}\n  TEXT\n"),
        "(= x (heredoc (str \"a \" #{b})))"
    );
    assert_eq!(codes("{a: 1}"), ["E0108"]);
}

#[test]
fn assignment_forms() {
    assert_eq!(d("first, rest = pair"), "(multi= ( first rest) ( pair))");
    assert_eq!(d("low, high = 1, 10"), "(multi= ( low high) ( 1 10))");
    assert_eq!(d("total += 1"), "(+= total 1)");
    assert_eq!(d("x ||= 2"), "(||= x 2)");
    assert_eq!(d("MAX_LINES = 1_000"), "(= MAX_LINES 1_000)");
    assert_eq!(d("count : Int32 = 0"), "(let count : Int32 0)");
    assert_eq!(
        d("count : Int32 = 0\ncount -1"),
        "(let count : Int32 0)\n(- count 1)"
    );
    assert_eq!(codes("count : Int32"), ["E0101"]);
    assert_eq!(codes("1 = 2"), ["E0101"]);
}

#[test]
fn control_flow() {
    assert_eq!(
        d("if a\n  b\nelsif c\n  d\nelse\n  e\nend"),
        "(if a (then b) (elsif c (then d)) (else e))"
    );
    assert_eq!(
        d("if user = find(id)\n  user\nend"),
        "(if (= user (call find id)) (then user))"
    );
    assert_eq!(
        d("return unless order"),
        "(unless-suffix order (then (return)))"
    );
    assert_eq!(
        d("puts \"big\" if total > 100"),
        "(if-suffix (> total 100) (then (call puts \"big\")))"
    );
    assert_eq!(
        d("while i < 10\n  i += 1\nend"),
        "(while (< i 10) (do (+= i 1)))"
    );
    assert_eq!(d("until done\n  step\nend"), "(until done (do step))");
    assert_eq!(
        d(
            "case n\nwhen 1, 2 then puts \"small\"\nwhen Int64\n  puts \"other\"\nelse\n  puts \"?\"\nend"
        ),
        "(case n (when ( 1 2) (then (call puts \"small\"))) (when ( Int64) (then (call puts \"other\"))) (else (call puts \"?\")))"
    );
    assert_eq!(
        d("case x\nwhen .empty?\n  1\nend"),
        "(case x (when ( (. _obj empty?)) (then 1)))"
    );
    assert_eq!(d("n = try parse(input)"), "(= n (try (call parse input)))");
    assert_eq!(d("x = try a.b(c) + 1"), "(= x (+ (try (. a b c)) 1))");
    assert_eq!(
        d("unsafe do\n  LibC.strlen(ptr)\nend"),
        "(unsafe (. LibC strlen ptr))"
    );
    assert_eq!(d("return x"), "(return x)");
    assert_eq!(d("yield item"), "(yield item)");
    assert_eq!(d("yield(a, b)"), "(yield a b)");
    assert_eq!(codes("x = yield a"), ["E0107"]);
}

#[test]
fn patterns() {
    assert_eq!(
        d("case s\nin Circle(r) then r\nin Rect(w, h) then w * h\nend"),
        "(case-in s (in [(Circle r)] (then r)) (in [(Rect w h)] (then (* w h))))"
    );
    assert_eq!(
        d("case v\nin Int64 then 1\nin String, Char then 2\nin nil then 3\nin _ then 4\nend"),
        "(case-in v (in [Int64] (then 1)) (in [String, Char] (then 2)) (in [nil] (then 3)) (in [_] (then 4)))"
    );
    assert_eq!(
        d("case s\nin Circle(r: 0.0) then 1\nin Shape::Rect(w, h)\n  2\nend"),
        "(case-in s (in [(Circle r: 0.0)] (then 1)) (in [(Shape::Rect w h)] (then 2)))"
    );
    assert_eq!(
        d("case n\nin -1 then 0\nin \"x\" then 1\nend"),
        "(case-in n (in [(-u 1)] (then 0)) (in [\"x\"] (then 1)))"
    );
}

#[test]
fn defs() {
    assert_eq!(
        d("def add(a : Int64, b : Int64) : Int64\n  a + b\nend"),
        "(def add ([a : Int64] [b : Int64]) : Int64 (+ a b))"
    );
    assert_eq!(
        d("def area : Float64 = 3.14 * @r ** 2"),
        "(def area () : Float64 (* 3.14 (** @r 2)))"
    );
    assert_eq!(
        d("def max(a : T, b : T) : T forall T : Comparable(T) & Hashable\n  a > b ? a : b\nend"),
        "(def max ([a : T] [b : T]) : T forall [T : (Comparable T) & Hashable] (? (> a b) a b))"
    );
    assert_eq!(
        d("def push!(own item : T)\nend"),
        "(def push! ([own item : T]))"
    );
    assert_eq!(
        d("def move!(mut pos : Point)\nend"),
        "(def move! ([mut pos : Point]))"
    );
    assert_eq!(
        d("def each(& : T -> Nil)\n  yield 1\nend"),
        "(def each ([& : (-> (T) Nil)]) (yield 1))"
    );
    assert_eq!(
        d("private def double(x : Int64) = x * 2"),
        "(private def double ([x : Int64]) (* x 2))"
    );
    assert_eq!(
        d("def self.from(s : String) : Doc\nend"),
        "(def self.from ([s : String]) : Doc)"
    );
    assert_eq!(
        d("def <=>(other : T) : Int32\nend"),
        "(def <=> ([other : T]) : Int32)"
    );
    assert_eq!(
        d("def [](i : Int64) : T\nend"),
        "(def [] ([i : Int64]) : T)"
    );
    assert_eq!(
        d("def name=(v : String)\nend"),
        "(def name= ([v : String]))"
    );
    assert_eq!(
        d("def f(*xs : Int64, y : Int64 = 2)\nend"),
        "(def f ([*xs : Int64] [y : Int64 = 2]))"
    );
    assert_eq!(
        d("abstract def area : Float64"),
        "(abstract def area () : Float64)"
    );
}

#[test]
fn type_declarations() {
    let src = "struct Doc\n  @title : String\n  @lines : Array(String) = []\n\n  def add_line!(s : String)\n    @lines << s\n  end\nend";
    assert_eq!(
        d(src),
        "(struct Doc (field title : String) (field lines : (Array String) = (array)) (def add_line! ([s : String]) (<< @lines s)))"
    );
    assert_eq!(
        d(
            "class Account\n  getter owner : String\n  property nickname : String? = nil\n  private new\nend"
        ),
        "(class Account (getter owner : String) (property nickname : String? = nil) (private new))"
    );
    assert_eq!(
        d("abstract class Shape < Base\nend"),
        "(abstract class Shape < Base)"
    );
    assert_eq!(
        d("module Comparable(T)\n  abstract def <=>(other : T) : Int32\nend"),
        "(module Comparable(T) (abstract def <=> ([other : T]) : Int32))"
    );
    assert_eq!(
        d("@[Derive(Eq, Hash)]\nstruct V\n  include Comparable(V)\nend"),
        "(@[Derive((type Eq) (type Hash))] struct V (include (Comparable V)))"
    );
    assert_eq!(
        d("enum Shape\n  Circle(r : Float64)\n  Rect(w : Float64, h : Float64)\nend"),
        "(enum Shape (member Circle ([r : Float64])) (member Rect ([w : Float64] [h : Float64])))"
    );
    assert_eq!(
        d("enum Color : UInt8\n  Red\n  Green = 2\nend"),
        "(enum Color : UInt8 (member Red) (member Green = 2))"
    );
    assert_eq!(
        d("class R\n  delegate size, empty?, to: @items\nend"),
        "(class R (delegate size empty? to: @items))"
    );
    assert_eq!(
        d("alias Handler = String -> Nil"),
        "(alias Handler = (-> (String) Nil))"
    );
    assert_eq!(
        d("alias Pair = {Int64, String}"),
        "(alias Pair = {Int64 String})"
    );
    assert_eq!(
        d("alias R = Int64 | ParseError"),
        "(alias R = (| Int64 ParseError))"
    );
    assert_eq!(
        d("alias C = (Int64, String) -> Bool"),
        "(alias C = (-> (Int64 String) Bool))"
    );
    assert_eq!(
        d(
            "@[Link(\"c\")]\nlib LibC\n  fun strlen(s : UInt8*) : UInt64\n  fun printf(format : UInt8*, ...) : Int32\nend"
        ),
        "(@[Link(\"c\")] lib LibC (fun strlen (s : UInt8*) : UInt64) (fun printf (format : UInt8*, ...) : Int32))"
    );
    assert_eq!(d("require \"./parser\""), "(require \"./parser\")");
}

#[test]
fn soft_errors_have_fixes() {
    let p = parse(FileId(0), "def f(a: Int64)\nend");
    assert_eq!(p.errors.len(), 1);
    assert_eq!(
        p.errors[0].message,
        "missing space before `:` in a type annotation"
    );
    assert_eq!(p.errors[0].fix.as_ref().unwrap().edits[0].replacement, " ");
    assert_eq!(dump::file(&p.file), "(def f ([a : Int64]))");
}

#[test]
fn rain_exclusions() {
    assert_eq!(codes("def initialize(x : Int64)\nend"), ["E0108"]);
    assert_eq!(codes("begin\n  work\nrescue\nend"), ["E0108"]);
    assert_eq!(codes("raise \"x\""), ["E0108"]);
    assert_eq!(codes("@@count = 1"), ["E0108"]);
    assert_eq!(codes("macro foo\nend"), ["E0108"]);
    assert_eq!(codes("f(**opts)"), ["E0108"]);
    assert_eq!(codes("super"), ["E0107"]);
}

#[test]
fn hard_errors_stop_at_the_first() {
    assert_eq!(codes("def f(\n  x +\nend\nputs )"), ["E0101"]);
    let e = errs("def f\n  if x\n    y\nend");
    assert_eq!(e.len(), 1);
    assert_eq!(
        e[0],
        ("E0106".to_string(), "`def` is never closed".to_string())
    );
    assert_eq!(codes("puts \"open\nmore"), ["E0102"]);
    assert_eq!(codes("x = [1, 2"), ["E0101"]);
    assert_eq!(codes("struct S\n  puts 1\nend"), ["E0101"]);
    assert_eq!(codes("@[Derive(Eq)]\nputs 1"), ["E0101"]);
    assert_eq!(codes("a = 1 +"), ["E0101"]);
}

#[test]
fn test_blocks() {
    assert_eq!(
        d("test \"adds\" do\n  assert_eq(add(1, 2), 3)\nend"),
        "(test \"adds\" (call assert_eq (call add 1 2) 3))"
    );
    assert_eq!(codes("def f\n  test \"x\" do\n  end\nend"), ["E0101"]);
    assert_eq!(codes("test \"x\" do\n  puts 1\n"), ["E0106"]);
    // `test` is only special before a string.
    assert_eq!(d("test = 1"), "(= test 1)");
}

#[test]
fn require_placement() {
    assert!(codes("require \"a\"\nrequire \"./b\"\nputs 1").is_empty());
    assert_eq!(codes("puts 1\nrequire \"a\""), ["E0215"]);
    assert_eq!(codes("def f\n  require \"a\"\nend"), ["E0215"]);
}
