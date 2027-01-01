//! The checked program: type, function and constant tables plus typed
//! bodies. This is what lowering to MIR (M3) consumes.

use rain_diagnostics::{FileId, Span};
use rain_syntax::ast::{AccessorKind, Mode};
use std::collections::BTreeMap;

/// Index of a type in [`Program::types`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypeId(pub u32);

/// Index of a function in [`Program::funcs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FuncId(pub u32);

/// Index of a constant in [`Program::consts`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConstId(pub u32);

/// Index of a local variable in a [`Body`].
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct LocalId(pub u32);

/// Index of a generic type parameter in [`Program::params`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ParamId(pub u32);

/// Index of a generic type instance in [`Program::apps`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AppId(pub u32);

/// A generic type parameter: `T` in `struct Box(T)` or `forall T :
/// Comparable(T)`, or the implicit `Self` of an interface.
#[derive(Clone, Debug)]
pub struct GenericParam {
    /// Name as written (`Self` for an interface's own type).
    pub name: String,
    /// Interfaces it must include (`Comparable(T)`), checked where it's
    /// instantiated; its methods come from these.
    pub constraints: Vec<Ty>,
    /// An integer parameter (`N : Int64`, SPEC §5): it stands for a number,
    /// given as [`Ty::Int`], not for a type.
    pub int: bool,
    /// Declaration.
    pub span: Span,
}

/// Index of a proc type in [`Program::procs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProcId(pub u32);

/// Index of a union in [`Program::unions`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnionId(pub u32);

/// A type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Ty {
    /// A named type: primitive or struct.
    Named(TypeId),
    /// A union of two or more types (`A | B`, `T?`), interned: its members
    /// are [`Program::union_members`].
    Union(UnionId),
    /// A generic type parameter, inside the generic code that declares it.
    Param(ParamId),
    /// A generic type with arguments: `Box(Int64)`, `Comparable(T)`.
    App(AppId),
    /// A proc type, interned: `Int64 -> Int64` ([`Program::procs`]).
    Proc(ProcId),
    /// The type of an expression that already has an error. Accepted
    /// everywhere, so one mistake is reported once.
    Error,
    /// The type of `return`, `break` and `next`: never produces a value.
    Never,
    /// An integer type argument: the `16` of `StaticArray(UInt8, 16)`, or
    /// what an integer parameter stands for (SPEC §5).
    Int(i64),
}

/// Primitive types the compiler represents directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[allow(missing_docs)]
pub enum Prim {
    Int32,
    Int64,
    Int8,
    Int16,
    UInt8,
    UInt16,
    UInt32,
    UInt64,
    Float32,
    Float64,
    Bool,
    Char,
    Nil,
    String,
    /// `Array(T)`, generic.
    Array,
    /// `Shared(T)`: several owners, reference counted.
    Shared,
    /// `Weak(T)`: a handle to a `Shared` value that doesn't own it.
    Weak,
    /// `Atomic(T)`: an `Int32`, `Int64` or `Bool` changed atomically.
    Atomic,
    /// `Arena`: memory for the values of `use` blocks, reused.
    Arena,
    /// `Fiber(T)`: a handle to a spawned fiber, whose `wait` returns a `T`.
    Fiber,
    /// `Scope`: the `s` of `scope do |s|`, only for `s.spawn`.
    Scope,
    /// `Scheduler`: the scheduler's operations (class methods only).
    Scheduler,
    /// `Net`: socket operations (class methods only).
    Net,
    /// `Os`: files, the environment, clocks (class methods only).
    Os,
    /// `Lock`: mutual exclusion between fibers on several threads, for
    /// short sections that don't block.
    Lock,
    /// `Pointer(T)`, written `T*`: a raw pointer, used only in `unsafe`.
    Pointer,
    /// `Void`: what an opaque C pointer (`Void*`) points at.
    Void,
    /// `StaticArray(T, N)`: `N` values of `T` stored inline (SPEC §4).
    StaticArray,
}

impl Prim {
    /// Every primitive.
    pub const ALL: [Prim; 28] = [
        Prim::Int32,
        Prim::Int64,
        Prim::Int8,
        Prim::Int16,
        Prim::UInt8,
        Prim::UInt16,
        Prim::UInt32,
        Prim::UInt64,
        Prim::Float32,
        Prim::Float64,
        Prim::Bool,
        Prim::Char,
        Prim::Nil,
        Prim::String,
        Prim::Array,
        Prim::Shared,
        Prim::Weak,
        Prim::Atomic,
        Prim::Arena,
        Prim::Fiber,
        Prim::Scope,
        Prim::Scheduler,
        Prim::Net,
        Prim::Os,
        Prim::Lock,
        Prim::Pointer,
        Prim::Void,
        Prim::StaticArray,
    ];

    /// Its name in source.
    pub fn name(self) -> &'static str {
        match self {
            Prim::Int32 => "Int32",
            Prim::Int64 => "Int64",
            Prim::Int8 => "Int8",
            Prim::Int16 => "Int16",
            Prim::UInt8 => "UInt8",
            Prim::UInt16 => "UInt16",
            Prim::UInt32 => "UInt32",
            Prim::UInt64 => "UInt64",
            Prim::Float32 => "Float32",
            Prim::Float64 => "Float64",
            Prim::Bool => "Bool",
            Prim::Char => "Char",
            Prim::Nil => "Nil",
            Prim::String => "String",
            Prim::Array => "Array",
            Prim::Shared => "Shared",
            Prim::Weak => "Weak",
            Prim::Atomic => "Atomic",
            Prim::Arena => "Arena",
            Prim::Fiber => "Fiber",
            Prim::Scope => "Scope",
            Prim::Scheduler => "Scheduler",
            Prim::Net => "Net",
            Prim::Os => "Os",
            Prim::Lock => "Lock",
            Prim::Pointer => "Pointer",
            Prim::Void => "Void",
            Prim::StaticArray => "StaticArray",
        }
    }

    /// The primitive with this name.
    pub fn from_name(name: &str) -> Option<Prim> {
        Prim::ALL.into_iter().find(|p| p.name() == name)
    }

    /// Integer types with their range.
    pub fn int_range(self) -> Option<(i128, i128)> {
        match self {
            Prim::Int8 => Some((i8::MIN as i128, i8::MAX as i128)),
            Prim::Int16 => Some((i16::MIN as i128, i16::MAX as i128)),
            Prim::Int32 => Some((i32::MIN as i128, i32::MAX as i128)),
            Prim::Int64 => Some((i64::MIN as i128, i64::MAX as i128)),
            Prim::UInt8 => Some((0, u8::MAX as i128)),
            Prim::UInt16 => Some((0, u16::MAX as i128)),
            Prim::UInt32 => Some((0, u32::MAX as i128)),
            Prim::UInt64 => Some((0, u64::MAX as i128)),
            _ => None,
        }
    }

    /// Whether this is a float type.
    pub fn is_float(self) -> bool {
        matches!(self, Prim::Float64 | Prim::Float32)
    }

    /// The integer type for a literal suffix (`i8`, `u64`).
    pub fn from_suffix(s: &str) -> Option<Prim> {
        Some(match s {
            "i8" => Prim::Int8,
            "i16" => Prim::Int16,
            "i32" => Prim::Int32,
            "i64" => Prim::Int64,
            "u8" => Prim::UInt8,
            "u16" => Prim::UInt16,
            "u32" => Prim::UInt32,
            "u64" => Prim::UInt64,
            _ => return None,
        })
    }
}

/// What kind of type a [`TypeDef`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeKind {
    /// A primitive from the core layer.
    Primitive(Prim),
    /// A `struct`.
    Struct,
    /// A `module`: only a namespace in M2.
    Module,
    /// A `lib` block: C functions, called as class methods (`LibC.abs(x)`).
    Lib,
    /// An `enum`: one of its variants, each a hidden struct (in
    /// [`TypeDef::variants`]). An enum behaves like the union of its
    /// variants: narrowed by `case ... in`, and laid out as a tag and
    /// payload.
    Enum,
    /// A declaration from a later milestone (class, enum, lib). Its uses
    /// type as [`Ty::Error`], so only the declaration itself is reported.
    Unsupported,
}

/// A field of a struct.
#[derive(Clone, Debug)]
pub struct FieldDef {
    /// Name without `@`.
    pub name: String,
    /// Type.
    pub ty: Ty,
    /// Default value, evaluated when `new` isn't given one.
    pub default: Option<Expr>,
    /// `getter`/`setter`/`property`; `None` for a private field.
    pub accessor: Option<AccessorKind>,
    /// `private(drop) getter`: the accessors are drop-private.
    pub accessor_drop: bool,
    /// Declaration.
    pub span: Span,
    /// Where its default is written, if it has one: code calling `new`
    /// without it gets a copy, so `rain check`'s cache counts its text.
    pub default_span: Option<Span>,
}

