//! Formatter tests: input in, canonical output out, and formatting twice
//! gives the same result.

use rain_diagnostics::FileId;
use rain_syntax::fmt::{FmtError, format_source};

fn f(src: &str) -> String {
    let out = format_source(FileId(0), src).unwrap_or_else(|e| panic!("{e} for {src:?}"));
    let again =
        format_source(FileId(0), &out).unwrap_or_else(|e| panic!("second pass: {e} for {out:?}"));
    assert_eq!(out, again, "not idempotent for {src:?}");
    out
}

#[test]
fn spacing() {
    assert_eq!(f("x=1+2*3"), "x = 1 + 2 * 3\n");
    assert_eq!(f("puts  \"hi\"   "), "puts \"hi\"\n");
    assert_eq!(f("foo(a,b,  c)"), "foo(a, b, c)\n");
    assert_eq!(f("a=[1,2 ,3]"), "a = [1, 2, 3]\n");
    assert_eq!(f("h={\"a\"=>1}"), "h = {\"a\" => 1}\n");
    assert_eq!(f("t={1,2}"), "t = {1, 2}\n");
    assert_eq!(f("r=1..10"), "r = 1..10\n");
    assert_eq!(f("x = a ?b : c"), "x = a ? b : c\n");
    assert_eq!(f("x = -y"), "x = -y\n");
    assert_eq!(f("x+=1"), "x += 1\n");
    assert_eq!(f("ok = !done&&ready"), "ok = !done && ready\n");
}

#[test]
fn literals_are_verbatim() {
    assert_eq!(
        f("x = 1_000_i64\ny = 0xFF\ns = \"a\\tb #{c}\"\nc = '\\n'"),
        "x = 1_000_i64\ny = 0xFF\ns = \"a\\tb #{c}\"\nc = '\\n'\n"
    );
}

#[test]
fn blank_lines() {
    assert_eq!(f("\n\na = 1\n\n\n\nb = 2\n\n"), "a = 1\n\nb = 2\n");
    assert_eq!(f("def f\n\n  a\n\n  b\n\nend"), "def f\n  a\n\n  b\nend\n");
}

#[test]
fn indentation() {
    assert_eq!(
        f("struct Doc\n@title : String\ndef add!(s : String)\n@lines << s\nend\nend"),
        "struct Doc\n  @title : String\n  def add!(s : String)\n    @lines << s\n  end\nend\n"
    );
    assert_eq!(
        f("if a\nb\nelsif c\nd\nelse\ne\nend"),
        "if a\n  b\nelsif c\n  d\nelse\n  e\nend\n"
    );
    assert_eq!(
        f("case x\nwhen 1 then a\nwhen 2\nb\nelse\nc\nend"),
        "case x\nwhen 1 then a\nwhen 2\n  b\nelse\n  c\nend\n"
    );
    assert_eq!(
        f("items.each do |i|\nputs i\nend"),
        "items.each do |i|\n  puts i\nend\n"
    );
    assert_eq!(f("x = nums.map {|n|n*n}"), "x = nums.map { |n| n * n }\n");
}

#[test]
fn parentheses_normalized() {
    // A receiver call gets parentheses; a receiverless statement keeps its form.
    assert_eq!(f("doc.add_line! \"x\""), "doc.add_line!(\"x\")\n");
    assert_eq!(f("puts x"), "puts x\n");
    assert_eq!(f("puts(x)"), "puts(x)\n");
    assert_eq!(f("def f()\nend"), "def f\nend\n");
}

#[test]
fn line_breaks_are_kept() {
    assert_eq!(f("x = foo(\n1,\n2)"), "x = foo(\n  1,\n  2,\n)\n");
    assert_eq!(f("x = [\n  1, 2,\n  3\n]"), "x = [\n  1,\n  2,\n  3,\n]\n");
    assert_eq!(
        f("names = users\n.map(&.name)\n.sort"),
        "names = users\n  .map(&.name)\n  .sort\n"
    );
    assert_eq!(f("total = a +\nb"), "total = a +\n  b\n");
}

