# Porting the compiler to Rain: working notes

How the port in `selfhost/` is written, for whoever ports the next file. The rule that keeps the Rust compiler safe: (a port commit never changes `crates/`, `tools/`, `std/` or `runtime/`).

## The target

- One drop per Rust crate, one Rain file per Rust file, with the same names and order of functions where Rain allows, so a file and its port read side by side. Each Rain file starts with a comment naming its Rust file.
- The port's output must be byte for byte the Rust compiler's. `rain dump LAYER PATH` prints each layer; `selfhost/compare` runs two compilers and shows the first difference. Stage 1's layer is `rain dump syntax FILE_OR_DIR`: for each `.rn` file, `== file NAME`, `== tokens` (one token per line: kind, payload, `@START-END`, then ` s` for space before and ` l` for line start; strings list their parts one level deeper), `comment @START-END` lines, `== ast complete BOOL` and the AST dump, `== diagnostics` and the JSON, `== fmt` and the formatted text or `error: ...` (crates/driver/src/dump.rs, `syntax_file`).
- Rust's `{:?}` on strings and chars is `RustDebug.str` / `RustDebug.char` (selfhost/syntax/src/syntax/debug.rn).

## Rain, as the port meets it

- Each file `require`s the files whose types it names (E0216 otherwise; `rain fix` adds them). Another drop's types are `Drop::Name` (`Diagnostics::Span`); files under `test/` see the drop's own types that way too.
- Parameter modes come before the name: `mut out : String`, `own x : T`. Arguments: `f(mut out)`.
- A private method's return type is inferred from its body, so one whose last expression is an `if` without `else` fails (E0419): declare `: Nil`.
- There's no `Array.new(size, value)`: start with `[] of T` and push (`n.times { a << 0 }`).
- An enum's data variants are matched with `case x in Variant(a, b)`; the names a pattern binds are lent (clone to keep). An arm with alternatives can't bind names (E0508): one arm each. `case x in A, B then ...` works when nothing is bound.
- A struct or enum can't hold itself inline: `Box(T)` (`b.value` lends the value), `Array(T)`, or a nilable `Box(T)?`. Wherever the Rust tree has `Box`, the Rain one does.
- Names clash with standard types (`File`, `Path`, `Pattern`, `Range`, `Array`, `Hash`, `Error`, `Nil`, `Bool`, `Char`, `HashEntry`, ...) and with keywords (`then`, `of`, `def`, `until`, `forall`, `private`, `self`, `end`): rename with a suffix and say so in the file's header.
- `Char#ord` is an `Int32`; Rain never converts numbers implicitly (`.to_i64`).
- Strings: `bytesize`, `byte_at(i)` (a `UInt8`), `byte_slice(start, count)`, `char_at_byte(i)`, `each_char`, `chars`; build with `<<`. Work in byte offsets as the Rust code does; spans are byte offsets.
- An unnamed `Bool` argument is lint L0002; name it (`f(x, strict: true)`). (Until 2026-11-20 `rain fix` named only the literal, leaving later positional arguments to bind wrongly, E0416; it now names them too.)
- Doc examples compare `inspect` text: `x == Severity::Error # => true` rather than `# => Severity::Error`, and the same for strings holding escapes.
- A library drop warns (L0004) for each public declaration without a doc example. The port's drops keep doc examples on their entry points and accept the warning elsewhere for now.

## Idioms found porting the syntax crate