impl FieldDef {
    /// Whether code outside the type may pass this field to `new`:
    /// `same_drop` when that code is in the type's drop (a field with
    /// `private(drop)` accessors counts as public only there).
    pub fn settable_from_outside(&self, same_drop: bool) -> bool {
        (self.accessor.is_some() && (same_drop || !self.accessor_drop)) || self.default.is_none()
    }
}

/// A struct, primitive or module.
#[derive(Clone, Debug)]
pub struct TypeDef {
    /// Full name, e.g. `Geometry::Point`; for a dependency, prefixed with its namespace.
    pub name: String,
    /// What it is.
    pub kind: TypeKind,
    /// Fields in declaration order.
    pub fields: Vec<FieldDef>,
    /// Instance methods by name; several entries are overloads by arity.
    pub methods: BTreeMap<String, Vec<FuncId>>,
    /// Class methods (`def self.x`, and the generated `new`) by name.
    pub class_methods: BTreeMap<String, Vec<FuncId>>,
    /// `private new` (or `private(drop) new`).
    pub private_new: bool,
    /// `private(drop) new`: the drop's code may construct it.
    pub new_drop: bool,
    /// Declared `private`: visible only in its drop (SPEC §3).
    pub private: bool,
    /// Generic parameters (`struct Box(T)`, `module Comparable(T)`).
    pub params: Vec<ParamId>,
    /// For a module: its implicit `Self` parameter, the type that includes
    /// it, inside its instance methods.
    pub self_param: Option<ParamId>,
    /// Interfaces it includes (`include Comparable(Version)`).
    pub includes: Vec<Ty>,
    /// For an enum: its variants' structs, in declaration order.
    pub variants: Vec<TypeId>,
    /// For a variant's struct: its enum and position.
    pub variant_of: Option<(TypeId, usize)>,
    /// Copied implicitly instead of moved: primitives except `String`, and
    /// structs made only of such types (SPEC §1).
    pub is_copy: bool,
    /// A `class`: a struct whose value owns a heap object, never copied.
    pub class: bool,
    /// `abstract class`.
    pub is_abstract: bool,
    /// The class it inherits from (`class Circle < Shape`).
    pub parent: Option<TypeId>,
    /// A C struct, declared in a `lib` block: C layout, C-typed fields.
    pub c_struct: bool,
    /// Drop index.
    pub drop: usize,
    /// First declaration.
    pub span: Span,
}

/// Who a function belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// A top-level or module function.
    Free,
    /// An instance method of the type.
    Instance(TypeId),
    /// A class method of the type (`def self.x`, `new`).
    Class(TypeId),
}

/// A parameter.
#[derive(Clone, Debug)]
pub struct ParamDef {
    /// Name.
    pub name: String,
    /// Type.
    pub ty: Ty,
    /// `mut` / `own`.
    pub mode: Mode,
    /// Default value; `None` means the argument is required.
    pub default: Option<Expr>,
}

/// What a function's body is.
#[derive(Clone, Debug)]
pub enum FuncBody {
    /// Ordinary code.
    Code(Body),
    /// Supplied by the compiler (`@[Intrinsic]`).
    Intrinsic,
    /// The generated memberwise `new` of a struct.
    Constructor(TypeId),
    /// A generated getter for field `.0` of the owner.
    Getter(usize),
    /// A generated setter for field `.0` of the owner.
    Setter(usize),
    /// Not checked because of earlier errors, or not checked yet.
    Missing,
    /// A C function from a `lib` block: index into [`Program::externs`].
    Extern(usize),
    /// An interface's `abstract def`: each including type supplies it.
    Abstract,
}

/// What a method's block receives and returns (`& : T -> U`). A `Nil`
/// return means the block's value is ignored.
#[derive(Clone, Debug)]
pub struct BlockSig {
    /// Types of the values each `yield` passes.
    pub params: Vec<Ty>,
    /// Which of them are `mut`: lent so the block may change them.
    pub muts: Vec<bool>,
    /// What the block returns to the `yield`.
    pub ret: Ty,
}

/// A proc type: `(A, mut B) -> C`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct ProcTy {
    /// Its parameters' types.
    pub params: Vec<Ty>,
    /// Which of them are `mut`: lent so the proc may change them.
    pub muts: Vec<bool>,
    /// Its return type.
    pub ret: Ty,
}

impl ProcTy {
    /// Its parameters' types, then its return type.
    pub fn types(&self) -> impl Iterator<Item = &Ty> {
        self.params.iter().chain([&self.ret])
    }

    /// The same proc type with `f` applied to each type in it.
    pub fn map(&self, mut f: impl FnMut(Ty) -> Ty) -> ProcTy {
        ProcTy {
            params: self.params.iter().map(|t| f(*t)).collect(),
            muts: self.muts.clone(),
            ret: f(self.ret),
        }
    }
}

/// How a block's or a proc's parameter may use what it's lent (SPEC §8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BlockUse {
    /// It only reads it.
    Read,
    /// It's lent `mut`, but the block didn't write `mut`, so it only reads
    /// it.
    Offered,
    /// `|mut x|`: it may change it.
    Mut,
}

/// A block passed to a call: its parameters (locals of the caller's body)
/// and its body, which may run any number of times.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct BlockArg {
    /// Locals bound to what each `yield` passes; lent, like getters.
    pub params: Vec<LocalId>,
    /// How each of them may use what it's lent.
    pub uses: Vec<BlockUse>,
    /// The body; its value is what `yield` returns.
    pub body: Expr,
    /// From `{`/`do` to `}`/`end`.
    pub span: Span,
}

/// A C function declared in a `lib` block.
#[derive(Clone, Debug)]
pub struct ExternDef {
    /// The C symbol.
    pub c_name: String,
    /// Declared with `...`.
    pub variadic: bool,
    /// `@[NoOutside]`: its drop says calling it doesn't reach the world
    /// outside the program, so `rain test --cached` doesn't count it as
    /// `ffi` (it still needs the capability).
    pub no_outside: bool,
}

/// A function or method.
#[derive(Clone, Debug)]
pub struct FuncDef {
    /// Name, e.g. `+`, `add_line!`, `new`.
    pub name: String,
    /// Owner.
    pub owner: Owner,
    /// Parameters.
    pub params: Vec<ParamDef>,
    /// Return type.
    pub ret: Ty,
    /// Its own generic parameters (`forall T`), after its owner's.
    pub type_params: Vec<ParamId>,
    /// The block it yields to (`& : T -> U`), if it takes one.
    pub block: Option<BlockSig>,
    /// Body.
    pub body: FuncBody,
    /// `private`: type-private for a method (only the type's own methods
    /// call it), drop-private for a function. Also set for `private(drop)`.
    pub private: bool,
    /// `private(drop)`: a method, accessor or `new` any code in its drop
    /// calls (SPEC §3).
    pub private_drop: bool,
    /// Drop index.
    pub drop: usize,
    /// File it's declared in.
    pub file: FileId,
    /// The name in the declaration.
    pub span: Span,
}

impl FuncDef {
    /// Fewest arguments a call may pass.
    pub fn min_args(&self) -> usize {
        self.params.iter().filter(|p| p.default.is_none()).count()
    }

    /// Most arguments a call may pass.
    pub fn max_args(&self) -> usize {
        self.params.len()
    }
}

/// A constant.
#[derive(Clone, Debug)]
pub struct ConstDef {
    /// Full name.
    pub name: String,
    /// Type of the value.
    pub ty: Ty,
    /// Value.
    pub value: Option<Expr>,
    /// Drop index.
    pub drop: usize,
    /// Declaration.
    pub span: Span,
    /// Made by the compiler, not declared: a regex literal compiled once
    /// (SPEC §15). Left out of docs, interfaces and lookups by name.
    pub hidden: bool,
    /// `private NAME = value`: visible only in its drop (SPEC §3).
    pub private: bool,
    /// Where a hidden constant is kept rather than lent (`re = /x/`), the
    /// method making the copy that's kept (`Regex#clone`).
    pub keep_by: Option<FuncId>,
}

/// A function C can call (`@[Export]`, SPEC §12).
#[derive(Clone, Debug)]
pub struct ExportDef {
    /// The Rain function.
    pub func: FuncId,
    /// Its C name.
    pub name: String,
    /// The annotation.
    pub span: Span,
}

/// A local variable.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LocalDef {
    /// Name.
    pub name: String,
    /// Type.
    pub ty: Ty,
    /// Where it was declared.
    pub span: Span,
    /// First assigned in an `if`, `unless` or `while` condition: when the
    /// value is a place (a variable, a field, an element, a getter's
    /// field), the variable is lent from it rather than owning it; only a
    /// temporary moves in (SPEC §4).
    pub binding: bool,
    /// Bound by a `case ... in` pattern: always lent, a name for part of
    /// the subject.
    pub pattern: bool,
}

