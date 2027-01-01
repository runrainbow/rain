# Rain Grammar (v0)

The grammar the parser in `crates/syntax` implements. SPEC.md decides what the language is; this file says exactly how it is written. Every ```` ```rain ```` block here is parsed by a test and must already be in `rain fmt` style; every ```` ```rain-error CODE ```` block must fail with that code. When the parser changes, this file changes in the same commit.

Notation: `x?` optional, `x*` zero or more, `x+` one or more, `a | b` alternatives, `"lit"` a literal token, `NL` a statement end (newline or `;`).

## 1. Lexical structure

- Source is UTF-8. Outside strings, chars and comments, only ASCII is allowed. The text-direction controls U+202A..U+202E and U+2066..U+2069 are refused everywhere, comments and strings included (E0109, "Trojan Source"): write them as escapes (`"\u{202E}"`).
- `#` starts a comment to the end of the line, except inside strings and chars.
- Newlines end statements, except after a binary operator, `,`, `(`, `[`, `{`, `|` (block parameters), `=`, `=>`, `->` and `.`, and before a line that starts with `.`, `&.` or a closing bracket. `;` is a statement end too.

| Token | Form | Examples |
| --- | --- | --- |
| identifier | `[a-z_][A-Za-z0-9_]*`, then optionally `?` or `!` directly attached (not when followed by `=`) | `x`, `empty?`, `push!`, `_unused` |
| constant | `[A-Z][A-Za-z0-9_]*` | `Int64`, `Shape`, `MAX_SIZE` |
| field | `@` identifier | `@title` |
| label | identifier or constant directly followed by `:` (not `::`) | `title:` in `Doc.new(title: "Hi")` |
| integer | decimal, `0x`, `0o`, `0b`; `_` separators; optional suffix `_?(i8\|i16\|i32\|i64\|i128\|u8\|u16\|u32\|u64\|u128)` | `42`, `1_000`, `0xff`, `7_i32` |
| float | digits `.` digits, optional exponent, optional suffix `_?(f32\|f64)` | `3.14`, `1.0e-9`, `2.5_f32` |
| char | `'` one character or escape `'` | `'a'`, `'\n'`, `'\u{1F600}'` |
| string | `"` text, escapes and `#{expr}` interpolation `"` | `"hi #{name}"` |
| heredoc | `<<-ID` (interpolating) or `<<-'ID'` (raw); body on the following lines up to a line holding only `ID`; the terminator's indentation is removed from every line | see §3 |
| symbol | `:` identifier, only where an enum is expected | `:debug` |
| regex | `/` pattern `/` or `%r{` pattern `}` (also `()`, `[]`, `<>`, `||`; brackets nest), then option letters `i m x`; `\/` in a `/` regex is `/`; may span lines | `/\d+/i`, `%r{a/b}` |

A `/` starts a regex when what comes before can't end a value (an operator, `(`, `,`, a keyword other than `self nil true false end def`, the start of a line), or after a name with a space before the `/` and none after it (`split /,/`); otherwise it divides (`n // 2`, `a / b`, `def /(other)`, `x./(y)`).

Escapes in strings and chars: `\\ \" \' \# \n \t \r \0 \e \f \v \a \b \uXXXX \u{X...}`. Strings may span lines.

Keywords that follow `.` are method names (`range.end`, `obj.class`). A keyword can name a field after `getter`, `setter` or `property` (`getter private : Bool`; `end` only with its type following), a C struct's field, and a method (`def module`); a named argument's label may be a keyword (`new(private: true)`). Locals, parameters and block parameters can't be keywords (E0101 says the name is a keyword). `mut` and `own` are not reserved: they mark a parameter or argument only when followed by a name.

Keywords: `abstract alias break case class def do else elsif end enum false forall fun if in include lib module next nil private require return self struct super then true try unless unsafe until when while yield`, plus `of`. `getter`, `setter`, `property`, `delegate` and `new` (in `private new`) are keywords only at the start of a line in a type body. `drop` is a keyword only in `private(drop)`.

Reserved so that they produce a clear error (E0108): `begin rescue ensure raise macro with uninitialized typeof responds_to? forward_missing_to`, `$x` globals, `@@x` class variables, `{{ }}` and `{% %}`.

## 2. Files and declarations