- `T | Abort` with `try` stands in for `Result<T, Abort>` and `?` (the parser's `PResult`).
- `pub(crate)` is `private(drop)`; internal methods marked so raise no L0004.
- Rust code that keeps a reference to an element keeps an index instead: an element or a getter's value can't be bound to a local even to read it (E0306), so re-index (`@toks[i].op?(...)`) or pass it to a helper method.
- A local keeps one type for the whole method: Rust's reused short names (`t`, `d`, `k`) need distinct names.
- To move fields out of another type, reopen it in your file and add `take_x! = replace(mut @x, ...)`; a type of the same drop may be reopened in any of its files, but an enum can't be (E0410).
- A field can't be changed through a pattern binding (`d.is_override = true` on a just-parsed `Def`): pass the value in when building it.
- `Expr#each_child` (children.rn) yields what Rust's `Expr::children` returns, in the same order, since Rain can't return an array of borrows.
- A `Char?` from `char_at_byte` compares with a `Char` directly.
- Test files' private top-level `def`s share one namespace across `test/`: prefix them per file.

## Idioms found porting the hir crate (stage 2)

- Ids are copy structs (`TypeId.new(3)`, `t.index` for Rust's `.0`); `Ty` is a data enum deriving `Eq, Hash, Compare, Clone`, ordered as Rust's derived `Ord`. A struct deriving `Compare` that's used as a `SortedMap` key also writes `include Comparable(T)` (gap 8).
- Rust's `BTreeMap`/`BTreeSet` are `SortedMap`/`SortedSet` (selfhost/hir/src/hir/sorted_map.rn). `m[k]?` copies the value; read a big one in place with `m.values[m.index_of(k)]`; change one with `m.update!(k, default) { |v| ... }` or `m[k] = v`.
- A method can't return a borrow, so Rust's `prog.ty(id)` is `prog.types[id.index]` written where it's read (or passed to a helper). Program fields are `property`s: `p.types[i].fields << f` and `p.types[i].is_copy = true` change them in place.
- Inside an enum whose variants share std types' names (`Prim::String`, `Prim::Array`), those names mean the variants: write the std types as `::String`, `::Array(Prim)` in its methods.
- A local's type is declared with `x : T? = nil` (`nil.as(T?)` is E0002, gap 3).
- `try` inside a block (`n.times do ... try f! ... end`) returns from the method, as `?` in a Rust loop does.
- The `Checker` owns a copy of its input and each pending entry a copy of its piece of syntax, where Rust borrows both. A `!` method can't be given part of `@input` (it would lend `self` while changing it): `collect!` clones each file's items first, and a pending list is taken out with `replace(mut @pending_x, [] of ...)` before its entries are worked on.
- A struct with a nilable field isn't a copy type (`TypeId?` is a union): `CheckScope` keeps its owner as an `Int64` index (`owner_at`, -1 for none) so scopes copy as Rust's do.
- The interned tables (`apps`, `unions`, `procs`) are numbered in the order things are interned, and the dump prints them whole: every `app!`, `union_of!`, `subst!` and `self_type!` has to happen in Rust's order, even ones whose result is thrown away.
- Rust's `Cx` borrows the checker. The port keeps the state of the body being checked in the checker (`Checker#cx`), so `Cx` methods are `Checker` methods reading `@cx.locals`, `@cx.narrow`, ...; each place Rust makes a `Cx` swaps a fresh one in with `saved = replace(mut @cx, Cx.make(...))` and puts `saved` back after taking its locals, so a body checked while another is (an inferred return type, a constant's value) leaves the outer one as it was.
- The syntax being checked is cloned once per body (`check_fn!` clones its `Def`), then lent down the calls; a `CallArg` owns a copy of its argument's syntax (Rust's borrows), so arguments are cloned once per call.
- Rust's `Result<T, Expr>` where every `Err` is `Cx::error(span)` is `T?` (`field_target!`): the caller makes the error expression with the span it passed.
- Rust's `narrow.retain(...)` (a `SortedMap` has no `retain`) rebuilds the map; Rust's `for_each_child_mut` over a body is `map_children!`, and the port only rebuilds subtrees that change (`link_proc_vars!`, `coerce_returns!`), since each rebuild clones.
- `u128` arithmetic (integer literals up to `i128::MAX`) is four 32-bit limbs in `UInt64`s (`Bodies.parse_int`), multiplied with `&*` (compiler bug 1).

## Idioms found porting the codec and interface files (stage 2)

- Rust's serde derives and `postcard` are written out by hand: `PostcardWriter` and `PostcardReader` (hir/src/hir/postcard.rn) write and read postcard's primitives, and each type's encoding is a method writing its fields in the order serde's derive does (the syntax tree's in ast_codec.rn, reopening both types; a checked body's in codec.rn's `BodyWriter`/`BodyReader`; the interface file's own in interface_file.rn). Enum variants are written by their index in Rust's order, with a `case` each way.
- Rust's thread-locals (span_codec.rs's mode, depth and "outside" flag; codec.rs's `SAVING` and `LOADING`) are values the writer or reader carries: diagnostics' `SpanCodec` in `PostcardWriter#spans`, `Saving` in `BodyWriter#sv`, `Loading` in `BodyReader#l`. Rust's `Option` result for "a span was outside" is the caller reading `w.spans.outside` after writing.
- Decoding returns `T | PostcardError` and every read is `try`ed, so the first malformed byte fails the whole load, as `?` on serde's errors does. Sequences are read with `while` loops (a crafted length fails when the input runs out, without allocating first).
- A local narrowed by `return nil if x.nil?` is used directly: rebinding it with `if y = x` is gap 25.

## Idioms found porting the mir crate (stage 3)