/// A checked function body.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Body {
    /// Parameters come first, in order, then other locals.
    pub locals: Vec<LocalDef>,
    /// The code.
    pub expr: Expr,
    /// Where execution leaves the body when it reaches the end: the `end`
    /// keyword, the expression of a one-line `def`, or the program's last
    /// statement. Drops at the end of the function are reported here.
    pub exit: Span,
    /// Its contract, checked (SPEC §3, "Contracts"); `None` without one.
    pub contracts: Option<Box<Contracts>>,
}

/// A checked contract clause (SPEC §3, "Contracts").
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Clause {
    /// `expects`, `ensures` or `invariant`.
    pub kind: rain_syntax::ast::ClauseKind,
    /// Marked `dev`, or in a drop whose contracts are dev-only in release
    /// builds: checked only in dev builds.
    pub dev: bool,
    /// The condition, a `Bool`.
    pub cond: Expr,
    /// The panic report's message: the clause as written, its own
    /// message, and who broke it.
    pub report: String,
    /// The whole clause.
    pub span: Span,
}

/// A function's contract, checked in its body's scope.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Contracts {
    /// Checked on entry, in groups: the call is accepted when every clause
    /// of one group holds. One group per method the function inherits
    /// `expects` from, then its own (an override accepts what its parent
    /// does, and maybe more: Eiffel's rule). A type's hidden invariant
    /// method has its `invariant` clauses here, in one group.
    pub expects: Vec<Vec<Clause>>,
    /// `old(...)` values: the local each is kept in and the expression,
    /// evaluated on entry after `expects`.
    pub olds: Vec<(LocalId, Expr)>,
    /// The local `result` names in `ensures` clauses: the value being
    /// returned.
    pub result: Option<LocalId>,
    /// Checked at every return, its own and inherited ones alike.
    pub ensures: Vec<Clause>,
    /// The type's hidden invariant method, called with `self` after the
    /// `ensures` clauses: set for a public method that may change its
    /// value (`!` methods, setters, `<<`, `[]=`).
    pub invariant: Option<FuncId>,
}

/// A typed expression.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Expr {
    /// What it does.
    pub kind: ExprKind,
    /// Its type.
    pub ty: Ty,
    /// Source.
    pub span: Span,
}

/// What keeps a proc, for messages about what it captured: a variable
/// used after it moved into the proc, changed inside it, or borrowed
/// (SPEC §8). Recorded when the proc is written as a call's argument or
/// given to it as a block, or put in a variable that is then passed to a
/// call.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeptBy {
    /// The call that keeps it, as source names it, and the parameter it's
    /// passed as: `Http::Server.new` and `handler`.
    pub call: Option<(String, String)>,
    /// The variable it was put in first (`handler = ->(...) { ... }`).
    pub var: Option<String>,
    /// Written as a block given to the call, not `->`.
    pub block: bool,
}

impl KeptBy {
    /// "the block that `Http::Server.new` keeps (its `handler`)", "the
    /// proc in `handler`", or "a proc".
    pub fn phrase(&self) -> String {
        match (&self.call, &self.var) {
            (Some((call, param)), _) => {
                format!("the {} that `{call}` keeps (its `{param}`)", self.noun())
            }
            (None, Some(v)) => format!("the proc in `{v}`"),
            (None, None) => "a proc".to_string(),
        }
    }

    /// "block" or "proc".
    pub fn noun(&self) -> &'static str {
        if self.block { "block" } else { "proc" }
    }

    /// The call that keeps it: `Http::Server.new`.
    pub fn keeper(&self) -> Option<&str> {
        self.call.as_ref().map(|(c, _)| c.as_str())
    }

    /// Where an example's first line goes: "# before `Http::Server.new`",
    /// or "# before `handler = ->`" for a proc put in a variable first.
    pub fn before(&self) -> String {
        match (&self.var, self.keeper()) {
            (Some(v), _) => format!("# before `{v} = ->`"),
            (None, Some(c)) => format!("# before `{c}`"),
            (None, None) => format!("# before the {}", self.noun()),
        }
    }

    /// Why a variable it captured is gone: it owns its captures.
    pub fn why_owns(&self) -> String {
        match self.keeper() {
            Some(c) => format!(
                "`{c}` keeps the {n} to run later, so the {n} owns what it captures (SPEC §8)",
                n = self.noun()
            ),
            None => "a proc owns what it captures (SPEC §8)".to_string(),
        }
    }

    /// Why it can't change what it captured: it may run many times.
    pub fn why_reads_only(&self) -> String {
        match self.keeper() {
            Some(c) => format!(
                "`{c}` keeps the {} to run later, maybe many times at once, so it only reads what it captured (SPEC §8)",
                self.noun()
            ),
            None => {
                "a proc may run many times, so it only reads what it captured (SPEC §8)".to_string()
            }
        }
    }
}

/// How to keep using variables a proc captures, for `rain fix` (E0301,
/// E0305): copy each before the statement that makes the proc and use the
/// copy inside it. Recorded only where the edit is sure to read right.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CopyFix {
    /// Where the copy goes: the start of the statement that makes the proc.
    pub at: Span,
    /// That statement's indentation, for the line after the copy.
    pub indent: String,
    /// Each captured variable whose type can be cloned, and every place
    /// the proc names it, where the copy's name goes.
    pub mentions: Vec<(String, Vec<Span>)>,
}

impl CopyFix {
    /// The edits that copy `name` before the statement and use the copy
    /// inside the proc: `name_copy = name.clone`. `None` when the proc
    /// doesn't name it in a way the fix can change.
    pub fn edits(&self, name: &str) -> Option<Vec<(Span, String)>> {
        let (_, spans) = self.mentions.iter().find(|(n, _)| n == name)?;
        let copy = format!("{name}_copy");
        let mut edits = vec![(self.at, format!("{copy} = {name}.clone\n{}", self.indent))];
        edits.extend(spans.iter().map(|s| (*s, copy.clone())));
        Some(edits)
    }
}

/// The help for changing `name` (of type `ty_name`), a variable a proc
/// captured, inside it: keep it in a `Shared`, with a two-line example.
pub fn shared_capture_help(name: &str, ty_name: &str, kept: &KeptBy) -> String {
    let noun = kept.noun();
    let before = kept.before();
    let inside = format!("# inside the {noun}");
    let shared = format!("shared_{name}");
    let (wrap, change, how) = match ty_name {
        "Int64" | "Int32" => (
            format!("Shared.new(Atomic({ty_name}).new({name}))"),
            format!("{shared}.borrow.add(1)"),
            format!("`Shared(Atomic({ty_name}))`, changed through `borrow`"),
        ),
        "Bool" => (
            format!("Shared.new(Atomic(Bool).new({name}))"),
            format!("{shared}.borrow.set(true)"),
            "`Shared(Atomic(Bool))`, changed through `borrow`".to_string(),
        ),
        t if t.starts_with("Array(") => (
            format!("Shared.new({name})"),
            format!("{shared}.borrow_mut << item"),
            format!("`Shared({t})`, changed through `borrow_mut`"),
        ),
        t => (
            format!("Shared.new({name})"),
            format!("{shared}.borrow_mut.change!"),
            format!("`Shared({t})`, changed through `borrow_mut`"),
        ),
    };
    let first = format!("{shared} = {wrap}");
    let width = first.len().max(change.len()) + 2;
    format!(
        "keep it in a {how}; the {noun} captures the handle, and `{shared}.share` gives another one to read it outside:\n{first:<width$}{before}\n{change:<width$}{inside}"
    )
}