```
file        = NL* (require NL+)* (top_item NL+)* top_item?
require     = "require" STRING
top_item    = annotation* (def | type_decl | lib | alias | constant) | test | statement
visibility  = "private" | "private" "(" "drop" ")"   # `private(drop)` only on members (below)
test        = "test" STRING "do" NL body "end"
            | ("property" | "fuzz") STRING "do" "|" input ("," input)* "|" NL body "end"
input       = IDENT ":" single
annotation  = "@[" path ("(" args ")")? "]" NL
constant    = "private"? CONSTANT "=" expr
alias       = "private"? "alias" CONSTANT "=" type
```

`private` on a top-level declaration (`def`, type, alias, constant) makes it drop-private: usable anywhere in its drop, nowhere else (SPEC §3).

Requires come first in a file, before anything else. `test`, `property` and `fuzz` blocks are declarations, allowed in any file of a drop; `rain test` runs them and `rain run` skips them. A `property` block's inputs are generated (SPEC §13); a `fuzz` block takes one input, `data : Array(UInt8)`. An input's type is a single type, not a union (the `|` closes the inputs), though `T?` works. `property`, `fuzz` and `test` are keywords only when a string literal follows. Only the entry file may hold statements (§3 of SPEC.md); that rule is checked after parsing.

```rain
require "json"
require "./parser"

MAX_LINES = 1_000
private CHUNK = 64

alias Lines = Array(String)

test "keeps lines in order" do
  assert_eq(MAX_LINES, 1_000)
end

property "doubling is even" do |n : Int32, name : String?|
  (n.to_i64 * 2) % 2 == 0
end

fuzz "parsing never panics" do |data : Array(UInt8)|
  String.from_bytes(data).to_i64
  nil
end
```

### Methods

```
def         = visibility? ("abstract" | "override")? "def" ("self" ".")? method_name params? (":" type)?
              forall? (NL clause* body "end" | "=" expr)        # abstract: (NL clause*)?
clause      = "dev"? ("expects" | "ensures") expr ("," STRING)? NL
params      = "(" (param ("," param)* ","?)? ")"
param       = ("mut" | "own")? "*"? IDENT (":" type)? ("=" expr)? | "&" IDENT? (":" type)?
forall      = "forall" type_param ("," type_param)*
type_param  = CONSTANT (":" type ("&" type)*)?
method_name = IDENT | IDENT "=" | operator
```

Operator method names: `+ - * / // % ** & | ^ << >> == != < <= > >= <=> === =~ !~ ! ~ [] []? []= &+ &- &*`. An `abstract def` has no body. `override` is a keyword only before `def`: a subclass method that replaces its parent's (SPEC §3). Inside one, `super(args)` calls the parent's version, always with parentheses.

```rain
abstract class Shape
  def describe : String = "a shape"
end

class Dot < Shape
  override def describe : String = "a dot, " + super()
end
```

```rain
def add(a : Int64, b : Int64) : Int64
  a + b
end

def area : Float64 = 3.14159 * @radius ** 2

def max(own a : T, own b : T) : T forall T : Comparable(T)
  a > b ? a : b
end

def move_to!(mut pos : Point, speed : Float64)
  pos.x += speed
end

def push!(own item : T)
  @items << item
end

def each(& : T -> Nil)
  yield @first
end

private def double(x : Int64) = x * 2
```

Contract clauses (SPEC §3, "Contracts") go on the lines between the signature and the body, one per line: `expects` and `ensures`, each a condition and an optional message (a plain string literal), maybe marked `dev`. After an `abstract def` they're the lines below it, with no `end`. The words are keywords only there: elsewhere they're names, and a clause after the body has begun is an error (E0101). In `ensures`, `result` is the returned value and `old(x)` the value of `x` on entry. A type's `invariant` lines are members (below).

```rain
def withdraw!(mut account : Account, amount : Int64) : Int64
  expects amount > 0, "amount must be positive"
  dev expects account.balance >= amount
  ensures result == old(account.balance) - amount
  account.balance -= amount
  account.balance
end

module Shape
  abstract def area : Float64
    ensures result >= 0.0
  abstract def name : String
end
```

```rain-error E0101
def f(x : Int64) : Int64
  y = x + 1
  expects y > 0
  y
end
```