- Rust's `Builder` borrows the `Lowerer` while one function is lowered, and builders never nest: as stage 2's `Cx`, the builder's state is a field of the lowerer (`Lowerer#b`) and every builder method is a `Lowerer` method (`self.l.x` is `@x`, the builder's `self.x` is `@b.x`). Two names clash and are renamed: the builder's `ty` is `bty!`, its `lty` is `blty`. Each place Rust makes a `Builder` sets `@b = Builder.make(...)` and takes `@b.locals` and `@b.blocks` out with `replace` afterwards.
- The lowerer owns the checked program (`@hir`). What's lowered is cloned out of it first (a `!` method can't be given part of `@hir`): a function's body when its job starts, a proc's or spawned block's expression into its job, an inlined method's body and its parameters' defaults. Methods Rust gives a `&hir::FuncDef` take its `Hir::FuncId`. What Rust keeps by reference across calls is cloned: a scope's checked locals, the block an inlined method yields to (`Yieldee#arg`), cloned again out of `@b.scopes` before it's lowered.
- Rust's `Option<&'p hir::Expr>` parameter is the `Box(Hir::Expr)?` the tree holds; `&[Option<hir::Expr>]` is `Array(Hir::Expr?)`.
- Rust keys a set of procs by their address (`borrowing: BTreeSet<*const Expr>`); the port keys them by span and local range (`Lowerer.proc_key`), which is the same identity for every proc the checker makes.
- Rust's `at_region(region, span, |b| ...)` closure is `region_enter!` (returns the window to restore, nil when unchanged), the lowering, then `region_leave!`; mind closures that `return` early.
- The maps Rust only looks things up in (instances of structs, functions, interfaces, vtables, proc interfaces) are `Hash`es keyed by the types' text (`Lty#key`, `Lowerer.fn_key`), since an `Array` isn't `Hashable`.
- Rust's `BTreeSet<Capability>` is a bit set and its `BTreeMap<Capability, Use>` an array of six `CapUse?`, both read in the enum's order as Rust iterates them (driver/caps.rn). The ownership checker's `BTreeMap<(u32, Vec<u32>), Empty>` is a `PathMap`: parallel arrays kept in Rust's key order, searched by binary search (borrowck.rn).
- Rust's `i128` interval arithmetic (proven.rs) is `Wide` (a sign and a 128-bit magnitude, saturating at `i128`'s range); `Const::Int`'s `i128` is `Hir::I128`, which holds every integer type's values.
- hotswap.rs compares functions by their `{:?}` text: `MirDebug` writes Rust's derived Debug text for every MIR type, so the port's keys are the Rust ones.
- Rust's stable `sort_by_key` over diagnostics is a merge sort (`Driver.sort_by_span`); don't rely on a sort's stability.

## Idioms found porting the backend (stage 4)

