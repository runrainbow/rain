# Interface files

A program that requires a drop (a dependency, a standard drop, the core library) doesn't need that drop's source once the drop has been checked: what the program's own check needs is the drop's declarations, and the checked bodies of the code it compiles itself. Each drop read from source whose check was clean gets an *interface file* holding both; the next program that requires it reads that instead of parsing the drop.

`rain check`, `rain build`, `rain run`, `rain test` and `rain dev` use them. `RAIN_INTERFACES=0` turns them off (every drop is read from source and no file is written), for comparing with full builds. `crates/driver/tests/interfaces.rs` checks that a check and a build with interface files report what one from source reports and build the same binary, byte for byte, after each kind of edit.

## The files

One pair per drop and compiler build, in the cache (docs/cache.md): `$RAIN_CACHE_DIR/interfaces/ID/NAME-KEY.json` and `NAME-KEY.bin`, where ID is the compiler build and KEY hashes the drop's name and where it is (its folder's canonical path, or `std` for a drop built into the compiler). So each drop has one pair, replaced when the drop changes; two folders with drops of one name have one each.

### The JSON half

What people, agents and tools read (`rain interface` prints it as text). The loader doesn't need it.

```json
{"format": 2, "compiler": "...", "drop": "geo", "namespace": "Geo", "version": null, "std": false,
 "source_hash": "...", "interface_hash": "...", "decl_hash": "...", "body_hash": "...",
 "checksums": {"files": "...", "dependencies": "...", "types": "...", "functions": "...", "constants": "..."},
 "files": [{"path": "src/geo.rn", "text_hash": "..."}],
 "dependencies": [{"name": "core", "interface_hash": "..."}],
 "types": [{"name", "kind", "params", "copy", "finalize", "parent", "includes", "variants",
            "fields": [{"name", "type", "accessor", "default"}], "new": {"private", "params"}, "doc"}],
 "functions": [{"name", "owner", "kind", "params": [{"name", "type", "mode", "default"}],
                "block": {"params", "muts", "returns"}, "returns", "forall": [{"name", "constraints"}],
                "symbol", "capabilities", "doc"}],
 "constants": [{"name", "type", "symbol", "doc"}]}
```

- `types`, `functions` and `constants` are the public ones: private and drop-private declarations (SPEC §3) are left out, and so are `private(drop)` accessors (the field stays, with `accessor` null). `functions` include generated getters, setters and `new` (as `kind`); `capabilities` are what each uses, counting standard library code it calls, as `rain check`'s cache works them out. Defaults are their source text.
- A `block`'s `muts` says for each of its `params` whether the method lends it `mut` (SPEC §8).
- `constants` have their type as checked, so a constant whose source doesn't write its type (`NAME = "geo"`) has the type its value gave it.
- `doc` is the doc comment, `#` and one space taken off each line.
- `version` is null: `rain.yml` has no version field. `dependencies` lists every drop the drop depends on, transitively, with the interface hash it was checked against.
- `checksums` hash each section as written (compact JSON); `rain interface` says when one doesn't match.

### The binary half