#[test]
fn comments() {
    assert_eq!(
        f("# top\nx = 1 # trailing\n\n# before b\nb = 2"),
        "# top\nx = 1 # trailing\n\n# before b\nb = 2\n"
    );
    assert_eq!(
        f("def f # header\n  # inside\n  a\n  # last\nend"),
        "def f # header\n  # inside\n  a\n  # last\nend\n"
    );
    assert_eq!(
        f("x = [\n  1, # one\n  # two next\n  2\n]"),
        "x = [\n  1, # one\n  # two next\n  2,\n]\n"
    );
    assert_eq!(
        f("if a\n  b\n  # before else\nelse # else line\n  c\nend"),
        "if a\n  b\n  # before else\nelse # else line\n  c\nend\n"
    );
    assert_eq!(
        f("struct S\n  # only a comment\nend"),
        "struct S\n  # only a comment\nend\n"
    );
}

#[test]
fn heredocs() {
    let src = "x = <<-TEXT\n    Dear #{name},\n      indented\n    TEXT\nputs x\n";
    assert_eq!(f(src), src);
    let src = "def f\n  msg(<<-T)\n  hi\n  T\nend\n";
    assert_eq!(f(src), src);
}

#[test]
fn declarations() {
    assert_eq!(
        f(
            "@[Derive(Eq,Hash)]\nstruct V\ninclude Comparable(V)\n@major : Int64\ngetter name : String=\"x\"\nprivate new\nend"
        ),
        "@[Derive(Eq, Hash)]\nstruct V\n  include Comparable(V)\n  @major : Int64\n  getter name : String = \"x\"\n  private new\nend\n"
    );
    assert_eq!(
        f("def max(a : T,b : T) : T forall T : Comparable(T)&Hashable\na\nend"),
        "def max(a : T, b : T) : T forall T : Comparable(T) & Hashable\n  a\nend\n"
    );
    assert_eq!(
        f("def area : Float64 = 3.14*@r"),
        "def area : Float64 = 3.14 * @r\n"
    );
    assert_eq!(
        f("enum Shape\nCircle(r : Float64)\nRect(w : Float64,h : Float64)\nend"),
        "enum Shape\n  Circle(r : Float64)\n  Rect(w : Float64, h : Float64)\nend\n"
    );
    assert_eq!(f("alias H = String->Nil"), "alias H = String -> Nil\n");
    assert_eq!(f("alias P = {Int64,String}"), "alias P = {Int64, String}\n");
    assert_eq!(
        f("lib LibC\nfun strlen(s : UInt8*) : UInt64\nend"),
        "lib LibC\n  fun strlen(s : UInt8*) : UInt64\nend\n"
    );
    assert_eq!(
        f("s = Shape::Circle(1.0)\nb = Box(Int64).new"),
        "s = Shape::Circle(1.0)\nb = Box(Int64).new\n"
    );
    assert_eq!(
        f("def f(\na : Int64,\nb : Int64)\nend"),
        "def f(\n  a : Int64,\n  b : Int64,\n)\nend\n"
    );
}

#[test]
fn patterns() {
    let src = "case s\nin Circle(r) then r\nin Rect(w: 1.0, h)\n  h\nin _\n  0\nend\n";
    assert_eq!(f(src), src);
}

#[test]
fn formats_complete_files_with_other_errors() {
    // Missing parentheses (E0107) leave the tree complete; formatting adds them.
    assert_eq!(
        f("puts a, b\nx = compute 5"),
        "puts(a, b)\nx = compute(5)\n"
    );
    assert_eq!(f("def f(a: Int64)\nend"), "def f(a : Int64)\nend\n");
}

#[test]
fn a_string_saying_error_is_no_error() {
    // Parsing told error nodes by how a dump shows them (2026-12-29).
    assert_eq!(f("puts   \"<error>\""), "puts \"<error>\"\n");
    assert_eq!(f("x = \"a#{b}<error>\""), "x = \"a#{b}<error>\"\n");
    // A real one still stops formatting, in an interpolation too.
    for src in ["x = {a: 1}", "x = \"#{f({a: 1})}\""] {
        assert!(!rain_syntax::parse(FileId(0), src).complete, "{src}");
        assert!(matches!(
            format_source(FileId(0), src),
            Err(FmtError::Syntax(_))
        ));
    }
}

#[test]
fn refuses_syntax_errors() {
    assert!(matches!(
        format_source(FileId(0), "def f("),
        Err(FmtError::Syntax(_))
    ));
    assert_eq!(format_source(FileId(0), "").unwrap(), "");
}