In a type, `private def` is type-private (the type's own methods call it) and `private(drop) def` is drop-private (any code in the drop calls it). At the top level `private` already means the drop, so `private(drop)` there is an error (E0101) whose fix removes `(drop)`; so is it on a type, an alias or a constant. Rain has no `protected` or `internal`: written before `def`, each is an error (E0108) that says what to write.

```rain
class Connection
  @open : Bool = false

  private(drop) def finish_transaction(commit : Bool) : Nil
    @open = false
  end

  private(drop) def self.raw(fd : Int64) : Connection
    new
  end

  private def reset
    @open = false
  end
end
```

```rain-error E0101
private(drop) def helper : Int64 = 1
```

```rain-error E0108
class Pool
  protected def size : Int64 = 0
end
```

### Types

```
type_decl   = "private"? "abstract"? ("struct" | "class" | "module") CONSTANT type_params?
              ("<" type)? NL member* "end"
            | "private"? "enum" CONSTANT (":" type)? NL enum_member* member* "end"
type_params = "(" type_param ("," type_param)* ")"
member      = annotation* (field | accessor | def | type_decl | alias | constant | include
                           | delegate | visibility "new" | invariant) NL
invariant   = "dev"? "invariant" expr ("," STRING)?            # struct and class bodies
field       = FIELD ":" type ("=" expr)?
accessor    = ("private" "(" "drop" ")")? ("getter" | "setter" | "property") (IDENT | "end") ":" type ("=" expr)?   # `end` only before its type (Range#end)
include     = "include" type
delegate    = "delegate" IDENT ("," IDENT)* "," "to:" expr
enum_member = CONSTANT ("(" param ("," param)* ")" | "=" expr)? NL
```

```rain
struct Doc
  @title : String
  @lines : Array(String)

  def add_line!(s : String)
    @lines << s
  end

  def word_count : Int64 = @lines.sum { |l| l.split.size }
end

class Account
  getter owner : String
  property nickname : String? = nil
  @balance : Int64 = 0

  def self.from_snapshot(owner : String, balance : Int64) : Account
    new(owner: owner, balance: balance)
  end
end

struct Email
  private new
  getter value : String
end

class Session
  private(drop) new
  private(drop) getter token : String
  private SECRET_BYTES = 32
end

class Cart
  getter items : Array(Int64)
  invariant items.size <= 500, "a cart holds at most 500 items"
end

abstract class Shape
  abstract def area : Float64
end

class Circle < Shape
  @[Json::Field(key: "radius")]
  @r : Float64

  def area : Float64 = 3.14159 * @r * @r
end

module Comparable(T)
  abstract def <=>(other : T) : Int32
end

@[Derive(Eq, Hash)]
struct Version
  include Comparable(Version)
  @major : Int64
  @minor : Int64
end

enum Shape
  Circle(r : Float64)
  Rect(w : Float64, h : Float64)
end

enum Color : UInt8
  Red
  Green = 2
end

class Report
  @items : Array(String) = []
  delegate size, empty?, to: @items
end
```

### C interop

```
lib        = "lib" CONSTANT NL (lib_item NL)* "end"
lib_item   = annotation* fun | lib_struct | alias
fun        = "fun" IDENT ("=" (IDENT | CONSTANT))? "(" (IDENT? ":"? type ("," ...)*)? ("," "...")? ")" (":" type)?
lib_struct = "struct" CONSTANT NL (IDENT ":" type NL)* "end"
```

```rain
@[Link("c")]
lib LibC
  struct Timeval
    tv_sec : Int64
    tv_usec : Int32
  end

  alias Fd = Int32

  fun strlen(s : String) : SizeT
  fun gettimeofday(tv : Timeval*, tz : Void*) : Int
  fun printf(format : UInt8*, ...) : Int
end
```

This is the full syntax. The checker accepts less for now (SPEC §12): parameters are numbers, `Bool`, pointers and `String`; variadic functions can't be called; every call needs `unsafe`. Calls look like class methods: `LibC.strlen("rain")`. `LibC::Int`, `LibC::SizeT` and the other platform names come from the core library and work in any `lib`.

`fun name = CName(...)` gives a C function a Rain name of its own: the call is `Lib.name`, the C symbol `CName`. The Rain name must then be snake_case (E0201); without `=` the C name is used as it is. `@[Link("LLVM", ldflags: "-L/opt/llvm/lib")]` adds linker flags.

```rain
@[Link("m", ldflags: "-L/usr/lib")]
lib LibM
  fun cube_root = cbrt(x : Float64) : Float64
end
```

`pointerof(x)`, `sizeof(T)` and `arr.to_unsafe` parse as ordinary calls; the checker gives them their meaning (SPEC §12).

```rain
lib LibC
  fun memset(p : UInt8*, c : Int32, n : UInt64) : UInt8*
end

buf = [1_u8, 2_u8, 3_u8]
unsafe do
  LibC.memset(buf.to_unsafe, 0, sizeof(UInt8).to_u64 * 3)
end
```

## 3. Statements and expressions

```
body       = (statement NL+)*
statement  = expr ("if" expr | "unless" expr)?
           | targets "=" expr ("," expr)*          # multiple assignment
           | IDENT ":" type "=" expr               # local with a declared type
expr       = assignment
```

Precedence, highest first. Binary operators are left-associative except `**` and assignment.

| Level | Operators |
| --- | --- |
| postfix | `.name`, `.name(args)`, `[args]`, `[args]?`, `::`, call blocks, `.@field` |
| prefix | `!` `~` `-` `+` `&-` `try` |
| power | `**` `&**` |
| multiplicative | `*` `/` `//` `%` `&*` |
| additive | `+` `-` `&+` `&-` |
| shift | `<<` `>>` |
| bitwise and | `&` |
| bitwise or | `\|` `^` |
| comparison | `<` `<=` `>` `>=` `<=>` |
| equality | `==` `!=` `===` |
| logical and | `&&` |
| logical or | `\|\|` |
| range | `..` `...` |
| conditional | `? :` |
| assignment | `=` `+=` `-=` `*=` `/=` `//=` `%=` `**=` `<<=` `>>=` `&=` `\|=` `^=` `&&=` `\|\|=` `&+=` `&-=` `&*=` |

`try` applies to the postfix expression that follows it: `try a.b(c) + 1` is `(try a.b(c)) + 1`.

A prefix operator applies to the whole postfix expression after it, method calls included: `-1.5.abs` is `-(1.5.abs)`, as in Rust. The checker warns about a minus before a method call on a number literal (L0007, docs/diagnostics.md); write `-(1.5.abs)` (what `rain fix` writes, the same value) or `(-1.5).abs` (a negative number).

```rain
total = price * qty + tax
flags = a & b | c
ok = x > 0 && y <= 10 || done
n = try parse(input)
label = count == 1 ? "item" : "items"
total += 1
first, rest = pair
low, high = 1, 10
count : Int32 = 0
```

### Literals

```rain
values = [1, 2, 3]
names = []
ages = {"noah" => 42}
empty = {}
pair = {1, "a"}
span = 1..10
upto = 1...10
c = 'x'
greeting = "hi #{name}, you have #{count + 1} messages"
bits = 0b1010_u8
render(:debug)
digits = /\d+/i
path = %r{^/src/(\w+)}
found = "a1" =~ /\d/
text = <<-TEXT
  Dear #{name},
  thanks.
  TEXT
line = __LINE__
here = __FILE__
folder = __DIR__
```

`__FILE__`, `__DIR__` and `__LINE__` are tokens of their own, replaced when the file is checked (SPEC.md, "Literals beyond the list above").

### Calls and blocks

```
call      = (receiver ".")? method_name ("(" args ")")? block?
          | method_name arg                      # command form, see below
args      = arg ("," arg)* ","?
arg       = expr | LABEL expr | "*" expr | "mut" expr | "&." chain | "&" expr | type
block     = "do" block_params? NL body "end"
          | "{" block_params? body "}"
block_params = "|" "mut"? IDENT ("," "mut"? IDENT)* "|"
proc      = "->" ("(" param ("," param)* ")")? (":" type)? ("{" body "}" | "do" NL body "end")
```

A `(` directly after a method name (no space) starts its argument list. A `{` or `do` after a call is that call's block.

The grammar doesn't say what a block is: the method called decides (SPEC §8). One that yields runs it during the call; one that doesn't keeps it as the proc for its one unfilled proc parameter (`Http::Server.new { |req| ... }`). A `mut` before a block's parameter says that the block changes what it's lent there (SPEC §8): `yield mut x` and `p.call(mut x)` hand it over. A `->` parameter's type is optional in the grammar; the checker requires it only where no proc type is expected (E0406).

**Parentheses rule (SPEC §15):** a call may omit its parentheses only when it has exactly one argument, no block, and is a whole statement. Anything else is E0107, with a fix that adds the parentheses.

```rain
puts "hello"
doc.add_line!("hello world")
list.push!(list.size)
move_to!(mut player.pos, player.speed)
copy(src, dst, overwrite: true)
items.each do |item|
  puts item
end
names = users.map(&.name)
squares = nums.map { |n| n * n }
handler = ->(x : Int64) { x * 2 }
double : Int64 -> Int64 = ->(x) { x * 2 }
server = Http::Server.new { |req| Http::Response.text("hi") }
s = Shape::Circle(1.0)
box = Box(Int64).new(value: 1)
ok = value.is_a?(String)
```

```rain-error E0107
puts a, b
```

```rain-error E0107
x = compute 5
```

### Control flow

```
if        = "if" expr NL body ("elsif" expr NL body)* ("else" NL body)? "end"
unless    = "unless" expr NL body ("else" NL body)? "end"
while     = ("while" | "until") expr NL body "end"
case_when = "case" expr? NL ("when" expr ("," expr)* ("then" statement | NL body))+
            ("else" NL body)? "end"
case_in   = "case" expr NL ("in" pattern ("," pattern)* ("if" expr)? ("then" statement | NL body))+
            ("else" NL body)? "end"
unsafe    = "unsafe" "do" NL body "end"
jump      = ("return" | "next" | "break") expr? | "yield" ("(" args ")" | arg)?
```

The condition of `if`, `unless`, `while` and `until` may be an assignment: `if user = find(id)`. `then` appears only in `case` arms; other bodies start on the next line.

```rain
if user = find_user(id)
  puts user.name
elsif admin?
  puts "admin"
else
  puts "nobody"
end

return unless order
puts "big" if total > 100

while i < 10
  i += 1
end

case n
when 1, 2 then puts "small"
when Int64
  puts "other"
else
  puts "?"
end

unsafe do
  LibC.strlen(ptr)
end
```

### Patterns

```
pattern = "_" | IDENT | literal | path | path "(" field_pat ("," field_pat)* ")"
        | "{" pattern ("," pattern)+ "}"
field_pat = LABEL pattern | pattern
```

A bare identifier binds a variable; a constant path is a type, enum member or variant; `path(...)` destructures a variant or struct; `{...}` matches a tuple's values. Patterns nest. Variants of the matched enum may be written without their enum's name. An arm's `if` guard comes after its patterns and sees the names they bind.

```rain
def area(s : Shape) : Float64
  case s
  in Circle(r) then 3.14159 * r * r
  in Rect(w, h) then w * h
  end
end

case event
in Draw(Circle(r), 0) then puts "circle on the base layer"
in Draw(Rect(w, h), _) if w == h then puts "square"
in Draw(_, layer) then puts layer
in Clear then puts "clear"
end

case {x, y}
in {0, 0} then puts "origin"
in {0, _}, {_, 0} then puts "on an axis"
in _ then puts "elsewhere"
end

case value
in Int64 then puts "int"
in String, Char then puts "text"
in nil then puts "none"
in _ then puts "other"
end

case shape
in Circle(r: 0.0) then puts "dot"
in Shape::Rect(w, h)
  puts w * h
in _ then puts "other"
end
```

## 4. Types

```
type   = union
union  = single ("|" single)*
single = path ("(" type_arg ("," type_arg)* ")")? ("?" | "*")*
       | "{" type ("," type)* "}"                   # tuple
       | "(" "mut"? type ("," "mut"? type)* ")" "->" type?   # proc
       | "mut"? single "->" type?                   # proc with one parameter
       | "self"
type_arg = type | "-"? INT                          # an integer argument (SPEC §5)
```

A generic argument may be an integer literal: `StaticArray(UInt8, 16)`. The parser reads any integer there (a minus sign and a suffix too) and the checker says what's allowed: a literal without a suffix, 0 to 2,147,483,647, or an integer parameter in scope (E0513 otherwise). An integer parameter is declared `N : Int64` in `forall` or a type's parameters (`struct Ring(T, N : Int64)`).

```rain
alias Block = StaticArray(UInt32, 16)
alias Grid = StaticArray(StaticArray(Float64, 4), 4)?

def sum(a : StaticArray(Int64, N)) : Int64 forall N : Int64
  0
end
```

```rain
alias Handler = String -> Nil
alias Pair = {Int64, String}
alias MaybeName = String?
alias Result = Int64 | ParseError
alias Callback = (Int64, String) -> Bool
```

## 5. Not in v0

Each of these parses far enough to report E0108 with a pointer to what Rain uses instead: `begin`/`rescue`/`ensure`/`raise` (use error unions and `try`), `macro` and `{{ }}`/`{% %}` (use derives), `with ... yield`, `uninitialized`, `typeof`, `responds_to?`, `forward_missing_to`, `$globals`, `@@class_vars` (use constants or `Shared(T)`), named tuples `{a: 1}` (use a struct), `**double_splat`, `def initialize` (use the generated `new` or a `def self.` constructor).

```rain-error E0108
def initialize(@x : Int64)
end
```

```rain-error E0108
begin
  work
rescue
  puts "failed"
end
```

Not parsed yet, to be added with the milestone that needs them: `as`/`as?` casts, `out` (`pointerof` covers it for now), `select`, method pointers `->name`, percent literals (`%w[]`), `protected`, block parameter unpacking `|(a, b)|`, and splats in multiple assignment.