- Rust's `Module` borrows the program and the source map and its `FnGen` borrows the function; neither can be held in a Rain value. One struct, `Codegen::Gen`, holds the unit's state and the function's (reset by `start_unit!` and `start_fn!`) and owns the source map (sites read it); the program and the function are parameters. Every `Module` method takes `p : Mir::Program` first (`m.ty(t)` is `ty(p, t)`); every `FnGen` method that takes Rust's `m` takes `p` and `f : Mir::Function` (`self.value(m, op)` is `value!(p, f, op)`). The statements and rvalues passed down are lent parts of `f`, a parameter, so `!` methods take them without a clone (stage 3 cloned what it lowered out of `@hir`; here nothing is cloned per statement).
- Field names that would meet a method are renamed: `Module::body` is `defs`, `FnGen::site` `cur_site`, `FnGen::abi` `fabi`, `FnGen::global_locals` `glocals`; Rust's local `p` (a place, or a pointer's IR name) is `pl` or `ap`, since `p` is the program. `ExitNode::next` is `next_node` (gap 20).
- Rust's `writeln!(s, ...)` is `s << "...\n"`; long fixed texts (`DECLS`, `METADATA`, the summing loop's fast path) are heredocs (`<<-'X'` raw, `<<-X` interpolating; neither ends with a newline, so `+ "\n"` where Rust's does).
- Rust's `0x{:016X}` of a float's bits is `bits.to_s(16, precision: 16, upcase: true)`; an `f32` constant is `v.to_f32.to_f64.to_bits`.
- Maps only looked up (`cstrs`, `lits`, `copies`, `here`, `folded`) are `Hash`es and `Set`s; those printed in order (`decls`, `helpers`) are `Hir::SortedMap`s.
- Rust's `i128` constant folding is `Mir::Wide`'s saturating arithmetic: where Rust's `checked_mul` gives `None`, the saturated value is outside every integer type's range, so not folded either way.
- `cfg!(target_os = "macos")` (a patch's constructor) can't be asked in Rain: `Gen#host_macos`, set by the caller (gap 42).
- `crate::keep_checks()` reads `RAIN_KEEP_CHECKS` in the backend; the port's caller reads it and passes it to `Gen.make`, so `unit_ir!` needs no capability.
- emit.rs's inkwell calls are `Llvm::Compiler.compile` (selfhost/llvm), in the same order (data layout written before the IR, verify, stack probes, `sanitize_address`, passes, `RAIN_DUMP_OPT_IR`, sections, the object into memory); emit.rs's choices (passes, CPU, level) are `Codegen::Emit.settings`. The codegen drop and the driver list and grant `ffi, exec, fs.read, fs.write, env` for it.

## Language gaps the port found (Rust-first candidates, not changed yet)

1. Narrowing a plain enum with `!=` blocks its methods: after `if k != Kind::A`, `k.word` is E0503 on `Kind::B | Kind::C`.
2. **Fixed 2026-11-22 (Q17, Rust first):** A ternary with `nil` doesn't infer a nilable type: `c ? x : nil` is E0403. A `T` branch and a `nil` branch now make a `T?`, in `? :`, `if`/`else`, `unless`/`else` and `case` (SPEC §6).
3. `nil.as(Box(T)?)` reports E0002 "type arguments arrive in M6", a stale milestone message.
4. A module's private `def self.` methods can't be called from a struct nested in that module (E0412).
5. `assert` takes no message.
6. A private setter whose body is `@x = v` is E0304 ("returns a borrow") until it declares `: Nil`.
7. Reading an element or a getter's value into a local, even only to read it, is E0306.
8. A derived `Compare` doesn't satisfy a generic bound in a field's type: with `struct Sorted(K : Comparable(K))` and `@[Derive(Eq, Compare)] struct Id`, a field `getter ids : Sorted(Id)` is E0506 "Id doesn't include Comparable(Id)" (field types are resolved before derives add their includes); writing `include Comparable(Id)` too works around it.
9. Inside an enum, a variant named like a std type shadows it everywhere in the enum's body: in `enum Prim; String; Array; ...`, `def name : String` is E0403 (the branches are `Prim::String`) and `Array(Prim)` is E0504 "`Array` isn't generic".
10. Pattern bindings are always lent, even from an owned value, and so are a block's parameters: an enum's payload can't be moved out or changed in place, so Rust's `for_each_child_mut` is `map_children!`, which rebuilds the kind from what the block returns (the block clones what it keeps).
11. A tuple pattern doesn't match a nilable tuple: `case v in {t, n}` on a `{TypeId, Int64}?` is E0508 "not a tuple of 2 values" (bind it with `if x = v` first).
12. A name first bound by `if found = h[k]?` stays a lent binding for the rest of the method: assigning it a new value later (`found = Id.new(...)`) is E0307 "can't change a value of `h` through `[]`".
13. `x.as(T)` can't take one member out of a union (`Generated | TemplateError`): E0503 with E0417; narrow with `is_a?` or `case`.
14. A plain enum isn't `Equatable` without `@[Derive(Eq)]`: `==` works on two values, but `assert_eq` on an `Array` of them is E0506.
15. There's no `loop do`: a `while` with a flag stands in.
16. **Fixed 2026-11-22 (Q11, Rust first):** There's no nil-coalescing (`x || default` on a nilable is E0414): `if v = x ... else ... end`. As a value, `x || default` is now the nil default (SPEC §6).
17. **Fixed 2026-11-22 (Q12):** A field can't be named `module` (E0101).
18. Appending through a getter's field (`g.src << s`) is E0307: a `!` method on the type does it. (Q16, 2026-11-22: `h[k] << x` and `d[i] << x` now change the value in place; a getter's field still needs `property`.)
19. **Fixed for `os`-layer types 2026-11-22 (Q13; `scope` as a local is still E0703):** A type can't be named like a core type in another drop: `struct Scope` is E0413 ("a core type and can't be reopened"), and a local or parameter named `scope` is E0703 as soon as a method is called on it (`scope.drop`), since `scope` is the structured-concurrency name. Rust's `Scope` is `CheckScope`, its `scope`s are `sc`.
20. **Fields and getters fixed, the rest say so, 2026-11-22 (Q12, item 1):** Keywords can't be names, with errors that don't say so: `getter fun : Fun` (E0101 "expected a field name"), a block parameter `|fun|`, a local `lib : String?` (E0101 "expected the lib's name"), `getter next : Node?`, `getter def : Def`.
21. A local is declared with a type once per method: a second `problem : String? = nil` in another branch is E0410 ("already a local variable"); rename it.
22. `Array#resize!` takes a fill value and there's no `truncate`: pop in a loop.
23. Integer types have no `MAX`/`MIN` constants: `UInt64::MAX` is E0402 ("`UInt64` has no type or constant `MAX`"); write the literal (`18446744073709551615_u64`).
24. A `case` on a nilable enum can't match its variants: with `k : K?`, `case k in A(x)` is E0502 ("the value is K? here, never K::A"), where Rust's `match` on `Option<K>` would take `Some(K::A(x))`; bind it with `if kk = k` first (as gap 11).
25. Once flow typing has narrowed a nilable local (after `return 0 if x.nil?`, or a `T?` local assigned a `T` in both branches of an `if`), `if y = x` is E0414 "condition must be Bool, found String", a message that doesn't say why: use `x` directly.
26. A struct named with two capitals in a row is E0202 ("isn't CamelCase; acronyms count as one word"): Rust's `NKey`, `NBase` and `MPat` are `NarrowKey`, `NarrowBase` and `MatchPat`.
27. Rain ends a program whose calls nest more than 10,000 deep (R0105, `RAIN_MAX_DEPTH` in the runtime), half the 20,000 levels of nesting span_codec.rs's `nest` lets a loaded tree have (the Rust compiler runs on a 1 GB stack). The port's decoders make up to six calls per level (a `def` whose parameter's default holds a `def`), so `SpanCodec::MAX_DEPTH` is 1,600 in the port: a tree nested 1,601 to 20,000 deep loads in Rust and fails to load in the port (cleanly; past 1,600 levels the port would otherwise panic with R0105 on a crafted file). Trees the parser and checker make are far shallower, and the port's own parser and checker recurse too. A deeper limit needs either a bigger call-depth limit or decoders that keep their own stack.
28. There's no derive or reflection for a binary format (serde's `Serialize`/`Deserialize`): each type's encoding is written out by hand, so a field added to the AST or to a checked body must be added to ast_codec.rn or codec.rn too, in Rust's order, or the bytes stop matching (`rain dump codec` shows it).
29. **Fixed 2026-11-23 (Q22a, Rust first):** A tuple literal holding a nilable local that flow typing has narrowed to nil has `Nil` in that place: with `none : {Span, String}? = nil`, returning `{"x", none}` from a method declared `{String, {Span, String}?}` is E0403 ("found {String, Nil}"). A method returning the nilable type gives a typed nil (`Mir.declared(decl, "", whole: false)`). A tuple literal where a tuple type is expected now widens element by element, so `{"x", none}` fits (SPEC §15).
30. A data variant whose payload is a variant written as a constant path is read as a generic type where it's a call argument or an array element: `temp!(Ty::Prim(Prim::Bool))`, `Box.new(Ty::Prim(Prim::Bool))`, `[Ty::Prim(Prim::Nil)]` and `ms.includes?(Ty::Prim(Prim::Nil))` are E0002 "type arguments arrive in M6" (a stale message too). Bind it to a local first, or wrap it in parentheses (`f((Ty::Prim(Prim::Int64)))`); `f(Ty::Prim(p))` with a local `p` is fine.
31. After `case` narrows a data enum's value to some of its variants, its methods are gone: `t.clone` is E0405 ("Ty::Struct has no method `clone`") or E0503 ("narrow it to one type first"). Pass it to a helper whose parameter has the enum's type (`Program.same(t)`).
32. `finalize` can't name a field or method (E0310 "runs automatically and can't be called"), and a struct with a field named so can't derive `Clone` (E0607): `StructDef#finalize` is `finalizer`.
33. An enum holding an `Array` of itself can't derive `Hash` (E0506 "Array(Ty) ... doesn't include Hashable"): MIR's `Ty` and lowering's `Lty` derive `Eq` and `Clone` only.
34. `include Equatable` takes no type argument while `include Comparable(T)` does (`include Equatable(Place)` is E0504).
35. Gap 7 reaches constants and tuples too: `code = Diagnostics::Codes::E0313` is E0306 ("a constant, lent where it's read"), and so is `x = pair[0]` for a method's tuple result; `.clone` them.
36. A value read with `h[k]?` stays lent as gap 12's binding does: `if cs = idx.callers[o]?` and then changing `idx` in the loop is E0313; get a clone from a helper method.
37. A local keeps its type across `case` arms (gap 21 again): after `if p = place_of!(e)`, a later `p = Prim::Int64` in another arm is E0403; and a name first bound by `if i = arr.index(x)` stays `Int64?` for the rest of the method, so a later counter `i = 0` needs another name.
38. Gap 35 reaches a method's tuple result too: `ret = signature(p, f)[0]` and `x = value!(p, f, op)[1]` are E0306 ("lent by a getter"); `.clone` them.
39. A `mut` parameter can't take a temporary: `Ir.may_finalize(p, ty, [] of Int64)` with `mut seen : Array(Int64)` is E0309; bind a local and pass `mut seen`.
40. `rain fmt` moves a comment written above an `in` arm into the previous arm's body (re-indented), e.g. `# x` above `in Mir::Ty::StaticArray(e, n)` in `Gen#ty`. Cosmetic.
41. **Fixed 2026-11-22 (Q11):** There's no nil-coalescing for a method's nilable result either (gap 16 again): `Ir.callee_of(rest) || ""` and `text.byte_index("\n", i) || n` are E0414; `if x = ... else ... end`.
42. A program can't ask which OS it runs on (Rust's `cfg!(target_os = "macos")`): there's no `Os.platform` or compile-time flag. The backend's patch constructor takes it from its caller (`Gen#host_macos`).
43. `rain fix` on the codegen drop (7,700 lines) ran over 120 s before it was stopped; it had applied most of its `.clone` fixes by then.