/// Typed expression kinds. Operators are calls to their methods; `case`,
/// `unless`, `? :` and compound assignment are desugared.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum ExprKind {
    /// Integer literal of the expression's type.
    Int(i128),
    /// Float literal.
    Float(f64),
    /// `true` / `false`.
    Bool(bool),
    /// Char literal.
    Char(char),
    /// `nil`.
    Nil,
    /// String literal.
    Str(String),
    /// String interpolation: each part is a `String`.
    Interp(Vec<Expr>),
    /// Read a local.
    Local(LocalId),
    /// Declare or assign a local.
    Assign(LocalId, Box<Expr>),
    /// `self`.
    SelfRef,
    /// Read field `index` of `recv`.
    Field {
        /// The struct value.
        recv: Box<Expr>,
        /// Field index.
        index: usize,
    },
    /// Write field `index` of `recv`.
    SetField {
        /// The struct value.
        recv: Box<Expr>,
        /// Field index.
        index: usize,
        /// New value.
        value: Box<Expr>,
    },
    /// Call a function. `args` follow the parameters; `None` uses the default.
    Call {
        /// Function.
        func: FuncId,
        /// Receiver for instance methods.
        recv: Option<Box<Expr>>,
        /// Arguments in parameter order.
        args: Vec<Option<Expr>>,
        /// Type arguments for [`Program::generic_params`] of the function:
        /// its owner's, then its own. Empty for a non-generic function.
        targs: Vec<Ty>,
        /// The block, for a method that yields.
        block: Option<Box<BlockArg>>,
    },
    /// `yield args`: run the block of the method being defined; the value
    /// is the block's. The second list says which values are lent `mut`.
    Yield(Vec<Expr>, Vec<bool>),
    /// The `puts` builtin; the argument is already a `String`.
    Puts(Option<Box<Expr>>),
    /// The `assert` builtin: panics unless the `Bool` is true.
    Assert(Box<Expr>),
    /// The `panic` builtin: panics (R0112) with the `String`; its type is
    /// `Never`.
    Panic(Box<Expr>),
    /// `assert_eq(actual, expected)`: panics unless `cond` is true, showing
    /// both values (already converted to `String`).
    AssertEq {
        /// `actual == expected`.
        cond: Box<Expr>,
        /// `actual.to_s`.
        actual: Box<Expr>,
        /// `expected.to_s`.
        expected: Box<Expr>,
        /// The values are strings: show them quoted.
        quote: bool,
    },
    /// Read a constant.
    Const(ConstId),
    /// The value of an integer type parameter (`N`, SPEC §5): an `Int64`
    /// known once the generic code is compiled for its arguments.
    IntParam(ParamId),
    /// An array literal; the elements are moved in.
    ArrayLit(Vec<Expr>),
    /// Convert a value to the expression's type, a union: a member becomes
    /// that member of the union, and a union is re-tagged (to a wider
    /// union, or to a narrower one that flow typing proved it fits).
    Convert(Box<Expr>),
    /// A value as an interface value of type [`Expr::ty`]: boxed where it's
    /// kept, lent where it's borrowed (SPEC §5).
    Dyn(Box<Expr>),
    /// `->(x : T) { body }` (SPEC §8): a proc owning the captured locals,
    /// moved in where it's made. Its parameters and the locals its body
    /// declares are the locals numbered `locals.0..locals.1`.
    Proc {
        /// Its parameters.
        params: Vec<LocalId>,
        /// How each of them may use what it's lent.
        uses: Vec<BlockUse>,
        /// Locals from outside it that its body reads.
        captures: Vec<LocalId>,
        /// The range of locals that belong to it.
        locals: (u32, u32),
        /// Its body, whose value it returns.
        body: Box<Expr>,
        /// What keeps it, when that's known: for messages about what it
        /// captured.
        kept_by: Option<Box<KeptBy>>,
        /// For `rain fix`: how to copy what it captures instead.
        copy_fix: Option<Box<CopyFix>>,
    },
    /// `super(args)`: the call (a `Call` on `self`) runs the parent's method
    /// itself, never a subclass's override.
    Super(Box<Expr>),
    /// `arena do ... end`, or `a.use do ... end` with an explicit arena:
    /// the body's allocations use an arena, released (or reset) at the end
    /// (SPEC §10). The value is the body's, kept outside the arena.
    Arena {
        /// The explicit arena, borrowed.
        arena: Option<Box<Expr>>,
        /// The body.
        body: Box<Expr>,
    },
    /// The body of `scope do |s| ... end` (SPEC §9), run with `scope` (a
    /// `Scope` local) as a new scope; then it waits for the scope's fibers
    /// and sets `status`: 0 if all went well, 1 if `timeout` ran out, `2 +
    /// i` if spawn site `i` failed and nothing waited for it, its handle
    /// then in `failed[i]` (sites whose values can't fail have none). The
    /// value is the body's; the code around it picks the scope's value.
    Scope {
        /// The `timeout:` duration.
        timeout: Option<Box<Expr>>,
        /// `parallel: true`: its fibers are spread over the threads.
        parallel: bool,
        /// The `s` local.
        scope: LocalId,
        /// The block.
        body: Box<Expr>,
        /// Where the outcome goes (an `Int64` local).
        status: LocalId,
        /// Per spawn site, the local for its handle when it failed.
        failed: Vec<Option<LocalId>>,
        /// The `Error` members of the body's type: when the body's value is
        /// one, the scope's fibers are cancelled.
        errs: Vec<usize>,
    },
    /// `s.spawn(args) { |params| body }` (SPEC §9): a new fiber in the
    /// scope, running the body; a `Fiber(T)` handle. Like a proc, the body
    /// is a function of its own: its parameters, then the locals it
    /// declares, are `locals.0..locals.1`. It reads its captures in place
    /// (copies them, for copy types); `args` move in, as the parameters.
    Spawn {
        /// The scope's `s` local.
        scope: LocalId,
        /// Whether the scope is parallel: the fiber may run on another
        /// thread, so its value must be `Send`.
        parallel: bool,
        /// Which spawn of the scope's block this is.
        site: usize,
        /// Values moved into the fiber.
        args: Vec<Expr>,
        /// The block's parameters, which receive `args`.
        params: Vec<LocalId>,
        /// Locals from outside it that its body reads.
        captures: Vec<LocalId>,
        /// The range of locals that belong to it.
        locals: (u32, u32),
        /// Its body, whose value is the fiber's.
        body: Box<Expr>,
        /// The `Error` members of the body's type: returning one fails the
        /// scope.
        errs: Vec<usize>,
    },
    /// `array.par_map { |x| body }` (SPEC §9): the body for each element,
    /// each in its own fiber (on several threads in native code), the
    /// values in order: an `Array`. Like a spawned block, the body is a
    /// function of its own (`locals.0..locals.1`) that reads its captures
    /// in place; `param` is the element, lent.
    ParMap {
        /// The array, borrowed.
        array: Box<Expr>,
        /// The block's parameter.
        param: LocalId,
        /// Locals from outside it that its body reads.
        captures: Vec<LocalId>,
        /// The range of locals that belong to it.
        locals: (u32, u32),
        /// Its body.
        body: Box<Expr>,
    },
    /// `spawn_detached { body }` (SPEC §9): a fiber outside any scope,
    /// which owns what it captures (moved in, like a proc's). Its body is a
    /// function of its own, with the locals `locals.0..locals.1`.
    Detach {
        /// Locals from outside it that its body uses, moved in.
        captures: Vec<LocalId>,
        /// The range of locals that belong to it.
        locals: (u32, u32),
        /// Its body; the value is dropped.
        body: Box<Expr>,
    },
    /// `pointerof(x)` as an argument of a C call: a pointer to the local,
    /// which the call may change (SPEC §12).
    PointerOf(LocalId),
    /// `array.to_unsafe` as an argument of a C call: a pointer to the
    /// array's elements (the array is lent for writing).
    ArrayPointer(Box<Expr>),
    /// `sizeof(T)`: the C size of a C type, an `Int64`.
    SizeOf(Ty),
    /// Waits for the fiber and moves its value out (the handle is
    /// consumed). `h.wait` on a fiber that can fail is a [`ExprKind::Join`]
    /// first: a failed fiber's value went to its scope.
    Wait(Box<Expr>),
    /// Waits for the fiber whose handle is borrowed; whether it failed.
    Join(Box<Expr>),
    /// `p.call(args)`, or `p.call_catching(args)`: a panic inside the call
    /// unwinds only to it, whose value is then a `Panic` (SPEC §7).
    ProcCall {
        /// The proc, borrowed.
        recv: Box<Expr>,
        /// Arguments, borrowed.
        args: Vec<Expr>,
        /// `call_catching`: the value is the proc's or a `Panic`.
        #[serde(default)]
        catching: bool,
    },
    /// Whether a union value currently holds one of these members (indices
    /// into its type's members). A `Bool`.
    IsMember {
        /// The union value.
        value: Box<Expr>,
        /// Member indices.
        members: Vec<usize>,
    },
    /// `if`.
    If {
        /// Condition, `Bool`.
        cond: Box<Expr>,
        /// Then branch.
        then: Box<Expr>,
        /// Else branch.
        els: Option<Box<Expr>>,
    },
    /// `while` (an `until` is a `while` with a negated condition).
    While {
        /// Condition.
        cond: Box<Expr>,
        /// Body.
        body: Box<Expr>,
    },
    /// Statements; the value is the last one's.
    Block(Vec<Expr>),
    /// `&&`.
    And(Box<Expr>, Box<Expr>),
    /// `||`.
    Or(Box<Expr>, Box<Expr>),
    /// `!`.
    Not(Box<Expr>),
    /// `return`.
    Return(Option<Box<Expr>>),
    /// `break`.
    Break {
        /// Inside a block: the call's result (else a loop's `break`).
        value: Option<Box<Expr>>,
        /// Leaves the block's call rather than a loop.
        block: bool,
    },
    /// `next`.
    Next {
        /// Inside a block: what this run of the block returns to `yield`.
        value: Option<Box<Expr>>,
        /// Ends a run of a block rather than a loop iteration.
        block: bool,
    },
    /// Placeholder for code with errors.
    Error,
}