What a program loads (`rain_hir::interface_file`): eight bytes `RAINIFC` and the format version (2 since 2026-11-07, when the declarations' hash joined the header), the header (length, checksum, postcard), then three sections, each length, checksum and postcard bytes:

- **Header:** the compiler build, drop name, namespace, whether it's built in; the source, interface, declarations' and body hashes; its `rain.yml`'s hash; each file's path in the drop and text hash, entry first, in the order loading reaches them; every drop it depends on with the interface hash it was checked against; the fingerprint its records were made under; and a hash of the types its bodies inferred.
- **Trees:** each file's declarations, as `rain_hir::strip_file` keeps them (below), with spans as offsets in their file.
- **Records:** each function's record, as `rain check`'s cache keeps it (docs/check-cache.md): text hash, the generic and yielding code it depends on (`deps`, `insts`), capabilities and first uses.
- **Bodies:** every function's checked body (`rain_hir::NameIndex::encode`), not only public generic and yielding ones (below), with spans relative to its definition, a table of the names of the types, functions, constants and generic parameters it refers to, and a table of the interned types it uses.

### What a tree keeps

Every declaration, in order: types, fields with their defaults, methods, constants with their values, aliases, `lib` blocks, `require`s, `include`s, `delegate`s, enum members, `test` blocks. A function's body is left out when nothing that collects or checks other code needs it (`rain_hir::strippable`): its return type is written or it's public (so `Nil`), its block type doesn't come from its first `yield`, it reads no template or embedded file and none of `__FILE__`, `__DIR__`, `__LINE__`, and it isn't a one-line `def` (whose line is its signature). What collecting still reads in a body left out stays as markers: each regex literal (a hidden constant, numbered in order) and a `yield` if it yields. Statements outside definitions are reduced to their regex literals; comments go.

So collecting a drop from its trees gives every type, function and constant the same id as collecting its source: the rest of the check, lowering and code generation run as they would from source.

## Hashes

- **Source hash:** each file's path in the drop and text, and its `rain.yml`.
- **Interface hash:** everything a dependent's type check or ownership check can depend on: the drop's name, namespace and `rain.yml`, and for each file its path in the drop, its requires, what its `embed`s matched, and its tree without positions (`span_codec::hashing`), less what no other drop can reach (`rain_hir::public_view`, below). Moving code down a file, editing a comment or a doc comment, editing a body left out, or editing a private declaration nothing public names doesn't change it; editing a public signature, a field, a type's `finalize` or anything a kept public body says does. Dependents' interface files and records are checked against it.
- **Declarations' hash** (`decl_hash`): the same with every declaration, private ones and `test` blocks included: what the drop's own records are keyed by, since its own code calls its private declarations.
- **Body hash:** each function's key and text hash.
- **Fingerprint** (a drop's check records): its declarations' hash and the interface hashes of every drop it depends on, transitively, the core library included.

### What other drops can reach

Other drops can't name a private declaration (a type-private method, or a drop-private one: SPEC §3), but code they compile can reach one: a generic body (monomorphized in the caller's build), a yielding body (inlined there), an interface's methods (compiled for each type that includes it), a parameter's or field's default (copied into each call), a field's type (the layout). So `rain_hir::public_view` keeps a private declaration when its name is written anywhere such code or a public declaration could reach it from, and leaves the rest out:

- names are collected from every public declaration's signature, annotations, fields, constants, aliases, `include`s and `delegate`s, and from the whole text of a public method whose body is compiled elsewhere (generic, yielding, in a generic type or a module); a one-line body is hashed as text, but what it calls isn't reached through it, since it's compiled in its own drop;
- plus the names the compiler calls on its own: `to_s` (interpolation), `inspect`, `clone`, `hash`, `==`, `!=`, `===`, `<=>`, `=~`, `size`, `[]`, `[]?`, `[]=`, `each`, `finalize`, `to_json`, `to_yaml`, `call`, `new`;
- a private declaration whose name is among them is kept, and what it names counts in turn; a private module's or type's members are judged the same way once it's kept;
- a private instance method of a module is always kept (it's included into other drops' types);
- `test` blocks are left out.

Names are matched as words, without resolving them: a public `size` anywhere keeps every private `size`. That only keeps more than needed. `crates/hir/src/public.rs` has the unit tests; `crates/driver/tests/interfaces.rs` (`private_edits_reach_only_their_drop`) edits each kind of private declaration in a dependency and checks that its dependents aren't checked again, that their builds match full builds byte for byte, and that a helper a generic or yielding body names changes the interface hash.

Doc comments aren't in the interface hash: a doc edit re-checks nothing.

## Up to date

A drop is read from its interface file when all of these hold; otherwise it's read from source, as before:

- the file is this format and was written by this compiler build, for this drop's name, and its header and sections match their checksums;
- its `rain.yml` is the same text (or neither has one);
- loading reaches the same files in the same order, each with the text it was written from (no file is parsed to find out: a file's requires are in its tree);
- every drop it depends on, transitively, has the interface hash it was checked against (checked once every drop is loaded; a drop that fails this is parsed then).

The drop being checked and its `test/` folder are always read from source and never get a file; so is anything with `RAIN_INTERFACES=0`.

## What invalidates what

| Edit in drop D | D | Drops that require D (transitively) | Other drops |
| --- | --- | --- | --- |
| A body left out of its tree | read from source; its own check cache (its interface file's records) re-checks the edited function; a new file is written | read from their interface files, nothing re-checked (unless they inline the edited code: below) | untouched |
| A doc comment, a comment, code moved | read from source, nothing re-checked | untouched | untouched |
| A declaration (signature, field, constant, `finalize`, a kept body) | read from source, re-checked | read from source (the interface hash they were checked against changed), re-checked | untouched |
| A private declaration nothing public names (its signature too) | read from source, re-checked (its declarations' hash changed) | read from their interface files; only functions that inline or instantiate D's generic or yielding code are checked again (D's records, keyed by all its declarations, went) | untouched |
| A generic or yielding body | as a body | read from their interface files; functions whose records name the edited code (`deps`, `insts`) lose their reused ownership results and are lowered and checked again where it's inlined or compiled | untouched |

Within a drop, `rain check`'s cache works as before (docs/check-cache.md), with records grouped by drop: each group is used only under its drop's fingerprint, so an edit in one drop never throws away another drop's records. A dependency's records live in its interface file; the project's file (`check/ID/HASH.json`) keeps the drop being checked's and those of drops without an interface file.

The ownership cache keeps its guarantees: a function of a drop read from its interface file reuses its ownership result only when its record's `deps` and `insts` (the generic and yielding code it inlines or compiles, in any drop) are unchanged, by text hash; otherwise its body is loaded, lowered and checked in the program, so an error that inlined code brings in is reported where a full build reports it.

## Loading bodies

A body saved by one program loads into another that numbers types, functions, constants and generic parameters differently (another project requiring the same drop, its drops in another order): loading looks each name up in today's program (`drop|Type`, `drop|Type#method/arity`, `drop|CONST`, a parameter by what declares it) and interns the table's types again. A union whose members come out in another order has the member positions the body uses (`case ... in`, a scope's failing members) renumbered. A name two things share can't be saved, so a function referring to one has no saved body and its drop no interface file.

In `rain check`, a body left out of a tree is loaded only when checked code needs it (generic and yielding callees, generic code a record says lowering compiled) or its record no longer holds; builds load them all, since they lower every function. A body that doesn't load (a damaged section, a name today's program lacks) makes the whole check start again with every drop read from source.

## When files are written

After a check or build: for each drop read from source that another drop requires, whose check reported nothing pointing into it (not even a warning), and each of whose functions has a record and a saved body (from this check, its old interface file or the project's saved bodies). Written atomically (`cache::write_atomic`), the binary half first.

## `rain interface`

```
rain interface [DROP|FILE] [--format=json] [--path PROJECT]
```

With a drop's name (a dependency of the current project, a standard drop, `core`), prints its interface file as text: hashes and whether the sections' checksums match, its files, what it was checked against, then each type, function and constant as a signature with its doc's first line and the capabilities it uses. `--format=json` prints the JSON file itself. A path to a `.json` or `.bin` file prints that file. Without a drop, lists the project's drops and whether each has an up-to-date interface file. Example (trimmed):

```
$ rain interface geo
drop geo (Geo)
format 2 compiler 0.1.33 39053272 1762217766
source hash    5c0f…
interface hash 9a41…
decl hash      c3d8…
body hash      77e0…
checksums ok

files:
  src/geo.rn 1b6e…
  src/pair.rn 0c2d…

checked against:
  core 4f90…

types:
  # A point on the grid.
  struct Point  [copied]
    getter x : Int64
    getter y : Int64
    new(own x : Int64, own y : Int64)
  # Two values of one type.
  struct Pair(T)
    getter a : T
    getter b : T
    new(own a : T, own b : T)

functions:
  # The sum of its coordinates.
  def Point#sum : Int64
  # Each coordinate, x first.
  def Point#each_coord(& : Int64 -> Nil) : Nil
  # How many items there are.
  def total(items : Array(T)) : Int64 forall T
  # How long the value of `HOME` is.
  def home_size : Int64  [uses env]

constants:
  SCALE : Int64
  # The drop's name.
  NAME : String
```

## Safety

Interface files are local today, but prebuilt drops served from elsewhere may use the same format, so reading treats them as untrusted input:

- Version, compiler build, drop name and every checksum are checked before anything is decoded, and any mismatch reads the drop from source. Checksums catch damage (a flipped bit, a file cut short), not a file crafted to pass them.
- Decoding never panics: lengths past the end fail, trees nest at most `span_codec::MAX_DEPTH` levels (each `Expr`, `Type` and `Pattern` counts one), spans must lie inside their file at character boundaries (or inside their definition), a body's ids must name today's types, functions, constants, parameters, locals, fields and union members.
- `fuzz/fuzz_targets/interface.rs` feeds arbitrary bytes to the reader and the tree and body decoders (`cd fuzz && cargo +nightly fuzz run interface -- -max_total_time=120`).
- What a crafted file can still do: declare different signatures than the source (they're what the program checks against), or carry a body that doesn't match them (checked code is trusted: it isn't checked again). Today the source is always there and its text must hash to what the file lists; a drop served without source would need its file signed, or its bodies checked again.