44. A program can't ask its own user id or a file's owner: there's no `Process.uid` (Rust's `geteuid`), and `File::Info` has no owner. The cache folder's check (`Cache.private_dir`, native.rs's `private_dir`) can't refuse a folder that belongs to another user, and the fallback folder without `HOME` (`rain-cache-UID`) asks `id -u`.
45. There are no mutable globals, so Rust's process-wide flags (`lock::OFFLINE_FLAG` set by `--offline`, `cache::READ_ONLY`) have no direct port: `LockFile.set_offline` sets `RAIN_OFFLINE=1` in the environment (the commands it runs see it too), and `read_only` is left out for now.
46. `File::Info` has no access time, and `Os.set_mtime` sets both times: a program can't change a file's modification time alone (Rust's `File::set_modified`), as cache.rs's last-used mark does. The port's mark sets both; the trim reads only the modification time.
47. **Fixed 2026-11-22 (Q13):** Gap 19 again: `struct Lock` is E0413 ("a core type and can't be reopened"). Rust's `Lock` is `LockFile`, its `Entry` `LockEntry`.
48. An `embed` pattern can't reach outside the drop's folder (E0220), so the port can't embed `../../std` as core.rs's `include_str!("../../../std/...")` does: it keeps a byte copy of exactly the embedded files (the standard library's sources and `runtime/rain_rt.c`) in `selfhost/driver/embedded/`, made by `selfhost/driver/sync_embedded.py`; `test/core_test.rn` fails while a copy is out of date or core.rn's file lists differ from core.rs's. (A symlink doesn't help: embed refuses files outside the folder once symlinks are followed.) `rain --version`'s commit and date come the same way: crates/driver/build.rs writes them to `embedded/version.txt` (not committed, since a commit can't name itself) when it builds the Rust compiler, and the port embeds that file, so a port built after `cargo build` says what the Rust compiler from the same tree says, and P1, P2 and P3 embed the same bytes. A port built after a commit but before the next `cargo build` names the older commit; Rain has no build-time hook that could ask git itself.