/// A `test` block.
#[derive(Clone, Debug)]
pub struct TestDef {
    /// The test's name.
    pub name: String,
    /// Its body as a function.
    pub func: FuncId,
    /// Drop index.
    pub drop: usize,
    /// The `test` block.
    pub span: Span,
    /// `test`, `property` or `fuzz`.
    pub kind: rain_syntax::ast::TestKind,
    /// For a property: a function that draws the same inputs and prints
    /// them (`name = value` lines), for reporting a failing case.
    pub describe: Option<FuncId>,
}

/// The whole checked program.
#[derive(Clone, Debug, Default)]
pub struct Program {
    /// Drop names, by drop index.
    pub drops: Vec<String>,
    /// Each drop's files, entry first.
    pub drop_files: Vec<Vec<FileId>>,
    /// Each drop's direct dependencies (drop indices, sorted), not counting
    /// the core library, which every drop uses.
    pub drop_deps: Vec<Vec<usize>>,
    /// The core library's drop index.
    pub core_drop: Option<usize>,
    /// Each drop's namespace, by drop index (`Http` for `http`).
    pub namespaces: Vec<String>,
    /// The drop whose entry file is the program's `main`.
    pub main_drop: Option<usize>,
    /// Types.
    pub types: Vec<TypeDef>,
    /// Functions.
    pub funcs: Vec<FuncDef>,
    /// Constants.
    pub consts: Vec<ConstDef>,
    /// Top-level functions of each drop by name (overloads by arity).
    pub free_funcs: Vec<BTreeMap<String, Vec<FuncId>>>,
    /// The entry file's statements, as a function with no parameters.
    pub main: Option<FuncId>,
    /// `test` blocks, each as a function with no parameters, in source order.
    pub tests: Vec<TestDef>,
    /// Primitive types.
    pub prims: BTreeMap<Prim, TypeId>,
    /// C functions from `lib` blocks.
    pub externs: Vec<ExternDef>,
    /// C libraries to link (`@[Link("m")]`), in first-seen order.
    pub links: Vec<String>,
    /// Each `ldflags:` string of `@[Link(..., ldflags: "-L/dir")]`, in
    /// first-seen order without repeats.
    pub link_flags: Vec<String>,
    /// Each `@[Link]` annotation: its drop, where it is and the library.
    /// Linking a library runs its code (and dev mode loads it when the
    /// program starts), so each counts as a use of `ffi` (SPEC §12).
    pub link_uses: Vec<(usize, Span, String)>,
    /// `@[Export]` functions: each, with its C name.
    pub exports: Vec<ExportDef>,
    /// Generic type parameters.
    pub params: Vec<GenericParam>,
    /// Interned generic instances: the generic type and its arguments.
    pub apps: Vec<(TypeId, Vec<Ty>)>,
    /// Instance lookup.
    pub app_ids: BTreeMap<(TypeId, Vec<Ty>), AppId>,
    /// Interned unions: sorted, distinct members, none a union, `Nil` last.
    pub unions: Vec<Vec<Ty>>,
    /// Union lookup by members.
    pub union_ids: BTreeMap<Vec<Ty>, UnionId>,
    /// Interned proc types.
    pub procs: Vec<ProcTy>,
    /// Proc type lookup.
    pub proc_ids: BTreeMap<ProcTy, ProcId>,
    /// Each function's whole definition (`def` through `end`, a test
    /// block, or the entry file's statements for `main`), by [`FuncId`];
    /// `None` for generated ones.
    pub def_spans: Vec<Option<Span>>,
    /// Functions whose bodies a [`crate::BodyCache`] left unchecked.
    pub skipped: std::collections::BTreeSet<FuncId>,
    /// Functions whose bodies a build loaded from the check cache instead
    /// of checking them ([`crate::BodyCache::load`]).
    pub loaded: std::collections::BTreeSet<FuncId>,
    /// Functions whose bodies the [`crate::BodyCache`] said are unchanged
    /// and were clean ([`crate::BodyCache::skip`]): those left out, those
    /// loaded, and those checked anyway (generic and yielding code that
    /// checked code calls, or every body in a [`crate::Session`]).
    /// `rain check`'s cache reuses their ownership results.
    pub unchanged: std::collections::BTreeSet<FuncId>,
    /// Functions of drops loaded from their interface files whose bodies
    /// were loaded from there ([`crate::InputDrop::stripped`]).
    pub from_interface: std::collections::BTreeSet<FuncId>,
    /// Functions of drops loaded from their interface files whose saved
    /// bodies couldn't be loaded: the check is incomplete, and the caller
    /// checks again from source.
    pub unloadable: std::collections::BTreeSet<FuncId>,
    /// The methods derives wrote, as source, by type (`rain query expand`).
    pub derived: Vec<(TypeId, String)>,
    /// The core `Iterator` interface, once looked up ([`Program::iterator_type`]).
    pub iterator_cache: std::sync::OnceLock<TypeId>,
    /// What a method of a generic type requires of the type's parameters
    /// (`def join(sep : String) : String forall T : Printable` in
    /// `Array(T)`): each owner parameter, and a parameter holding the
    /// constraints. Callers must satisfy them; the body may rely on them.
    pub requires: BTreeMap<FuncId, Vec<(ParamId, ParamId)>>,
    /// Functions with a splat parameter (`*parts : String`), by its index:
    /// the parameter is an `Array`, and a call gathers the positional
    /// arguments from there into one.
    pub splats: BTreeMap<FuncId, usize>,
    /// Every file `embed` and `embed_text` put into the program, by id.
    pub embeds: Vec<crate::Embedded>,
    /// The contract clauses each function declares, as written (SPEC §3,
    /// "Contracts"): checked again in each method that inherits them.
    pub contracts: BTreeMap<FuncId, Vec<rain_syntax::ast::Expr>>,
    /// What each method inherits its contract from: the parent class's
    /// method it overrides, and the interface methods it implements.
    pub contract_parents: BTreeMap<FuncId, Vec<FuncId>>,
    /// Each type's hidden invariant method, for types whose values have
    /// an `invariant` (their own or a parent class's).
    pub invariants: BTreeMap<TypeId, FuncId>,
    /// Drops whose contracts run only in dev builds
    /// (`contracts: release: dev-only` in `rain.yml`).
    pub contracts_dev_only: std::collections::BTreeSet<usize>,
}

