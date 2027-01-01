//! The registry of stable diagnostic codes.
//!
//! Every code has an explanation in `explain/<CODE>.md`, shown by
//! `rain explain <CODE>`. Codes are never reused or renumbered; a retired code
//! keeps its entry. Ranges are listed in `docs/diagnostics.md`.

use crate::diagnostic::Severity;

/// A stable diagnostic code with its title and explanation.
#[derive(Debug, PartialEq, Eq)]
pub struct Code {
    /// The code, e.g. `E0801`.
    pub id: &'static str,
    /// One-line summary, used by `rain explain` with no arguments.
    pub title: &'static str,
    /// Severity of every diagnostic with this code.
    pub severity: Severity,
    /// Markdown explanation with wrong and fixed examples.
    pub explanation: &'static str,
}

macro_rules! codes {
    ($( $(#[$meta:meta])* $name:ident: $severity:ident, $title:literal; )*) => {
        $(
            $(#[$meta])*
            pub static $name: Code = Code {
                id: stringify!($name),
                title: $title,
                severity: Severity::$severity,
                explanation: include_str!(concat!("../explain/", stringify!($name), ".md")),
            };
        )*

        /// Every registered code, in order.
        pub static ALL: &[&Code] = &[$(&$name),*];
    };
}

codes! {
    /// A file named on the command line or by the project can't be read.
    E0001: Error, "file can't be read";
    /// A feature the input uses isn't implemented yet.
    E0002: Error, "not implemented yet";
    /// `rain fmt` couldn't format a file without risking its meaning.
    E0003: Error, "can't format";

    /// The parser found a token it didn't expect.
    E0101: Error, "syntax error";
    /// A string, char, heredoc or interpolation is never closed.
    E0102: Error, "unterminated literal";
    /// A number literal is malformed or has an unknown suffix.
    E0103: Error, "invalid number literal";
    /// A string or char uses an unknown escape.
    E0104: Error, "invalid escape";
    /// A character that can't appear in Rain source outside strings.
    E0105: Error, "unexpected character";
    /// A `def`, block or bracket is never closed.
    E0106: Error, "unclosed block";
    /// A call that needs parentheses was written without them.
    E0107: Error, "parentheses required";
    /// Syntax of other languages that Rain doesn't have.
    E0108: Error, "not in Rain";
    /// A text-direction control character (U+202A..U+202E, U+2066..U+2069)
    /// appears anywhere in the source, comments and strings included.
    E0109: Error, "text-direction control character";

    /// A method, variable, parameter or field name isn't snake_case.
    E0201: Error, "name isn't snake_case";
    /// A type name isn't CamelCase.
    E0202: Error, "type name isn't CamelCase";
    /// A constant isn't SCREAMING_CASE.
    E0203: Error, "constant isn't SCREAMING_CASE";
    /// A `require "./..."` names a file that doesn't exist or is outside `src/`.
    E0210: Error, "required file not found";
    /// A `require` names a drop that isn't a dependency.
    E0211: Error, "unknown drop";
    /// A file other than the entry file contains statements.
    E0212: Error, "statement outside the entry file";
    /// Two dependencies would have the same namespace.
    E0213: Error, "namespace collision";
    /// A drop's entry file is missing, or there are two.
    E0214: Error, "missing entry file";
    /// A `require` appears after other code or inside a declaration.
    E0215: Error, "require out of place";
    /// A name is defined in a file this file doesn't require directly.
    E0216: Error, "name from a file that isn't required";
    /// A `template("...")` names a file that doesn't exist.
    E0217: Error, "template file not found";
    /// A `template` call isn't given a plain string, names a file outside
    /// the drop's folder, or the template has a tag that isn't closed.
    E0218: Error, "bad template";
    /// An `embed` or `embed_text` pattern matches no file.
    E0219: Error, "nothing to embed";
    /// An `embed` or `embed_text` call isn't given a plain string, reaches
    /// outside the drop, or `embed_text` names several files or one that
    /// isn't UTF-8.
    E0220: Error, "bad embed";
    /// A template's `<%= x %>` inside `<script>`, in an `on*` attribute or
    /// at the start of a URL, where HTML escaping doesn't protect it.
    E0221: Error, "template output HTML escaping doesn't protect";

    /// A value is used after it was moved away.
    E0301: Error, "use of moved value";
    /// A variable is used before it's assigned on every path.
    E0302: Error, "use before assignment";
    /// A value is moved out of something only borrowed.
    E0303: Error, "move out of a borrow";
    /// A borrowed value is returned.
    E0304: Error, "returning a borrow";
    /// A borrowed value is stored in a field or new value.
    E0305: Error, "storing a borrow";
    /// A value lent by a getter is kept.
    E0306: Error, "keeping a lent value";
    /// Something borrowed read-only is changed.
    E0307: Error, "change through a read-only borrow";
    /// A value lent for writing is also used elsewhere in the same call.
    E0308: Error, "conflicting borrows";
    /// `mut` is missing at a call site, extra, or applied to a non-place.
    E0309: Error, "mut at the call site";
    /// `finalize` is declared wrongly or called directly.
    E0310: Error, "finalize misuse";
    /// A field is moved out of a value whose type has `finalize`.
    E0311: Error, "move out of a finalized type";
    /// A constant's type has `finalize` (itself or through a field).
    E0312: Error, "constant with finalize";
    /// A place is changed while something lent from it is still used: an
    /// array's element, or the value an interface value points at.
    E0313: Error, "changed while lent";
    /// An operation that copies an element needs a copy type: `resize!`
    /// on an array whose elements own memory.
    E0314: Error, "needs a copy type";
    /// `Array#wipe!` on an array whose elements aren't numbers, `Bool` or
    /// `Char`: zeroing their bytes would break or leak what they own.
    E0315: Error, "wipe needs plain elements";

    /// A name doesn't refer to any local, method, function or constant.
    E0401: Error, "unknown name";
    /// A type name doesn't refer to any type.
    E0402: Error, "unknown type";
    /// A value has a different type than expected.
    E0403: Error, "type mismatch";
    /// A call passes the wrong number of arguments.
    E0404: Error, "wrong number of arguments";
    /// A type has no method or field with this name.
    E0405: Error, "unknown method";
    /// A parameter or public method is missing its type.
    E0406: Error, "missing type annotation";
    /// Two methods with the same name accept the same number of arguments.
    E0407: Error, "overload by type";
    /// Two numeric types are mixed without an explicit conversion.
    E0408: Error, "implicit numeric conversion";
    /// A number literal doesn't fit its type.
    E0409: Error, "literal out of range";
    /// The same name is defined twice.
    E0410: Error, "duplicate definition";
    /// A `new` call passes a field it may not, or misses one it must.
    E0411: Error, "invalid constructor argument";
    /// A private method, function or `new` is used from outside.
    E0412: Error, "private";
    /// A type from another drop (or the core library) is reopened.
    E0413: Error, "reopening another drop's type";
    /// A condition isn't `Bool`.
    E0414: Error, "condition isn't Bool";
    /// A field is used outside its type, or outside an instance method.
    E0415: Error, "field access outside its type";
    /// A named argument doesn't match a parameter, or is given twice.
    E0416: Error, "unknown argument name";
    /// Something is used as a value, called, or assigned when it can't be.
    E0417: Error, "not a value";
    /// `break`, `next` or a declaration where it can't appear.
    E0418: Error, "misplaced statement";
    /// An `if` without `else` is used as a value.
    E0419: Error, "missing else";
    /// A `property` or `fuzz` block's input has a type that can't be generated.
    E0420: Error, "no generator for this type";
    /// A `property` block's value isn't a `Bool` (or `Nil`, when it only asserts).
    E0421: Error, "property doesn't end in a Bool";
    /// A struct or enum holds itself inline, so its size would be infinite.
    E0422: Error, "type holds itself";
    /// A generic type or function needs instances with ever bigger types.
    E0423: Error, "generic code instantiated without end";

    /// A `case ... in` doesn't cover every possible value and has no `else`.
    E0501: Error, "non-exhaustive case";
    /// A pattern or type test can never match, or always matches.
    E0502: Error, "useless type test";
    /// A method is called on a union value before narrowing it.
    E0503: Error, "method on a union";
    /// A generic type is used with the wrong number of type arguments, or
    /// a non-generic type with some.
    E0504: Error, "wrong type arguments";
    /// A generic function's type parameter can't be worked out from the
    /// call's arguments.
    E0505: Error, "can't infer type argument";
    /// A type argument doesn't include an interface its parameter requires.
    E0506: Error, "constraint not satisfied";
    /// A type includes an interface but lacks one of its methods, or has it
    /// with a different signature.
    E0507: Error, "interface method missing";
    /// A `case ... in` pattern that can't be matched as written: binding
    /// names in an arm with alternatives, destructuring a union of several
    /// types, or more fields than the type has.
    E0508: Error, "invalid pattern";
    /// An interface used as a value type whose methods a call through an
    /// arbitrary value of it couldn't make, or an `own self` method called
    /// through an interface value.
    E0509: Error, "not usable through an interface value";
    /// A call whose value can be an `Error` is a statement on its own, so
    /// the error would be dropped without a trace.
    E0510: Error, "error result discarded";
    /// A `case` arm's guard may change the value the `case` matches.
    E0511: Error, "case guard changes its subject";
    /// A type where an integer type argument goes, an integer where a type
    /// goes, or an integer parameter with constraints (SPEC §5).
    E0512: Error, "integer and type arguments mixed up";
    /// An integer type argument that isn't a literal or an integer
    /// parameter, or is out of range (SPEC §5).
    E0513: Error, "unsupported integer type argument";
    /// Two types that differ only in an integer argument: a
    /// `StaticArray` of another size (SPEC §5).
    E0514: Error, "sizes differ";
    /// A literal index out of range of a `StaticArray` (SPEC §4).
    E0515: Error, "index out of range";
    /// A value type over 2 GiB: a `StaticArray` (nested ones too), or a
    /// struct, tuple or union holding one, whether it would be a local, a
    /// field or an `Array`'s element.
    E0516: Error, "value type too big";
    /// A contract clause may change a value: a `!` method, a setter, a
    /// `mut` argument or an assignment of something it reads (SPEC §3,
    /// "Contracts").
    E0517: Error, "contract clause changes a value";
    /// `old(value)` outside an `ensures` clause, inside another `old`,
    /// reading `result`, or of a value that isn't a copy type without an
    /// explicit `.clone`.
    E0518: Error, "`old` misused";
    /// An override (or implementation) adds `expects` clauses to a method
    /// whose callers may already pass anything: they could never fail.
    E0519: Error, "override adds `expects`";
    /// A contract clause where it can't go: on a method that takes a
    /// block, or an `invariant` in a module, enum or interface.
    E0520: Error, "contract clause not allowed here";

    /// A method whose name ends in `?` doesn't return `Bool`.
    E0601: Error, "predicate doesn't return Bool";
    /// An abstract class was created directly.
    E0602: Error, "abstract class created";
    /// A class inherits from something it can't: a concrete class, a
    /// struct, a class of another drop, or itself.
    E0603: Error, "invalid parent class";
    /// A missing or misplaced `override`, or an override whose signature
    /// differs from the parent's.
    E0605: Error, "override mismatch";
    /// `super` outside a subclass method that its parent defines with a body.
    E0606: Error, "nothing for super to call";
    /// `@[Derive(Clone)]` on a type with `finalize`: both copies would
    /// finalize what the derived `clone` copied.
    E0607: Error, "derived clone of a type with finalize";

    /// A value allocated in an arena would outlive it.
    E0701: Error, "value escapes its arena";
    /// A variable a spawned block reads changes while its scope runs.
    E0702: Error, "variable changed while a fiber reads it";
    /// A scope's handle used for something other than `spawn` in its block.
    E0703: Error, "scope handle used outside spawn";
    /// `return`, `break`, `next` or `try` would leave a scope's block.
    E0704: Error, "leaving a scope block early";
    /// A value that can't move to another thread (it isn't `Send`) is moved
    /// into a fiber, a proc or an interface value.
    E0705: Error, "value isn't Send";
    /// A value that fibers can't read from several threads at once (it
    /// isn't `Sync`) is lent to a fiber.
    E0706: Error, "value isn't Sync";
    /// A detached fiber's value can be an error, which nothing would see.
    E0707: Error, "detached fiber can fail";

    /// `rain.yml` isn't valid YAML, or uses YAML Rain doesn't accept.
    E0801: Error, "rain.yml isn't valid YAML";
    /// A `rain.yml` field is unknown, missing, or has the wrong shape.
    E0802: Error, "invalid rain.yml field";
    /// A drop name isn't `snake_case`.
    E0803: Error, "invalid drop name";
    /// The `edition` isn't one this compiler knows.
    E0804: Error, "unknown edition";
    /// A capability is unknown or listed twice.
    E0805: Error, "invalid capability";
    /// A dependency doesn't say where it comes from, or says it twice.
    E0806: Error, "invalid dependency source";
    /// A git dependency couldn't be fetched or checked out, or `rain.lock`
    /// couldn't be written.
    E0807: Error, "git dependency unavailable";
    /// A git dependency's files don't match the hash in `rain.lock`, or the
    /// lockfile can't be read.
    E0808: Error, "rain.lock mismatch";
    /// A dependency's `rain.yml` names a different drop than the name it's
    /// listed under, or two different folders are drops of the same name.
    E0809: Error, "dependency name mismatch";
    /// Drops require each other in a cycle through their `rain.yml`
    /// dependencies.
    E0810: Error, "drops require each other";

    /// A drop's code uses a capability its `rain.yml` doesn't list, a
    /// dependency needs one it isn't granted, or a drop grants one it
    /// doesn't have.
    E0901: Error, "capability not granted";
    /// A function from a `lib` block is called outside `unsafe do ... end`.
    E0902: Error, "C call outside unsafe";
    /// A C function's signature uses a type C calls can't take yet.
    E0903: Error, "type not allowed in a C signature";
    /// A variadic C function (`...`) is called.
    E0904: Error, "variadic C call";
    /// A `lib` block or `fun` has an annotation Rain doesn't accept.
    E0905: Error, "invalid lib annotation";
    /// A C function can't be found in the program or its linked libraries.
    E0906: Error, "C function not found";
    /// A pointer is made, read, written or moved outside `unsafe`.
    E0907: Error, "pointer operation outside unsafe";
    /// `pointerof` or `to_unsafe` somewhere other than a C call's argument.
    E0908: Error, "pointer kept beyond a C call";
    /// An `@[Export]` function C can't call as written.
    E0909: Error, "invalid export";
    /// Code the chosen target can't run (WASM: fibers, channels, scopes,
    /// sockets, C functions; Windows, for now: those, files and `ENV`).
    E0910: Error, "not available on this target";
    /// An MSVC Windows target (`--target x86_64-pc-windows-msvc` or
    /// aarch64) compiles the program to COFF objects, but can't link or run
    /// it yet.
    E0911: Error, "Windows target not complete yet";
    /// A contract clause uses a capability (files, the network, the
    /// environment, processes, C): clauses only test values.
    E0912: Error, "contract clause uses a capability";

        /// A `.rn` file under `src/` that no `require` reaches.
    L0001: Warning, "file is never required";
    /// A literal `true` or `false` passed by position.
    L0002: Warning, "unnamed boolean argument";
    /// An explicit `Arena` used for a single `use` block.
    L0003: Warning, "arena used once";
    /// A public declaration of a library drop has no ```rain example in its
    /// doc comment.
    L0004: Warning, "public declaration without a doc example";
    /// A call without a receiver that reaches a method of the current type,
    /// while the drop has a function of the same name it hides.
    L0005: Warning, "method hides a drop function";
    /// A template's `<%= x %>` sits where HTML escaping doesn't protect it:
    /// JavaScript, CSS, the start of a URL, an unquoted attribute, an
    /// attribute or tag name.
    L0006: Warning, "template output HTML escaping doesn't protect";
    /// A unary minus before a method call on a number literal (`-1.5.abs`),
    /// which applies after the call.
    L0007: Warning, "minus applies after a literal's method call";
    /// A drop's type named like an `os`-layer core type (`Channel`), which
    /// it hides inside the drop.
    L0008: Warning, "type hides a core type in its drop";
    /// A method without a return type whose last line is a value: it
    /// returns Nil, so the value is dropped.
    L0009: Warning, "method without a return type drops its value";
    /// A `.clone` the code checks and behaves the same without: the value
    /// could move, be lent, or be copied where it's kept.
    L0010: Warning, "clone that isn't needed";

    /// An integer operation overflowed its type.
    R0101: Panic, "integer overflow";
    /// An integer division or remainder by zero.
    R0103: Panic, "division by zero";
    /// A number conversion or operation has no valid result.
    R0104: Panic, "invalid number operation";
    /// Calls nested too deeply, usually unbounded recursion.
    R0105: Panic, "stack overflow";
    /// An `assert` failed.
    R0106: Panic, "assertion failed";
    /// An array index is out of range.
    R0107: Panic, "index out of range";
    /// A `Hash` was read with `h[key]` for a key it doesn't have.
    R0108: Panic, "missing key";
    /// A `Shared` value was borrowed in a way that conflicts with an active
    /// borrow: `borrow_mut` while it's borrowed, or `borrow` during a
    /// `borrow_mut`; or a second fiber used a socket stream the same way as
    /// another (waiting to read, waiting to write, or writing).
    R0109: Panic, "already borrowed";
    /// Every fiber is waiting for another (a channel, a fiber, a scope) and
    /// nothing else can wake them; or (dev and sanitizer builds) a fiber
    /// blocked holding a `Lock`, or `acquire` re-entered one.
    R0110: Panic, "deadlock";
    /// The program called `exit`: not a failure in `rain run`, which ends
    /// with that status, but a test that calls it fails.
    R0111: Panic, "exit called";
    /// The program called `panic(message)`: a bug it found in itself.
    R0112: Panic, "panic called";
    /// A test in a native test binary (`rain test --release`) ended without
    /// a Rain panic report: a signal, or a sanitizer's report.
    R0113: Panic, "test crashed";
    /// A `Shared` value was borrowed, or a `Lock` taken, after a fiber
    /// panicked while changing the value (`borrow_mut`) or holding the
    /// lock: it's poisoned until `clear_poison` (SPEC §9).
    R0114: Panic, "poisoned by a panic";
    /// A contract clause was false: an `expects` when a method was called
    /// (its caller broke it), an `ensures` when it returned (the method
    /// broke it), or a type's `invariant` after `new` or a public method
    /// that may change the value (SPEC §3, "Contracts").
    R0115: Panic, "contract broken";
}

/// Looks up a code by id, ignoring case (`e0801` finds `E0801`).
pub fn lookup(id: &str) -> Option<&'static Code> {
    ALL.iter().copied().find(|c| c.id.eq_ignore_ascii_case(id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn ids_are_well_formed_unique_and_sorted() {
        let mut prev = "";
        for code in ALL {
            let (prefix, digits) = code.id.split_at(1);
            assert!(matches!(prefix, "E" | "L" | "R"), "{}: bad prefix", code.id);
            assert!(
                digits.len() == 4 && digits.bytes().all(|b| b.is_ascii_digit()),
                "{}: expected four digits",
                code.id
            );
            assert!(code.id > prev, "{} is out of order or duplicated", code.id);
            prev = code.id;
        }
    }

    #[test]
    fn every_code_has_an_explanation_and_every_explanation_a_code() {
        for code in ALL {
            let heading = format!("# {}: ", code.id);
            assert!(
                code.explanation.starts_with(&heading),
                "explain/{}.md must start with `{heading}`",
                code.id
            );
            assert!(
                code.explanation.contains("```"),
                "explain/{}.md needs at least one example",
                code.id
            );
        }
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/explain");
        let files: BTreeSet<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.ends_with(".md"))
            .collect();
        let registered: BTreeSet<String> = ALL.iter().map(|c| format!("{}.md", c.id)).collect();
        assert_eq!(files, registered, "explain/ and codes.rs disagree");
    }

    #[test]
    fn lookup_ignores_case() {
        assert_eq!(lookup("e0801").map(|c| c.id), Some("E0801"));
        assert!(lookup("E9999").is_none());
    }
}