49. `next` can't end a `par_map` block early: E0418 "`next` outside a loop or block", though it's inside a block. native.rn's chunk block calls a helper per branch instead.
50. A `mut` argument can't be passed by name: `Export.c_type(p, t, param: true, structs: mut structs)` is E0107 "parentheses required in the call to `mut`". Put the `mut` parameter before the named ones and pass it positionally.
51. Gap 29 again, the other way: a tuple literal holding a nilable local narrowed to non-nil (`return if what.nil?`, or `if inside.nil? && !what.nil?`) is E0505 "can't tell what `B` is in this call to `new`": `{span, what}` needs `{span, what.clone}`.
52. A program can't ask whether a stream is a terminal (no `isatty`): `native::announce_std`'s "compiling the standard library first" line, which Rust prints only when stderr is a terminal, isn't printed by the port.
53. A `Hash` whose values are `Bool` can't be read with `if v = h[k]?`: the value is a `Bool?`, which is E0414 "a Bool? can't be a condition" (and returning it is E0403 "found Bool?"). check_cache.rn's `ok` reads `return state[k] if state.has_key?(k)`.
54. Gap 20 reaches locals: `def = prog.def_spans[i]` is E0101 "expected a method name, found `=`" and `forall = [] of JsonValue` is E0101 "expected an expression, found `forall`". Rust's locals `def` and `forall` are `dsp` and `foralls`.
55. Gap 20 again: `lib` can't be a parameter name (`def build(..., lib : Bool)` is E0101 "expected a parameter name, found `lib`"); main.rs's `lib` is `want_lib`.
56. Gap 31 again, on a plain data enum: inside `case e in Comment(line)`, `e.message` is E0405 "FmtError::Comment has no method `message`"; main_fmt.rn takes the message before the `case`.
57. `String#<<` takes only a `String`: `out << c` with a `Char` is E0403 ("expected String for argument `other` of `<<`, found Char"); write `out << c.to_s`.
58. Gap 55 again: a local named `lib` (`lib : LoadedDrop? = nil`) is E0101 "expected the lib's name, found `:`" (testing.rn's `found_lib`).
59. A variadic C function can't be called: with `fun db_config = sqlite3_db_config(db : Void*, op : Int32, ...) : Int32`, the call `LibSqlite.db_config(h, 1010_i32, 1_i32, Pointer(Int32).null)` is E0904 "variadic C calls arrive with the wider C interop in M8" (a stale milestone message too). Declaring it without `...` would pass the extra arguments in registers where arm64 macOS passes variadic ones on the stack, so selfhost/sqlite leaves `sqlite3_db_config` out: the index's readers can't turn on SQLite's defensive mode (index.rn's header says what they do instead).
60. A pointer can't be cast to another pointer type: `pointerof(off).as(Void*)` (an `Int32*` to a `Void*`, to pass to `sqlite3_file_control`'s `void*`) is refused with "Rain doesn't have this yet". Declaring the C parameter with the exact pointer type (`arg : Int32*`) works around it.
61. `File::Info` has no block count (Rust's `MetadataExt::blocks`, `st_blocks`), so a program can't tell a file's size on disk: `rain cache` sizes entries by their blocks, as Rust does. cache_trim.rn calls `lstat` through a C import into a buffer of `Int64`s and reads `st_blocks` at macOS's or Linux's offset (`Native.macos?`, gap 42).
62. `rain cache`'s ages and sizes print with one decimal (Rust's `{:.1}`), and Rain has no fixed-precision float formatting (`Float64#to_s` takes no precision): cache_cmd.rn's `CacheCmd.fixed` divides integers and rounds half to even as Rust's formatter does.
63. `Channel` has no `try_receive`, no receive with a timeout and no `select`: Rust's `mpsc::try_recv` and `recv_timeout` (rain dev's event loop drains what came while it settled) have no direct port. dev_events.rn's `DevMailbox` is a queue behind a `Lock` with a doorbell channel its one reader waits on; the program's answers wait without Rust's 30-second limit.
64. Slicing an array with a range is refused with a message that doesn't say so: `String.from_bytes(buf[at...i])` is E0505 "can't tell what `T` is in this call to `new`". `String.from_bytes(buf, at, count)` and loops stand in.
65. There's no bit-preserving integer conversion (Rust's `as` between `u64` and `i64`, `u64` to `u32`): `UInt64#to_i64` panics past `Int64::MAX`. native_inspect.rn's `signed` and `unsigned` convert by subtracting 2^63, and `word_u` builds a `UInt64` with `wrapping_mul` and `wrapping_add`.
66. A detached fiber's block whose last expression is an `if` without `else` reports E0707 "this detached fiber can fail with {error}, and nothing would see it" along with E0419; the E0707 is a consequence, and `{error}` names no type. Ending the block with `nil` fixes both.
67. Gap 44 again: dev_api.rs refuses a `.rain` folder that isn't this user's (`uid` of `symlink_metadata`); the port can't ask a file's owner, so it checks only that `.rain` is a folder, not a symlink, that others can't write to.
68. Gap 45 again: Rust's process-wide counters (`socket_path`'s `N`, `announce_std`'s `ANNOUNCED`) are fields of `DevRunning` and `DevLoop`.
69. `is_a?` can't name a tuple type: `r.is_a?({Int64, String})` on a `QueryError | {Int64, String}` reads `{Int64, String}` as a tuple literal (E0505 "can't tell what `A` and `B` is", E0417 "`Int64` is a type, not a value"); test the other member (`r.is_a?(QueryError)`) and use the `else`.
70. **Fixed 2026-11-22 (Q12):** Gap 20 again: a field can't be named `require` (`property require : String` is E0101 "expected a field name"); context.rn's `Section#require` is `req`.
71. **Fixed 2026-11-22 in std (`gets` and an `Io` on fd 0 wait through the poller when `Os.fd_ready` finds nothing; mcp.rn's own reader is unchanged):** Standard input can't be read without stopping every other fiber: `STDIN.gets` (`Os.read_line`) blocks the thread, `Process::Pipe.from_descriptor(0)`'s `read_bytes` reads before it waits (a blocking read, since fd 0 isn't non-blocking), and making it non-blocking needs `fcntl`, which is variadic (gap 59). mcp.rn waits with `Net.wait_readable(0)`, then reads what's there with `Os.pipe_read(0, n)`, which doesn't block once fd 0 is readable.
72. **Fixed 2026-11-23 in std (`STDOUT.flush`, needing no capability; mcp.rn prints and flushes each message):** Standard output can't be flushed: `print` and `puts` are buffered until the scheduler has nothing to run, so a message written while other fibers work shows late. mcp.rn writes each message with `Os.fd_write(1, ...)`.
73. `Process` can't be asked whether a child ended without waiting (Rust's `try_wait`), and `Process.start` can't put a child in a process group of its own (only `detach`, a new session, which is one). mcp.rn asks `Os.process_wait(pid, false)` and starts children with `detach: true`.
74. **Corrected 2026-11-22:** a panic can be caught as a value with `p.call_catching(args)` (SPEC §7), as Rust's `catch_unwind` does. `rain mcp` now runs each tool call that way and answers "rain mcp failed while running this tool". `rain context`'s retry after a checker panic still has no port: a proc's captures move into it and are only read there, so the checker's input (the drops' trees, which `Analyze.hir_input!` moves out of the project and `give_back!` returns) can't be handed back after the call without cloning every tree (`Hir::Input` isn't `Clone` today); a checker panic still ends `rain context`.
75. An argument before a `mut` one can't be named: `f(changed: true, mut out)` is E0416 or E0101, so a bare `true` there keeps L0002's warning, and the fix `rain fix` offers doesn't parse. clones.rn names the values as constants (`Clones::CHANGED`).
76. A name bound in one `elsif` condition and assigned in another branch is E0307; the port binds it before the `if`.
77. After `x != Enum::A` the enum's own methods can't be called on `x` (E0503): it's narrowed to the other members.

## Compiler bugs the port found

1. `UInt64 * UInt64` with operands the range analysis bounds by the type (any `UInt64` parameters) panics the debug Rust compiler: `attempt to multiply with overflow` at crates/mir/src/proven.rs:776 (`arith` multiplies the bounds as `i128`, and 2^64 · 2^64 doesn't fit). `def f(a : UInt64, b : UInt64) : UInt64 = a * b` is enough. sizes.rn multiplies with `&*` after its own overflow check, and body_lit.rn's `parse_int` with `&*` on its 32-bit limbs (`rain build selfhost/driver` hit it there too: `UInt64` locals multiplied in a loop, not only parameters).

2. **Fixed 2026-11-21 (Rust a0cb12c, branch `fix-case-lent-binding`; the port follows in `patterns.rn`'s `tag_test!`):** A `case` on the binding of `if k = c` (`c` a nilable enum parameter) whose arms each `return` reports E0306 "`k` is lent from `c`, so it can't be kept" at its second arm, though nothing is kept: with `enum K; I(v : Int64); F(v : Float64); S(v : String); end`, `def f(c : K?) : Bool; if k = c; case k; in K::I(_) then return true; in K::F(_) then return true; else; end; end; false; end` fails at the `K::F` arm under `rain dump mir` (rechecked 2026-11-21: with only two variants the `else` is E0502 instead, and without it the code checks) (with the arms swapped, at `K::I`); the same `case` on a `K` parameter checks, and so does one arm. fold.rn's `scalar` passes `k` to a helper taking a `K`. The checker's later arms converted `k` to the remaining variants' union, which moved it; they now read the enum in place. fold.rn's workaround still works and can stay.

3. **`rain merge` panics on overlapping edits** (crates/driver/src/merge.rs:847, `merge3`'s `&b[at..x.s]`): ours moves a definition to the end of the file past blank lines and theirs deletes it, with blank lines at the base's end. `printf 'def a\nend\n\ndef p\nend\n\n\nputs 1\n\n\n\n\n\n' > b.rn; printf 'def a\nend\n\n\n\nputs 1\n\n\n\n\n\n\n\ndef p\nend' > o.rn; printf 'def a\nend\n\n\nputs 1\n\n\n\n\n\n' > t.rn; rain merge b.rn o.rn t.rn -o -` exits 101, "slice index starts at 13 but ends at 3": two edits overlap after the conflict checks. **Fixed 2026-11-22, Rust first**: one side's blank-line deletion joined with the other's had grown over an insertion of its own side, which the conflict loop only checks against the other side. Edits that still overlap after sorting are now a conflict, which the line merge handles, in `merge.rs` and `merge.rn`, with a test in each (`a_joined_deletion_over_an_insertion_is_a_conflict`).

## Idioms found porting the check cache and interface files (stage 5b)

- Rust's `BodyCache` trait objects (`CheckCache`, `Fingerprint`, `SkipBodies`) can't be handed to the hir drop to call back: `Check.begin` stops once signatures are resolved, the driver works out what its cache would answer (`CheckCache#start!`) and gives the checker a `Hir::BodyCache` of plain data (reusable keys with their text hashes, today's hashes, the saved bodies a build loads, what lowering needed), then `Check.bodies` or `Check.partial` checks the bodies. `InputDrop::stripped` is `BodyCache#stripped`, by input drop.
- Lowering takes the checked program, so `rain check` and builds use `Mir::Lower.lower_for_check_keep` / `lower_keep`, which give it back (the cache and interface files read it afterwards).
- serde_json values (interface files' JSON, the check cache's records, unit records) are `JsonValue`s printed with sorted keys (`to_s`, `pretty` for `to_string_pretty`); reading uses std `json`.
- Rust's `&[&Drop]` (the project's drops then the core library) is a `DropGraph` of names, requires and interface hashes.

## Checking

- `rain check DROP`, `rain test` in the drop, `rain fmt` on the files.
- Compare against the Rust compiler early and often, on every file under `tests/`, `std/` and `selfhost/`.
- Run the programs through it: build it (`rain build selfhost/driver -o PORT`), then `RAIN_CHECK_STD=1 RAIN_CACHE_DIR=SCRATCH target/debug/compiletest tests --rain PORT --filter run-pass` (and `compile-fail`). `RAIN_CHECK_STD` runs the ownership check over the standard library too: without it a library file the port reads wrong compiles into code that damages memory.
- When a change to `crates/` changes the language or the library, port it in the same change or say that it isn't: `the_port_compiles_programs` (`crates/driver/tests/selfhost.rs`) fails once a program it runs needs the change.