impl Program {
    /// A name for each function that stays the same between checks while
    /// its declaration does: `drop|Type#method/arity`, `drop|Type.new/1`,
    /// `drop|name/arity`, `drop|main`, `drop|test "name"`; a method that
    /// takes a block ends in `&` (`core|Range#step/1&`), so it doesn't share
    /// its name with the one that doesn't.
    pub fn func_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = (0..self.funcs.len())
            .map(|i| self.func_key(FuncId(i as u32)))
            .collect();
        for t in &self.tests {
            keys[t.func.0 as usize] = test_key(&self.drops[t.drop], &t.name);
        }
        if let Some(m) = self.main {
            keys[m.0 as usize] = format!("{}|main", self.drops[self.func(m).drop]);
        }
        keys
    }

    /// [`Program::func_keys`] for an ordinary function (not `main` or a test).
    pub fn func_key(&self, id: FuncId) -> String {
        let f = self.func(id);
        let drop = &self.drops[f.drop];
        let n = f.params.len();
        let amp = if f.block.is_some() { "&" } else { "" };
        match f.owner {
            Owner::Free => format!("{drop}|{}/{n}{amp}", f.name),
            Owner::Instance(t) => format!("{drop}|{}#{}/{n}{amp}", self.ty(t).name, f.name),
            Owner::Class(t) => format!("{drop}|{}.{}/{n}{amp}", self.ty(t).name, f.name),
        }
    }

    /// The type id of a primitive. Panics if the core layer wasn't loaded.
    pub fn prim(&self, p: Prim) -> Ty {
        Ty::Named(self.prims[&p])
    }

    /// `Array(t)`.
    pub fn array_of(&mut self, t: Ty) -> Ty {
        let a = self.prims[&Prim::Array];
        self.app(a, vec![t])
    }

    /// The element type, if `ty` is an `Array(T)`.
    pub fn array_elem(&self, ty: Ty) -> Option<Ty> {
        let (t, args) = self.head(ty)?;
        (self.ty(t).kind == TypeKind::Primitive(Prim::Array)).then(|| args[0])
    }

    /// The element type and size, if `ty` is a `StaticArray(T, N)`; the
    /// size is `Ty::Int` or an integer parameter.
    pub fn static_array_parts(&self, ty: Ty) -> Option<(Ty, Ty)> {
        let (t, args) = self.head(ty)?;
        (self.ty(t).kind == TypeKind::Primitive(Prim::StaticArray)).then(|| (args[0], args[1]))
    }

    /// Whether `ty` stands for an integer rather than a type: an integer
    /// argument or an integer parameter (SPEC §5).
    pub fn is_int_arg(&self, ty: Ty) -> bool {
        match ty {
            Ty::Int(_) => true,
            Ty::Param(p) => self.params[p.0 as usize].int,
            _ => false,
        }
    }

    /// The primitive a type is, if any.
    pub fn prim_of(&self, ty: Ty) -> Option<Prim> {
        match ty {
            Ty::Named(id) => match self.types[id.0 as usize].kind {
                TypeKind::Primitive(p) => Some(p),
                _ => None,
            },
            _ => None,
        }
    }

    /// The type's definition.
    pub fn ty(&self, id: TypeId) -> &TypeDef {
        &self.types[id.0 as usize]
    }

    /// The function's definition.
    pub fn func(&self, id: FuncId) -> &FuncDef {
        &self.funcs[id.0 as usize]
    }

    /// The core `Iterator(T)` interface (std/core/iterator.rn), if loaded.
    pub fn iterator_type(&self) -> Option<TypeId> {
        if let Some(t) = self.iterator_cache.get() {
            return Some(*t);
        }
        let core = self.core_drop?;
        let t = self
            .types
            .iter()
            .position(|t| t.name == "Iterator" && t.drop == core && t.kind == TypeKind::Module)
            .map(|i| TypeId(i as u32))?;
        let _ = self.iterator_cache.set(t);
        Some(t)
    }

    /// Whether type `t` is `Iterator` or includes it.
    pub fn is_iterator_type(&self, t: TypeId) -> bool {
        let Some(it) = self.iterator_type() else {
            return false;
        };
        t == it
            || self
                .ty(t)
                .includes
                .iter()
                .any(|inc| self.head(*inc).is_some_and(|(h, _)| h == it))
    }

    /// Whether values of `ty` are iterators (a type including `Iterator`).
    pub fn is_iterator(&self, ty: Ty) -> bool {
        self.head(ty).is_some_and(|(t, _)| self.is_iterator_type(t))
    }

    /// Whether a method takes `self` by value (SPEC §1.11): one named
    /// `into_...`, and every method an iterator gets
    /// from `Iterator` or writes in its place, but those ending in `!`:
    /// `it.select { ... }` and `it.to_a` use `it` up.
    pub fn takes_self(&self, f: FuncId) -> bool {
        let def = self.func(f);
        if def.name.starts_with("into_") {
            return true;
        }
        if def.name.ends_with('!') || def.name.ends_with('=') {
            return false;
        }
        let Owner::Instance(t) = def.owner else {
            return false;
        };
        let Some(it) = self.iterator_type() else {
            return false;
        };
        if t == it {
            return true;
        }
        self.is_iterator_type(t)
            && self.ty(it).methods.get(&def.name).is_some_and(|ms| {
                ms.iter()
                    .any(|m| self.func(*m).params.len() == def.params.len())
            })
    }

    /// A type's name for messages.
    /// The union of some types: nested unions are flattened, duplicates
    /// and `Never` dropped, and a single member is that member. `Error`
    /// anywhere gives `Error`.
    pub fn union_of(&mut self, tys: impl IntoIterator<Item = Ty>) -> Ty {
        let nil = self.prims.get(&Prim::Nil).copied();
        let mut members: Vec<Ty> = Vec::new();
        for t in tys {
            match t {
                Ty::Error => return Ty::Error,
                Ty::Never => {}
                Ty::Union(u) => members.extend(self.unions[u.0 as usize].iter().copied()),
                t => members.push(t),
            }
        }
        members.sort_by_key(|t| (Some(*t) == nil.map(Ty::Named), *t));
        members.dedup();
        // Every variant of one enum (and nothing else) is that enum.
        if let Some(Ty::Named(v)) = members.first()
            && let Some((e, _)) = self.ty(*v).variant_of
        {
            let all: Vec<Ty> = self.ty(e).variants.iter().map(|x| Ty::Named(*x)).collect();
            if all == members {
                return Ty::Named(e);
            }
        }
        // Every concrete subclass of an abstract class is that class (the
        // nearest such ancestor).
        if let Some(Ty::Named(c)) = members.first()
            && self.ty(*c).class
        {
            let mut a = self.ty(*c).parent;
            while let Some(x) = a {
                let all: Vec<Ty> = self.subclasses(x).into_iter().map(Ty::Named).collect();
                if all == members {
                    return Ty::Named(x);
                }
                a = self.ty(x).parent;
            }
        }
        match members.len() {
            0 => Ty::Never,
            1 => members[0],
            _ => {
                if let Some(&id) = self.union_ids.get(&members) {
                    return Ty::Union(id);
                }
                let id = UnionId(self.unions.len() as u32);
                self.unions.push(members.clone());
                self.union_ids.insert(members, id);
                Ty::Union(id)
            }
        }
    }

    /// A union's members, an enum's variants, an abstract class's concrete
    /// subclasses, or the type itself.
    pub fn union_members(&self, ty: Ty) -> Vec<Ty> {
        match ty {
            Ty::Union(u) => self.unions[u.0 as usize].clone(),
            Ty::Named(t) if self.ty(t).kind == TypeKind::Enum => {
                self.ty(t).variants.iter().map(|v| Ty::Named(*v)).collect()
            }
            Ty::Named(t) if self.ty(t).is_abstract => {
                self.subclasses(t).into_iter().map(Ty::Named).collect()
            }
            t => vec![t],
        }
    }

    /// Whether values of this type are one of several members: a union, an
    /// enum, or an abstract class.
    pub fn is_union(&self, ty: Ty) -> bool {
        match ty {
            Ty::Union(_) => true,
            Ty::Named(t) => self.ty(t).kind == TypeKind::Enum || self.ty(t).is_abstract,
            _ => false,
        }
    }

    /// The generic instance `t(args)`, interned.
    pub fn app(&mut self, t: TypeId, args: Vec<Ty>) -> Ty {
        if args.contains(&Ty::Error) {
            return Ty::Error;
        }
        let key = (t, args);
        if let Some(&id) = self.app_ids.get(&key) {
            return Ty::App(id);
        }
        let id = AppId(self.apps.len() as u32);
        self.apps.push(key.clone());
        self.app_ids.insert(key, id);
        Ty::App(id)
    }

    /// The generic parameters a function's code can mention: its owner's
    /// (a generic struct's, or an interface's `Self` and its own), then
    /// its `forall`s.
    pub fn generic_params(&self, f: FuncId) -> Vec<ParamId> {
        let def = self.func(f);
        let mut out = match def.owner {
            Owner::Instance(t) | Owner::Class(t) => {
                let td = self.ty(t);
                let mut v: Vec<ParamId> = td.self_param.into_iter().collect();
                v.extend(td.params.iter().copied());
                v
            }
            Owner::Free => Vec::new(),
        };
        out.extend(def.type_params.iter().copied());
        out
    }

    /// The named type a type is, with its generic arguments (`Box(Int64)`
    /// is `Box` with `[Int64]`).
    pub fn head(&self, ty: Ty) -> Option<(TypeId, Vec<Ty>)> {
        match ty {
            Ty::Named(t) => Some((t, Vec::new())),
            Ty::App(a) => Some(self.apps[a.0 as usize].clone()),
            _ => None,
        }
    }

    /// The proc type a value of `t` would be: `t` itself, or the one proc type among a union's
    /// members (`(A -> B)?`).
    pub fn proc_parts(&self, t: Ty) -> Option<ProcTy> {
        if let Ty::Proc(p) = t {
            return Some(self.procs[p.0 as usize].clone());
        }
        if !self.is_union(t) {
            return None;
        }
        let procs: Vec<ProcId> = self
            .union_members(t)
            .into_iter()
            .filter_map(|m| match m {
                Ty::Proc(p) => Some(p),
                _ => None,
            })
            .collect();
        match procs[..] {
            [p] => Some(self.procs[p.0 as usize].clone()),
            _ => None,
        }
    }

    /// The parameters of `fid` a block given to a call could be the proc
    /// for (SPEC §8): its proc (or nilable proc) parameters that `filled`
    /// doesn't cover, those without a default and those with one, by
    /// index. A type's generated `new` called from outside the type
    /// leaves out fields that can't be set from outside.
    pub fn block_candidates(
        &self,
        fid: FuncId,
        filled: &dyn Fn(usize) -> bool,
        outside_ctor: bool,
        same_drop: bool,
    ) -> (Vec<usize>, Vec<usize>) {
        let f = self.func(fid);
        let mut required = Vec::new();
        let mut optional = Vec::new();
        for (i, p) in f.params.iter().enumerate() {
            if filled(i) || self.proc_parts(p.ty).is_none() {
                continue;
            }
            if outside_ctor
                && let FuncBody::Constructor(t) = f.body
                && !self.ty(t).fields[i].settable_from_outside(same_drop)
            {
                continue;
            }
            if p.default.is_none() {
                required.push(i);
            } else {
                optional.push(i);
            }
        }
        (required, optional)
    }

    /// The one parameter a block would fill when given to a call of `fid`
    /// with no other arguments, if there is one (a method that yields
    /// takes the block for its `yield` instead): `handler` for
    /// `Http::Server.new`. For `rain context` and `rain doc --brief`,
    /// which note that the method keeps the block.
    pub fn kept_block_param(&self, fid: FuncId) -> Option<&str> {
        let f = self.func(fid);
        if f.block.is_some() {
            return None;
        }
        let (required, optional) = self.block_candidates(fid, &|_| false, true, false);
        let i = match (&required[..], &optional[..]) {
            ([i], _) | ([], [i]) => *i,
            _ => return None,
        };
        Some(f.params[i].name.as_str())
    }
    /// A proc type, interned.
    pub fn proc_of(&mut self, key: ProcTy) -> Ty {
        if key.types().any(|t| *t == Ty::Error) {
            return Ty::Error;
        }
        if let Some(&id) = self.proc_ids.get(&key) {
            return Ty::Proc(id);
        }
        let id = ProcId(self.procs.len() as u32);
        self.procs.push(key.clone());
        self.proc_ids.insert(key, id);
        Ty::Proc(id)
    }

    /// Replaces generic parameters by the types `map` gives them.
    pub fn subst(&mut self, ty: Ty, map: &BTreeMap<ParamId, Ty>) -> Ty {
        if map.is_empty() {
            return ty;
        }
        match ty {
            Ty::Param(p) => map.get(&p).copied().unwrap_or(ty),
            Ty::App(a) => {
                let (t, args) = self.apps[a.0 as usize].clone();
                let args = args.into_iter().map(|x| self.subst(x, map)).collect();
                self.app(t, args)
            }
            Ty::Union(_) => {
                let ms: Vec<Ty> = self
                    .union_members(ty)
                    .into_iter()
                    .map(|x| self.subst(x, map))
                    .collect();
                self.union_of(ms)
            }
            Ty::Proc(p) => {
                let t = self.procs[p.0 as usize].clone();
                let t = t.map(|x| self.subst(x, map));
                self.proc_of(t)
            }
            other => other,
        }
    }

    /// Whether a type mentions any generic parameter.
    pub fn has_params(&self, ty: Ty) -> bool {
        match ty {
            Ty::Param(_) => true,
            Ty::App(a) => self.apps[a.0 as usize]
                .1
                .iter()
                .any(|x| self.has_params(*x)),
            Ty::Union(u) => self.unions[u.0 as usize]
                .iter()
                .any(|x| self.has_params(*x)),
            Ty::Proc(p) => {
                let t = &self.procs[p.0 as usize];
                t.types().any(|x| self.has_params(*x))
            }
            _ => false,
        }
    }

    /// Whether `ty` is or contains `part`.
    pub fn mentions(&self, ty: Ty, part: Ty) -> bool {
        if ty == part {
            return true;
        }
        match ty {
            Ty::App(a) => self.apps[a.0 as usize]
                .1
                .iter()
                .any(|x| self.mentions(*x, part)),
            Ty::Union(u) => self.unions[u.0 as usize]
                .iter()
                .any(|x| self.mentions(*x, part)),
            Ty::Proc(p) => {
                let t = &self.procs[p.0 as usize];
                t.types().any(|x| self.mentions(*x, part))
            }
            _ => false,
        }
    }

    /// The interface a value type is (`Shape`, `Container(Int64)`), if it's
    /// one; an abstract class counts, since its values are its subclasses'.
    pub fn interface_of(&self, ty: Ty) -> Option<TypeId> {
        let (t, _) = self.head(ty)?;
        (self.ty(t).kind == TypeKind::Module || self.ty(t).is_abstract).then_some(t)
    }

    /// Whether a type is an abstract class.
    pub fn is_abstract_class(&self, ty: Ty) -> bool {
        matches!(ty, Ty::Named(t) if self.ty(t).is_abstract)
    }

    /// The concrete classes that inherit from `t`, directly or not, in
    /// declaration order (all in `t`'s drop, SPEC §3).
    pub fn subclasses(&self, t: TypeId) -> Vec<TypeId> {
        (0..self.types.len() as u32)
            .map(TypeId)
            .filter(|c| {
                let cd = self.ty(*c);
                if cd.is_abstract || !cd.class {
                    return false;
                }
                let mut a = cd.parent;
                while let Some(x) = a {
                    if x == t {
                        return true;
                    }
                    a = self.ty(x).parent;
                }
                false
            })
            .collect()
    }

    /// Whether every member of `a` is a member of `b`.
    pub fn is_subtype(&self, a: Ty, b: Ty) -> bool {
        let bm = self.flat_members(b);
        self.flat_members(a).iter().all(|t| bm.contains(t))
    }

    /// A type's members with every enum among them expanded to its
    /// variants: what values of it can be.
    pub fn flat_members(&self, ty: Ty) -> Vec<Ty> {
        let mut out = Vec::new();
        for m in self.union_members(ty) {
            let several = match m {
                Ty::Named(t) => self.ty(t).kind == TypeKind::Enum || self.ty(t).is_abstract,
                _ => false,
            };
            if several && m != ty {
                out.extend(self.union_members(m));
            } else {
                out.push(m);
            }
        }
        out
    }

    /// Whether a type is nilable: a union with `Nil` among its members.
    pub fn is_nilable(&self, ty: Ty) -> bool {
        matches!(ty, Ty::Union(_)) && self.union_members(ty).contains(&self.prim(Prim::Nil))
    }

    /// The enum this type is, if it's one.
    pub fn enum_of(&self, ty: Ty) -> Option<TypeId> {
        match ty {
            Ty::Named(t) if self.ty(t).kind == TypeKind::Enum => Some(t),
            _ => None,
        }
    }

    /// A type as Rain source writes it: `Int64`, `String?`, `Int64 | String`.
    pub fn ty_name(&self, ty: Ty) -> String {
        self.ty_name_from(ty, None)
    }

    /// Type `id`'s name as code in drop `from` writes it: a type of
    /// another drop (not the core library) gets that drop's namespace
    /// (`Json::Any`) unless its name already starts with it.
    pub fn qualified_name(&self, id: TypeId, from: usize) -> String {
        let td = self.ty(id);
        let Some(ns) = self.namespaces.get(td.drop) else {
            return td.name.clone();
        };
        if td.drop == from
            || Some(td.drop) == self.core_drop
            || td.name == *ns
            || td.name.starts_with(&format!("{ns}::"))
        {
            td.name.clone()
        } else {
            format!("{ns}::{}", td.name)
        }
    }

    /// A proc's or a block's type as written: `(A, mut B) -> C`, with
    /// types named as [`Program::ty_name_from`] does.
    pub fn proc_name(&self, params: &[Ty], muts: &[bool], ret: Ty, from: Option<usize>) -> String {
        let args: Vec<String> = params
            .iter()
            .zip(muts)
            .map(|(t, m)| {
                format!(
                    "{}{}",
                    if *m { "mut " } else { "" },
                    self.ty_name_from(*t, from)
                )
            })
            .collect();
        let ret = self.ty_name_from(ret, from);
        if args.len() == 1 && !matches!(params[0], Ty::Proc(_) | Ty::Union(_)) {
            format!("{} -> {ret}", args[0])
        } else {
            format!("({}) -> {ret}", args.join(", "))
        }
    }

    /// [`Program::ty_name`], with types named as drop `from` writes them
    /// ([`Program::qualified_name`]) when given.
    pub fn ty_name_from(&self, ty: Ty, from: Option<usize>) -> String {
        let name = |id: TypeId| match from {
            Some(d) => self.qualified_name(id, d),
            None => self.ty(id).name.clone(),
        };
        match ty {
            Ty::Named(id) => name(id),
            Ty::Param(p) => self.params[p.0 as usize].name.clone(),
            Ty::App(a) => {
                let (t, args) = &self.apps[a.0 as usize];
                let def = self.ty(*t);
                // Tuples as written: `{Int64, String}`.
                if Some(def.drop) == self.core_drop && def.name == format!("Tuple{}", args.len()) {
                    return format!(
                        "{{{}}}",
                        args.iter()
                            .map(|x| self.ty_name_from(*x, from))
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
                format!(
                    "{}({})",
                    name(*t),
                    args.iter()
                        .map(|x| self.ty_name_from(*x, from))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            Ty::Union(u) => {
                let m = &self.unions[u.0 as usize];
                let nil = self.prim(Prim::Nil);
                if m.len() == 2 && m[1] == nil {
                    format!("{}?", self.ty_name_from(m[0], from))
                } else {
                    m.iter()
                        .map(|t| self.ty_name_from(*t, from))
                        .collect::<Vec<_>>()
                        .join(" | ")
                }
            }
            Ty::Proc(p) => {
                let t = &self.procs[p.0 as usize];
                self.proc_name(&t.params, &t.muts, t.ret, from)
            }
            Ty::Error => "{error}".to_string(),
            Ty::Never => "NoReturn".to_string(),
            Ty::Int(v) => v.to_string(),
        }
    }
}

/// The key of a `test` block ([`Program::func_keys`]).
pub fn test_key(drop: &str, name: &str) -> String {
    format!("{drop}|test {name:?}")
}

impl Expr {
    /// The expressions directly inside this one, in evaluation order where
    /// it has one.
    pub fn children(&self) -> Vec<&Expr> {
        use ExprKind as K;
        let mut out: Vec<&Expr> = Vec::new();
        match &self.kind {
            K::Int(_)
            | K::Float(_)
            | K::Bool(_)
            | K::Char(_)
            | K::Nil
            | K::Str(_)
            | K::Local(_)
            | K::SelfRef
            | K::Const(_)
            | K::IntParam(_)
            | K::PointerOf(_)
            | K::SizeOf(_)
            | K::Error => {}
            K::Interp(v) | K::ArrayLit(v) | K::Yield(v, _) | K::Block(v) => out.extend(v),
            K::Assign(_, e)
            | K::Convert(e)
            | K::Dyn(e)
            | K::Super(e)
            | K::ArrayPointer(e)
            | K::Wait(e)
            | K::Join(e)
            | K::Not(e)
            | K::Assert(e)
            | K::Panic(e) => out.push(e),
            K::Field { recv, .. } => out.push(recv),
            K::SetField { recv, value, .. } => {
                out.push(recv);
                out.push(value);
            }
            K::Call {
                recv, args, block, ..
            } => {
                out.extend(recv.as_deref());
                out.extend(args.iter().flatten());
                if let Some(b) = block {
                    out.push(&b.body);
                }
            }
            K::Puts(e) | K::Return(e) => out.extend(e.as_deref()),
            K::AssertEq {
                cond,
                actual,
                expected,
                ..
            } => {
                out.push(cond);
                out.push(actual);
                out.push(expected);
            }
            K::Proc { body, .. } | K::Detach { body, .. } => out.push(body),
            K::Arena { arena, body } => {
                out.extend(arena.as_deref());
                out.push(body);
            }
            K::Scope { timeout, body, .. } => {
                out.extend(timeout.as_deref());
                out.push(body);
            }
            K::Spawn { args, body, .. } => {
                out.extend(args);
                out.push(body);
            }
            K::ParMap { array, body, .. } => {
                out.push(array);
                out.push(body);
            }
            K::ProcCall { recv, args, .. } => {
                out.push(recv);
                out.extend(args);
            }
            K::IsMember { value, .. } => out.push(value),
            K::If { cond, then, els } => {
                out.push(cond);
                out.push(then);
                out.extend(els.as_deref());
            }
            K::While { cond, body } => {
                out.push(cond);
                out.push(body);
            }
            K::And(a, b) | K::Or(a, b) => {
                out.push(a);
                out.push(b);
            }
            K::Break { value, .. } | K::Next { value, .. } => out.extend(value.as_deref()),
        }
        out
    }

    /// [`Expr::children`], for changing them: the clone lint (L0010)
    /// takes `.clone`s out of a copy of a body.
    pub fn children_mut(&mut self) -> Vec<&mut Expr> {
        use ExprKind as K;
        let mut out: Vec<&mut Expr> = Vec::new();
        match &mut self.kind {
            K::Int(_)
            | K::Float(_)
            | K::Bool(_)
            | K::Char(_)
            | K::Nil
            | K::Str(_)
            | K::Local(_)
            | K::SelfRef
            | K::Const(_)
            | K::IntParam(_)
            | K::PointerOf(_)
            | K::SizeOf(_)
            | K::Error => {}
            K::Interp(v) | K::ArrayLit(v) | K::Yield(v, _) | K::Block(v) => out.extend(v),
            K::Assign(_, e)
            | K::Convert(e)
            | K::Dyn(e)
            | K::Super(e)
            | K::ArrayPointer(e)
            | K::Wait(e)
            | K::Join(e)
            | K::Not(e)
            | K::Assert(e)
            | K::Panic(e) => out.push(e),
            K::Field { recv, .. } => out.push(recv),
            K::SetField { recv, value, .. } => {
                out.push(recv);
                out.push(value);
            }
            K::Call {
                recv, args, block, ..
            } => {
                out.extend(recv.as_deref_mut());
                out.extend(args.iter_mut().flatten());
                if let Some(b) = block {
                    out.push(&mut b.body);
                }
            }
            K::Puts(e) | K::Return(e) => out.extend(e.as_deref_mut()),
            K::AssertEq {
                cond,
                actual,
                expected,
                ..
            } => {
                out.push(cond);
                out.push(actual);
                out.push(expected);
            }
            K::Proc { body, .. } | K::Detach { body, .. } => out.push(body),
            K::Arena { arena, body } => {
                out.extend(arena.as_deref_mut());
                out.push(body);
            }
            K::Scope { timeout, body, .. } => {
                out.extend(timeout.as_deref_mut());
                out.push(body);
            }
            K::Spawn { args, body, .. } => {
                out.extend(args);
                out.push(body);
            }
            K::ParMap { array, body, .. } => {
                out.push(array);
                out.push(body);
            }
            K::ProcCall { recv, args, .. } => {
                out.push(recv);
                out.extend(args);
            }
            K::IsMember { value, .. } => out.push(value),
            K::If { cond, then, els } => {
                out.push(cond);
                out.push(then);
                out.extend(els.as_deref_mut());
            }
            K::While { cond, body } => {
                out.push(cond);
                out.push(body);
            }
            K::And(a, b) | K::Or(a, b) => {
                out.push(a);
                out.push(b);
            }
            K::Break { value, .. } | K::Next { value, .. } => out.extend(value.as_deref_mut()),
        }
        out
    }

    /// Calls `f` on each expression directly inside this one.
    pub fn for_each_child_mut(&mut self, f: &mut dyn FnMut(&mut Expr)) {
        use ExprKind as K;
        match &mut self.kind {
            K::Int(_)
            | K::Float(_)
            | K::Bool(_)
            | K::Char(_)
            | K::Nil
            | K::Str(_)
            | K::Local(_)
            | K::SelfRef
            | K::Const(_)
            | K::IntParam(_)
            | K::PointerOf(_)
            | K::SizeOf(_)
            | K::Error => {}
            K::Interp(v) | K::ArrayLit(v) | K::Yield(v, _) | K::Block(v) => {
                v.iter_mut().for_each(f)
            }
            K::Assign(_, e)
            | K::Convert(e)
            | K::Dyn(e)
            | K::Super(e)
            | K::ArrayPointer(e)
            | K::Wait(e)
            | K::Join(e)
            | K::Not(e)
            | K::Assert(e)
            | K::Panic(e) => f(e),
            K::Field { recv, .. } => f(recv),
            K::SetField { recv, value, .. } => {
                f(recv);
                f(value);
            }
            K::Call {
                recv, args, block, ..
            } => {
                if let Some(r) = recv {
                    f(r);
                }
                args.iter_mut().flatten().for_each(&mut *f);
                if let Some(b) = block {
                    f(&mut b.body);
                }
            }
            K::Puts(e) | K::Return(e) => {
                if let Some(e) = e {
                    f(e);
                }
            }
            K::AssertEq {
                cond,
                actual,
                expected,
                ..
            } => {
                f(cond);
                f(actual);
                f(expected);
            }
            K::Proc { body, .. } | K::Detach { body, .. } => f(body),
            K::Arena { arena, body } => {
                if let Some(a) = arena {
                    f(a);
                }
                f(body);
            }
            K::Scope { timeout, body, .. } => {
                if let Some(t) = timeout {
                    f(t);
                }
                f(body);
            }
            K::Spawn { args, body, .. } => {
                args.iter_mut().for_each(&mut *f);
                f(body);
            }
            K::ParMap { array, body, .. } => {
                f(array);
                f(body);
            }
            K::ProcCall { recv, args, .. } => {
                f(recv);
                args.iter_mut().for_each(&mut *f);
            }
            K::IsMember { value, .. } => f(value),
            K::If { cond, then, els } => {
                f(cond);
                f(then);
                if let Some(e) = els {
                    f(e);
                }
            }
            K::While { cond, body } => {
                f(cond);
                f(body);
            }
            K::And(a, b) | K::Or(a, b) => {
                f(a);
                f(b);
            }
            K::Break { value, .. } | K::Next { value, .. } => {
                if let Some(v) = value {
                    f(v);
                }
            }
        }
    }

    /// Every function this expression calls directly, in order.
    pub fn calls(&self, out: &mut Vec<FuncId>) {
        if let ExprKind::Call { func, .. } = &self.kind {
            out.push(*func);
        }
        for c in self.children() {
            c.calls(out);
        }
    }
}
