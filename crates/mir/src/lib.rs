//! MIR: functions as basic blocks over explicit places.
//!
//! Lowered from the checked program ([`lower::lower`]), checked for
//! ownership ([`borrowck::check`]), then run by the interpreter (dev mode)
//! and, from M5, compiled by LLVM. Both backends see exactly this, so dev
//! mode and release behave the same.
//!
//! - A [`Place`] is a local plus a field path (`p.pos.x`).
//! - Every use of a place says what it does: [`Operand::Copy`],
//!   [`Operand::Move`], [`Operand::Ref`] (read-only borrow) or
//!   [`Operand::RefMut`] (exclusive borrow). Borrows last only for the
//!   statement that makes them (SPEC §1).
//! - Calls are statements, not terminators. A panic does unwind its fiber
//!   (SPEC §7), but the backend adds the unwind edges itself: every call
//!   in a function that owns something goes to one landing pad that drops
//!   all of it, which the drop flags below make right at any call.
//! - [`Statement::Drop`] runs `finalize` and frees owned memory (a
//!   `String`'s bytes); it skips places whose value was moved away or never
//!   assigned, which serves as the drop flag.

pub mod borrowck;
pub mod clones;
pub mod hotswap;
pub mod layout;
pub mod lower;
mod print;
pub mod proven;
mod stored;

pub use print::print_fn;

use rain_diagnostics::Span;

/// Index of a function in [`Program::funcs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FnId(pub u32);

/// Index of a local in a function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Local(pub u32);

/// Index of a basic block in a function.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// Primitive kinds the backends implement directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
}

impl Prim {
    /// An integer type's width in bits and whether it's signed.
    pub fn int_bits(self) -> Option<(u32, bool)> {
        Some(match self {
            Prim::Int8 => (8, true),
            Prim::Int16 => (16, true),
            Prim::Int32 => (32, true),
            Prim::Int64 => (64, true),
            Prim::UInt8 => (8, false),
            Prim::UInt16 => (16, false),
            Prim::UInt32 => (32, false),
            Prim::UInt64 => (64, false),
            _ => return None,
        })
    }

    /// The integer type of this width and signedness.
    pub fn int_of(bits: u32, signed: bool) -> Prim {
        match (bits, signed) {
            (8, true) => Prim::Int8,
            (16, true) => Prim::Int16,
            (32, true) => Prim::Int32,
            (64, true) => Prim::Int64,
            (8, false) => Prim::UInt8,
            (16, false) => Prim::UInt16,
            (32, false) => Prim::UInt32,
            _ => Prim::UInt64,
        }
    }

    /// The range of an integer type.
    pub fn int_range(self) -> Option<(i128, i128)> {
        let (bits, signed) = self.int_bits()?;
        Some(if signed {
            (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
        } else {
            (0, (1i128 << bits) - 1)
        })
    }

    /// Name as written in Rain.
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
        }
    }
}

/// A value's type, as far as the backends care.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    /// A primitive.
    Prim(Prim),
    /// A struct, by index into [`Program::structs`].
    Struct(u32),
    /// A union: a tag saying which member it holds, and that member. The
    /// members are in one canonical order (`Nil` last), whatever code built
    /// it, and the same in every program: by drop and type name, not by
    /// type id, so a library's objects agree with every program they're
    /// linked into. Member `i` is reached like field `i` of a struct, once known to
    /// be there.
    Union(Vec<Ty>),
    /// `Array(T)`: a growable buffer of owned elements.
    Array(Box<Ty>),
    /// A generic parameter, only in the check-only copy of a generic
    /// function (see [`Function::check_only`]): treated as moved, not
    /// copied, and as needing a drop, the strictest assumption.
    Param(u32),
    /// `Shared(T)`: a handle to a reference-counted control block holding
    /// the value (strong count, weak count, borrow flag, value).
    Shared(Box<Ty>),
    /// `Weak(T)`: a handle to the same block that doesn't keep the value.
    Weak(Box<Ty>),
    /// An explicit `Arena`: memory that `use` blocks allocate in.
    Arena,
    /// `Atomic(T)` of an `Int32`, `Int64` or `Bool`: the value, changed
    /// only atomically, never copied.
    Atomic(Box<Ty>),
    /// A borrow of a `Shared` value, held for the rest of the statement;
    /// dropping it releases the borrow (see [`Rvalue::Guard`]).
    Guard,
    /// A value of an interface, by index into [`Program::dyns`]: a pointer
    /// to some type's value and that type's [`VTable`]. Built by
    /// [`Rvalue::Dyn`]; owns a heap box, unless it's a lent temporary.
    Dyn(u32),
    /// `Fiber(T)`: a handle to a spawned fiber, which holds its value of
    /// type `T` once it finishes (see [`Rvalue::Spawn`]).
    Fiber(Box<Ty>),
    /// A running scope (the `s` of `scope do |s|`), made by
    /// [`Statement::ScopeEnter`].
    Scope,
    /// A `Lock` (std/os/channel.rn): a mutex, changed through a read-only
    /// borrow.
    Lock,
    /// `T*`: a raw pointer to a C value (`Nil` for `Void*`).
    Ptr(Box<Ty>),
    /// `StaticArray(T, N)`: `N` elements stored inline (SPEC §4). The size
    /// is `None` only in a check-only copy of code generic over it. Its
    /// elements are reached like an `Array`'s, by [`INDEX`] steps.
    StaticArray(Box<Ty>, Option<u64>),
}

/// An interface used as a value type.
#[derive(Clone, Debug)]
pub struct DynDef {
    /// The interface's name, e.g. `Shape`.
    pub name: String,
    /// Its abstract methods, in a fixed order: what a [`VTable`] holds.
    pub slots: Vec<DynSlot>,
}

/// An abstract method callable through an interface value.
#[derive(Clone, Debug)]
pub struct DynSlot {
    /// The method's name.
    pub name: String,
    /// How it takes `self`.
    pub self_kind: ParamKind,
    /// Its other parameters.
    pub params: Vec<(Ty, ParamKind)>,
    /// What it returns.
    pub ret: Ty,
}

/// One type's implementation of an interface.
#[derive(Clone, Debug)]
pub struct VTable {
    /// The interface ([`Program::dyns`]).
    pub dyn_: u32,
    /// The type.
    pub ty: Ty,
    /// The type's method for each of the interface's slots.
    pub methods: Vec<FnId>,
}

/// A struct's layout.
#[derive(Clone, Debug)]
pub struct StructDef {
    /// Full name.
    pub name: String,
    /// Field names and types, in order.
    pub fields: Vec<(String, Ty)>,
    /// Copied rather than moved.
    pub is_copy: bool,
    /// Its `finalize` method, if any.
    pub finalize: Option<FnId>,
    /// It has `finalize` or a field (recursively) needs dropping: a
    /// `String` or a struct that needs it. Dropping it runs code.
    pub needs_drop: bool,
    /// A class: values are pointers to a heap object they own (SPEC §3).
    /// Places reach its fields through the pointer.
    pub heap: bool,
}

/// How a parameter is passed (SPEC §1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParamKind {
    /// Borrowed read-only.
    Read,
    /// Borrowed for writing (`mut`, or `self` of a method that may change it).
    Mut,
    /// Owned (`own`, or `self` of an `into_` method).
    Own,
}

/// What a local is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalKind {
    /// A variable in the source.
    Var,
    /// A compiler temporary.
    Temp,
    /// The temporary holding a function's return value.
    Return,
    /// A constant's value, lent for the expression that reads it (SPEC
    /// §1.9): never moved out of, changed or dropped. Named after the
    /// constant.
    Lent,
    /// A parameter.
    Param(ParamKind),
    /// The receiver of an instance method.
    SelfParam(ParamKind),
}

/// A local variable or temporary.
#[derive(Clone, Debug)]
pub struct LocalDecl {
    /// Source name, for messages and panic reports; `None` for temporaries.
    pub name: Option<String>,
    /// Where a named local or parameter is declared; for a name lent by an
    /// assignment (`a = names[0]`), where the value it names was read.
    pub span: Option<Span>,
    /// For a `Lent` local holding an array element: the array it was lent
    /// from, which can't change while the local is still used (E0313).
    pub source: Option<Place>,
    /// A name first assigned in a condition (`if a = x`, or inside `&&` or
    /// `||`): it has a value only where that part of the condition ran,
    /// which E0302 explains (SPEC §4).
    pub binding: bool,
    /// Type.
    pub ty: Ty,
    /// What it is.
    pub kind: LocalKind,
}

/// A step in [`Place::fields`] that is an array element: its index is the
/// next local in [`Place::indices`].
pub const INDEX: u32 = u32::MAX;

/// A step in [`Place::fields`] into the value a `Shared` handle points at.
pub const DEREF: u32 = u32::MAX - 1;

/// A memory location: a local and a path of field indices (and array
/// elements, [`INDEX`]).
#[derive(Clone, Debug)]
pub struct Place {
    /// The local.
    pub local: Local,
    /// Field indices from the outside in; [`INDEX`] for an array element.
    pub fields: Vec<u32>,
    /// The `Int64` locals holding each [`INDEX`] step's index, in order.
    /// Bounds are checked by a [`Statement::CheckIndex`] before the place
    /// is used.
    pub indices: Vec<Local>,
    /// Reached through a generated getter, which only lends it (SPEC §1.7).
    pub lent: bool,
    /// For a lent place: whether it may be changed (a `property`, which also
    /// has a setter) rather than only read (a `getter`).
    pub writable: bool,
    /// Named by a `case ... in` pattern binding, which lends part of the
    /// matched value (for messages).
    pub pattern: bool,
    /// Named by a block's or a proc's parameter that's lent `mut`.
    pub hand: Option<Hand>,
}

/// How a place named by a block's `mut` parameter was handed to the block
/// (SPEC §8).
#[derive(Clone, Copy, Debug)]
pub struct Hand {
    /// The [`Statement::HandOut`] that lent it. `None` for a parameter of a
    /// proc, or of a block none of whose parameters is written `mut`.
    pub out: Option<u32>,
    /// Which of the block's parameters it is.
    pub param: u32,
    /// How many of the place's fields the parameter itself has; the rest
    /// are fields of it.
    pub depth: u32,
    /// Lent `mut` but not written so: the block only reads it. Where the
    /// parameter is.
    pub offered: Option<Span>,
}

impl PartialEq for Place {
    fn eq(&self, other: &Place) -> bool {
        self.local == other.local && self.fields == other.fields
    }
}

impl Place {
    /// The whole local.
    pub fn local(l: Local) -> Place {
        Place {
            local: l,
            fields: Vec::new(),
            indices: Vec::new(),
            lent: false,
            writable: false,
            pattern: false,
            hand: None,
        }
    }

    /// This place's field `i`.
    pub fn field(&self, i: u32) -> Place {
        let mut p = self.clone();
        p.fields.push(i);
        p
    }

    /// The element of the array at this place whose index is in `index`.
    pub fn index(&self, index: Local) -> Place {
        let mut p = self.clone();
        p.fields.push(INDEX);
        p.indices.push(index);
        p
    }

    /// Whether the two places share memory: one contains the other. Any
    /// two elements of one array count as overlapping.
    pub fn overlaps(&self, other: &Place) -> bool {
        self.local == other.local && {
            let n = self.fields.len().min(other.fields.len());
            self.fields[..n] == other.fields[..n]
        }
    }
}

/// A constant.
#[derive(Clone, Debug, PartialEq)]
pub enum Const {
    /// Integer of the given type.
    Int(i128, Prim),
    /// Float of the given type (`Float32` values are exact as `f64`).
    Float(f64, Prim),
    /// Bool.
    Bool(bool),
    /// Char.
    Char(char),
    /// Nil.
    Nil,
    /// String.
    Str(String),
    /// `true` in dev builds, `false` in release builds: a `dev` contract
    /// clause runs behind it (SPEC §3, "Contracts"), so release code skips
    /// it whole.
    DevBuild,
}

/// An input to a statement.
#[derive(Clone, Debug, PartialEq)]
pub enum Operand {
    /// Copy a place of a copy type.
    Copy(Place),
    /// Move a value out of a place; the span is the expression moved.
    Move(Place, Span),
    /// Borrow a place read-only for the statement.
    Ref(Place),
    /// Borrow a place exclusively for writing, for the statement.
    RefMut(Place),
    /// A constant.
    Const(Const),
}

impl Operand {
    /// The place this operand uses, if any.
    pub fn place(&self) -> Option<&Place> {
        match self {
            Operand::Copy(p) | Operand::Move(p, _) | Operand::Ref(p) | Operand::RefMut(p) => {
                Some(p)
            }
            Operand::Const(_) => None,
        }
    }
}

/// What a function is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Callee {
    /// A function with a MIR body.
    Fn(FnId),
    /// A method implemented by the backend: `(type, method)`.
    Intrinsic(Prim, &'static str),
    /// A C function: index into [`Program::externs`].
    Extern(u32),
    /// Some function, in a check-only copy of generic code: only how the
    /// arguments are passed matters there.
    Check,
    /// An `Array` operation: `size`, `[]=`, `push!`, `pop!`, `insert!`,
    /// `delete_at!`, `clear!`. The array is the first operand.
    Array(&'static str),
    /// Slot `.1` of interface `.0`, called through the interface value
    /// that is the first operand (borrowed): the value's own method.
    Dyn(u32, u32),
    /// A `StaticArray` operation: `zeroed` (no operands: every element
    /// zero, the state a dropped value is in) and `swap!` (the array, for
    /// writing, then two indexes, each checked).
    StaticArray(&'static str),
    /// `p.call_catching(args)` (SPEC §7): slot 0 of proc interface `.0`,
    /// called as [`Callee::Dyn`] does, but a panic inside unwinds only to
    /// here; the result is a union of the proc's value and the `Panic`
    /// struct `.1`, which holds the caught panic.
    DynCatch(u32, u32),
    /// A `Shared`/`Weak` operation: `new` (the value, moved), `share` and
    /// `weak` (the handle, borrowed), `upgrade` (a `Weak`, borrowed; the
    /// result is `Shared(T)?`).
    Shared(&'static str),
    /// An `Atomic` operation: `new` (the value), or `get`, `set`, `add`,
    /// `sub`, `swap`, `compare_and_set` on the atomic (the first operand,
    /// borrowed: it changes through a read-only borrow).
    Atomic(&'static str),
    /// `Arena.new`.
    ArenaNew,
    /// `replace(mut place, value)` (SPEC §1.10): the first operand is the
    /// place (`RefMut`), the second the new value (moved in); the result is
    /// the place's old value, now owned by the caller.
    Replace,
    /// A `Scheduler` class method (SPEC §9): `sleep` (nanoseconds; whether
    /// cancelled), `current` (this fiber's id), `park` (whether
    /// cancelled), `unpark` (a fiber's id), `cancelled?`; and `join`, which
    /// waits for the fiber whose handle is borrowed and says whether it
    /// failed (its value then went to its scope).
    Sched(&'static str),
    /// A `Net` class method (std/os/net.rn): socket operations on
    /// descriptors; `wait_readable` and `wait_writable` park the fiber.
    Net(&'static str),
    /// A `Lock` operation: `new`, or `acquire` and `release` on the lock
    /// (borrowed).
    Lock(&'static str),
    /// An `Os` class method (std/os/os.rn): files, directories, the
    /// environment, clocks and standard streams; see [`OS_OPS`].
    Os(&'static str),
    /// A `Pointer` operation (std/core/pointer.rn): `null`, `null?`,
    /// `value`, `value=`, `[]`, `[]=`, `+`, `==`, `!=`, `address`; the
    /// pointer first. And `from_c` (`String.from_c`).
    Ptr(&'static str),
}

/// A C function from a `lib` block (SPEC §12). Its parameters and result
/// are numbers, `Bool` or pointers, which C passes in registers, and
/// `String` parameters (a NUL-terminated copy for the call); `Nil` as the
/// result is `void`. An argument for a pointer parameter may be a `RefMut`
/// of a local (`pointerof`) or of an `Array` (`to_unsafe`: its elements).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternFn {
    /// The C symbol.
    pub c_name: String,
    /// Parameter types.
    pub params: Vec<Ty>,
    /// Result type.
    pub ret: Ty,
    /// The `fun` declaration's name.
    pub span: Span,
}

/// A computed value.
#[derive(Clone, Debug, PartialEq)]
pub enum Rvalue {
    /// An operand.
    Use(Operand),
    /// Build a struct from field values.
    Struct(u32, Vec<Operand>),
    /// Concatenate strings.
    Concat(Vec<Operand>),
    /// `!b`.
    Not(Operand),
    /// Call a function.
    Call(Callee, Vec<Operand>),
    /// Read a constant, initializing it on first use.
    Global(u32),
    /// Build a union (the type) holding member `.1` with this value.
    Variant(Ty, u32, Operand),
    /// Whether a union value holds one of these members. A `Bool`. On an
    /// interface value (an abstract class), the members are vtables: whether
    /// the value's type is one of theirs.
    IsMember(Operand, Vec<u32>),
    /// An array literal of this element type; the values move in.
    Array(Ty, Vec<Operand>),
    /// A `StaticArray` literal: the values move in, in order (the size is
    /// the place's type's).
    StaticArray(Vec<Operand>),
    /// The element of an array (the first operand, borrowed) at an index:
    /// a shallow copy, lent (see [`LocalDecl::source`]). With `nilable`
    /// (`[]?`) the result is a union with `Nil`, nil when out of range;
    /// otherwise out of range panics (R0107). With a field, that field of
    /// the element instead (a `Hash`'s value in its entry).
    Index(Operand, Operand, bool, Option<u32>),
    /// A value as an interface value, using [`Program::vtables`]`[.0]`. A
    /// moved value goes into a new heap box the result owns; a borrowed
    /// one (`Ref`, `RefMut`) is lent, and the result, a `Lent` local with
    /// that place as its [`LocalDecl::source`], points at it.
    Dyn(u32, Operand),
    /// The value inside an interface value (the first operand, borrowed),
    /// as a lent shallow copy: what a narrowed abstract class reads.
    Inner(Operand),
    /// Borrows the value of the `Shared` handle (the operand, borrowed) for
    /// reading, or with `true` for changing; panics (R0109) if that
    /// conflicts with an active borrow. The result is a [`Ty::Guard`].
    Guard(Operand, bool),
    /// Starts a fiber in the scope (the first operand) running the function
    /// with these arguments, and returns its [`Ty::Fiber`] handle. Borrowed
    /// arguments stay borrowed until the scope's [`Statement::ScopeLeave`]:
    /// the fiber reads them in place. The `u32` is the spawn site, which
    /// [`Statement::ScopeLeave`] reports when this fiber failed.
    Spawn(Operand, FnId, Vec<Operand>, u32),
    /// Waits for the fiber whose handle is the operand (moved) to finish,
    /// and moves its value out.
    Wait(Operand),
    /// `par_map` (SPEC §9): calls the function with these arguments (its
    /// captures) and each element of the array (the last operand,
    /// borrowed), each call in its own fiber, and waits for all of them:
    /// an array of their values, in order.
    ParMap(FnId, Vec<Operand>, Operand),
}

impl Rvalue {
    /// The operands, in evaluation order.
    pub fn operands(&self) -> Vec<&Operand> {
        match self {
            Rvalue::Use(o)
            | Rvalue::Not(o)
            | Rvalue::Variant(_, _, o)
            | Rvalue::IsMember(o, _)
            | Rvalue::Inner(o)
            | Rvalue::Guard(o, _)
            | Rvalue::Wait(o)
            | Rvalue::Dyn(_, o) => {
                vec![o]
            }
            Rvalue::Spawn(s, _, os, _) => std::iter::once(s).chain(os).collect(),
            Rvalue::ParMap(_, os, a) => os.iter().chain(std::iter::once(a)).collect(),
            Rvalue::Array(_, os) | Rvalue::StaticArray(os) => os.iter().collect(),
            Rvalue::Index(a, i, _, _) => vec![a, i],
            Rvalue::Struct(_, os) | Rvalue::Concat(os) | Rvalue::Call(_, os) => os.iter().collect(),
            Rvalue::Global(_) => Vec::new(),
        }
    }

    /// The operands, in evaluation order, to change.
    pub fn operands_mut(&mut self) -> Vec<&mut Operand> {
        match self {
            Rvalue::Use(o)
            | Rvalue::Not(o)
            | Rvalue::Variant(_, _, o)
            | Rvalue::IsMember(o, _)
            | Rvalue::Inner(o)
            | Rvalue::Guard(o, _)
            | Rvalue::Wait(o)
            | Rvalue::Dyn(_, o) => {
                vec![o]
            }
            Rvalue::Spawn(s, _, os, _) => std::iter::once(s).chain(os).collect(),
            Rvalue::ParMap(_, os, a) => os.iter_mut().chain(std::iter::once(a)).collect(),
            Rvalue::Array(_, os) | Rvalue::StaticArray(os) => os.iter_mut().collect(),
            Rvalue::Index(a, i, _, _) => vec![a, i],
            Rvalue::Struct(_, os) | Rvalue::Concat(os) | Rvalue::Call(_, os) => {
                os.iter_mut().collect()
            }
            Rvalue::Global(_) => Vec::new(),
        }
    }
}

/// A statement.
#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    /// `place = rvalue`.
    Assign(Place, Rvalue),
    /// Print a string and a newline.
    Puts(Operand),
    /// Panic with R0106 unless the operand is true.
    Assert(Operand),
    /// Panic with R0112 and the operand (a `String`) as the message; the
    /// block ends with `Unreachable`.
    Panic(Operand),
    /// A contract clause (SPEC §3, "Contracts"): panic with R0115 and the
    /// message (the second operand, a `String` constant naming the clause
    /// and who broke it) unless the first is true.
    Contract(Operand, Operand),
    /// `assert_eq`: panic with R0106 unless `cond` is true, showing the
    /// actual and expected values (strings; quoted if `quote`).
    AssertEq {
        /// The comparison result.
        cond: Operand,
        /// Actual value as a string.
        actual: Operand,
        /// Expected value as a string.
        expected: Operand,
        /// Show the values in quotes.
        quote: bool,
    },
    /// Panic with R0107 unless the index (the second operand) is in range
    /// for the array (the first, borrowed). Guards an [`INDEX`] place.
    CheckIndex(Operand, Operand),
    /// Panic with R0108 unless the operand, a `Hash` slot's index, isn't
    /// negative (the key was found). Guards `Hash#[]`.
    CheckKey(Operand),
    /// Starts an arena block (SPEC §10): allocations go to a new arena, or
    /// to the explicit `Arena` the operand borrows, until `ArenaLeave`.
    ArenaEnter(Option<Operand>),
    /// Ends the innermost arena block: a new arena is released, an
    /// explicit one reset for its next use; allocation goes back to what
    /// it was before the block.
    ArenaLeave,
    /// Allocate in the arena of this depth (0: the normal heap) from here:
    /// for a value kept beyond the arena blocks deeper than that.
    AllocAt(u32),
    /// Starts a scope (SPEC §9), stored in the place (a [`Ty::Scope`]),
    /// inside the running fiber's innermost scope; with a timeout in
    /// nanoseconds (an `Int64`), after which it's cancelled; parallel
    /// (`scope(parallel: true)`) if the flag is set: its fibers are spread
    /// over the threads.
    ScopeEnter(Place, Option<Operand>, bool),
    /// Cancels the scope: its fibers' blocking calls, and the block's own,
    /// return `Cancelled` from now on.
    ScopeCancel(Operand),
    /// Waits for every fiber of the scope to finish and ends it. Sets
    /// `status` (an `Int64`): 0 if all went well, 1 if it timed out, `2 + i`
    /// if the first fiber to fail came from spawn site `i` and its value
    /// wasn't taken by `wait`; its handle then goes to `failed[i]`. Every
    /// other place of `failed` is left empty.
    ScopeLeave {
        /// The scope.
        scope: Operand,
        /// Where the outcome goes.
        status: Place,
        /// Per spawn site, where its failed fiber's handle goes.
        failed: Vec<Option<Place>>,
    },
    /// The running fiber's value is an error: it fails its scope, which
    /// cancels the others (in a spawned fiber's function, before returning).
    FiberFail,
    /// Starts a detached fiber (outside any scope) running the function
    /// with these arguments, moved in (SPEC §9).
    Detach(FnId, Vec<Operand>),
    /// Drop the value at a place if it's still there: run `finalize` (a
    /// struct's, then its fields' in order) and free what it owns. The type
    /// is the place's. Moved-out and unassigned places are skipped at run
    /// time, which serves as the drop flag.
    Drop(Place, Ty, DropReason),
    /// The end of an iterator chain's borrows (SPEC §14, "Iterators"): the
    /// operands (lent copies of what the chain borrows, and those places)
    /// are read here, so the ownership checker keeps what they're lent
    /// from unchanged until the chain is used up. Generates no code.
    Hold(Vec<Operand>),
    /// A block with a `mut` parameter starts (SPEC §8): until the
    /// [`Statement::HandBack`] with the same number, only places handed out
    /// here ([`Place::hand`]) may reach what `ops` and `lent` name.
    /// Generates no code.
    HandOut {
        /// Its number, unique in the function.
        id: u32,
        /// The method that yields, for messages.
        method: String,
        /// The block's parameters' names.
        names: Vec<String>,
        /// What the block is given: [`Operand::RefMut`] for its `mut`
        /// parameters.
        ops: Vec<Operand>,
        /// What the caller lent the method `mut`.
        lent: Vec<Place>,
    },
    /// The block ends, or is left.
    HandBack(u32),
}

impl Statement {
    /// The operands, in evaluation order.
    pub fn operands(&self) -> Vec<&Operand> {
        match self {
            Statement::Assign(_, rv) => rv.operands(),
            Statement::Puts(o)
            | Statement::Assert(o)
            | Statement::Panic(o)
            | Statement::CheckKey(o) => vec![o],
            Statement::ArenaEnter(Some(o)) => vec![o],
            Statement::ArenaEnter(None) | Statement::ArenaLeave | Statement::AllocAt(_) => {
                Vec::new()
            }
            Statement::AssertEq {
                cond,
                actual,
                expected,
                ..
            } => vec![cond, actual, expected],
            Statement::Contract(c, m) => vec![c, m],
            Statement::Drop(..) | Statement::FiberFail | Statement::HandBack(_) => Vec::new(),
            Statement::CheckIndex(a, i) => vec![a, i],
            Statement::ScopeEnter(_, t, _) => t.iter().collect(),
            Statement::ScopeCancel(o) => vec![o],
            Statement::ScopeLeave { scope, .. } => vec![scope],
            Statement::Detach(_, os) | Statement::Hold(os) | Statement::HandOut { ops: os, .. } => {
                os.iter().collect()
            }
        }
    }

    /// The operands, in evaluation order, to change.
    pub fn operands_mut(&mut self) -> Vec<&mut Operand> {
        match self {
            Statement::Assign(_, rv) => rv.operands_mut(),
            Statement::Puts(o)
            | Statement::Assert(o)
            | Statement::Panic(o)
            | Statement::CheckKey(o) => vec![o],
            Statement::ArenaEnter(Some(o)) => vec![o],
            Statement::ArenaEnter(None) | Statement::ArenaLeave | Statement::AllocAt(_) => {
                Vec::new()
            }
            Statement::AssertEq {
                cond,
                actual,
                expected,
                ..
            } => vec![cond, actual, expected],
            Statement::Contract(c, m) => vec![c, m],
            Statement::Drop(..) | Statement::FiberFail | Statement::HandBack(_) => Vec::new(),
            Statement::CheckIndex(a, i) => vec![a, i],
            Statement::ScopeEnter(_, t, _) => t.iter_mut().collect(),
            Statement::ScopeCancel(o) => vec![o],
            Statement::ScopeLeave { scope, .. } => vec![scope],
            Statement::Detach(_, os) | Statement::Hold(os) | Statement::HandOut { ops: os, .. } => {
                os.iter_mut().collect()
            }
        }
    }
}

/// Why a value is dropped, for panic reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropReason {
    /// Its owner goes away as the function returns or reaches its end.
    Exit,
    /// It is being overwritten by an assignment.
    Overwrite,
    /// It is a temporary, at the end of its statement.
    Temporary,
    /// Its arena block ends, and the arena's memory with it.
    Arena,
}

/// The label for a panic inside a drop, at the drop statement, and the
/// place to point at as well (where the variable is declared), as both
/// backends report it.
pub fn drop_labels(
    p: &Program,
    f: &Function,
    place: &Place,
    reason: DropReason,
) -> (String, Option<(Span, String)>) {
    let decl = &f.locals[place.local.0 as usize];
    let mut name = decl.name.clone();
    let mut ty = decl.ty.clone();
    for &i in &place.fields {
        let Ty::Struct(s) = ty else { break };
        let (fname, fty) = &p.structs[s as usize].fields[i as usize];
        name = name.map(|n| {
            if n == "self" {
                format!("@{fname}")
            } else {
                format!("{n}.@{fname}")
            }
        });
        ty = fty.clone();
    }
    let whole = place.fields.is_empty();
    let declared = |n: &str| {
        decl.span
            .filter(|_| whole)
            .map(|s| (s, format!("`{n}` was created here")))
    };
    match (reason, name) {
        (DropReason::Exit, Some(n)) => (
            format!("`{n}` is dropped here, as `{}` ends", f.name),
            declared(&n),
        ),
        (DropReason::Overwrite, Some(n)) => (
            format!("the old value of `{n}` is dropped here"),
            declared(&n),
        ),
        (DropReason::Arena, Some(n)) => (
            format!("`{n}` is dropped here, as its arena block ends"),
            declared(&n),
        ),
        (DropReason::Temporary, _) | (_, None) => (
            "a temporary value is dropped at the end of this statement".into(),
            None,
        ),
    }
}

/// How a block ends.
#[derive(Clone, Debug, PartialEq)]
pub enum Terminator {
    /// Jump.
    Goto(BlockId),
    /// Branch on a `Bool`.
    If(Operand, BlockId, BlockId),
    /// Return a value.
    Return(Operand),
    /// Can't be reached (after `return`/`break` in the same source block).
    Unreachable,
}

/// A basic block.
#[derive(Clone, Debug)]
pub struct Block {
    /// Statements with their source spans.
    pub stmts: Vec<(Statement, Span)>,
    /// The end.
    pub term: Terminator,
    /// Where the terminator comes from.
    pub term_span: Span,
}

/// Whether function `id` can't panic, wait, run a `finalize` or call
/// anything: it only compares, picks and combines plain values
/// (`Math.min`, a small getter). A release build leaves out the note of
/// where such a call is, which only a panic report reads.
///
/// Every caller's code depends on this, so the driver's unit pre-keys hash
/// it for each function a unit calls.
pub fn quiet(p: &Program, id: FnId) -> bool {
    let f = &p.funcs[id.0 as usize];
    !f.check_only
        && !f.skipped
        && !f.blocks.is_empty()
        && f.blocks.iter().all(|b| {
            b.stmts.iter().all(|(s, _)| match s {
                Statement::Hold(_) | Statement::HandOut { .. } | Statement::HandBack(_) => true,
                Statement::Drop(_, ty, _) => !p.needs_drop(ty),
                Statement::Assign(_, rv) => match rv {
                    Rvalue::Use(_)
                    | Rvalue::Not(_)
                    | Rvalue::Struct(..)
                    | Rvalue::Variant(..)
                    | Rvalue::IsMember(..) => true,
                    Rvalue::Call(Callee::Intrinsic(t, op), _) => quiet_op(*t, op),
                    _ => false,
                },
                _ => false,
            })
        })
}

/// Whether a number's, `Bool`'s or `Char`'s operator is plain instructions
/// that can't fail.
fn quiet_op(t: Prim, op: &str) -> bool {
    let compares = matches!(op, "==" | "!=" | "<" | "<=" | ">" | ">=" | "<=>");
    match t {
        Prim::Float32 | Prim::Float64 => compares || matches!(op, "+" | "-" | "*" | "/"),
        Prim::Bool | Prim::Char => compares,
        _ if t.int_bits().is_some() => {
            compares || matches!(op, "&" | "|" | "^" | "~" | "&+" | "&-" | "&*" | "bits")
        }
        _ => false,
    }
}

/// A function.
#[derive(Clone, Debug)]
pub struct Function {
    /// Readable name: `main`, `Point#plus`, `Point.origin`, `greet`.
    pub name: String,
    /// Linker symbol, stable across builds: the drop, the full name and the
    /// number of parameters, with other characters escaped
    /// (`rn.geometry.Point$23plus.1`).
    pub symbol: String,
    /// The number of parameters; they are the first locals (the receiver
    /// first, for instance methods).
    pub params: usize,
    /// Return type.
    pub ret: Ty,
    /// The drop it belongs to (index into [`Program::drops`]).
    pub drop: usize,
    /// A copy of generic code with its parameters left opaque, for the
    /// ownership checker only: never run or compiled. Generic code is
    /// checked once this way, where it's defined (SPEC §5).
    pub check_only: bool,
    /// An instance of generic code for particular type arguments. Not
    /// checked again (its check-only copy was), and compiled with the drop
    /// being built rather than the drop that defines it.
    pub instance: bool,
    /// A function whose body `rain check`'s cache left unchecked: no
    /// locals or blocks, never checked, run or compiled.
    pub skipped: bool,
    /// For a proc's or spawned block's body: the function whose code made
    /// it, and which of that function's procs and spawned blocks it is, in
    /// order. Gives it a name that survives edits elsewhere (`rain dev`'s
    /// hot swap matches functions by it).
    pub parent: Option<(FnId, u32)>,
    /// Locals.
    pub locals: Vec<LocalDecl>,
    /// Blocks; block 0 is the entry.
    pub blocks: Vec<Block>,
    /// Declaration, for stack traces.
    pub span: Span,
}

pub use rain_hir::Embedded;

/// A proc made in some function, for the ownership checker's messages:
/// where it's made (the span its captures move at), its environment
/// struct, and what keeps it.
#[derive(Clone, Debug)]
pub struct ProcNote {
    /// The proc's span: its `->` literal, or the block given to the call.
    pub span: Span,
    /// Its environment struct (index into [`Program::structs`]).
    pub env_struct: u32,
    /// What keeps it, when that's known.
    pub kept_by: Option<rain_hir::KeptBy>,
    /// For `rain fix`: how to copy what it captures instead.
    pub copy_fix: Option<rain_hir::CopyFix>,
}

/// A lowered program.
#[derive(Clone, Debug, Default)]
pub struct Program {
    /// Functions.
    pub funcs: Vec<Function>,
    /// Every proc made, for messages ([`ProcNote`]).
    pub proc_notes: Vec<ProcNote>,
    /// Struct layouts.
    pub structs: Vec<StructDef>,
    /// Constants: name and the function computing the value.
    pub globals: Vec<(String, FnId)>,
    /// The entry point.
    pub main: Option<FnId>,
    /// Tests: name, function, drop index, source.
    pub tests: Vec<(String, FnId, usize, Span)>,
    /// For each property test: the function that prints its inputs.
    pub test_describe: Vec<(FnId, FnId)>,
    /// C functions called through `lib` blocks.
    pub externs: Vec<ExternFn>,
    /// C libraries to link (`@[Link("m")]` is `m`).
    pub links: Vec<String>,
    /// Each `ldflags:` string of `@[Link(...)]` (words separated by
    /// spaces); dev mode also looks for the libraries in their `-L`
    /// directories.
    pub link_flags: Vec<String>,
    /// Each `@[Link]` annotation: its drop, where it is and the library
    /// (each uses `ffi`).
    pub link_uses: Vec<(usize, rain_diagnostics::Span, String)>,
    /// Where a lent `String` (or a constant) is kept, so a copy of it is
    /// made (SPEC §1): `rain audit --copies` lists them. With the name, for
    /// one a proc or a detached fiber captures there.
    pub copies: std::collections::BTreeMap<rain_diagnostics::Span, Option<String>>,
    /// `@[Export]` functions and their C names (SPEC §12).
    pub exports: Vec<(FnId, String)>,
    /// The drops the program is made of; index 0 is the one being built.
    pub drops: Vec<DropInfo>,
    /// Problems found while lowering (values escaping an arena, E0701).
    pub diags: Vec<rain_diagnostics::Diagnostic>,
    /// The functions whose lowering found one of [`Program::diags`]
    /// (counting one already reported at the same place).
    pub diag_fns: Vec<FnId>,
    /// Per function, the HIR function whose code it was lowered from: its
    /// own body, a check-only copy or an instance of it, or a proc or
    /// spawned block written in it. `None` for constants' initializers.
    /// `rain check`'s cache keeps ownership results by it.
    pub origins: Vec<Option<rain_hir::FuncId>>,
    /// Generic functions compiled for some type arguments whose bodies
    /// `rain check`'s cache left out ([`rain_hir::FuncBody::Missing`]):
    /// their instances are stubs, so the program isn't what a full check
    /// lowers until they're checked (sorted).
    pub missing: Vec<rain_hir::FuncId>,
    /// Interfaces used as value types.
    pub dyns: Vec<DynDef>,
    /// Types' implementations of them.
    pub vtables: Vec<VTable>,
    /// Every file `embed` and `embed_text` put into the program (SPEC §11),
    /// sorted by id.
    pub embeds: Vec<Embedded>,
}

/// A drop of the program, for compiling drops separately.
#[derive(Clone, Debug, Default)]
pub struct DropInfo {
    /// Name.
    pub name: String,
    /// Its source files, entry first.
    pub files: Vec<rain_diagnostics::FileId>,
    /// Drops it uses directly (indices), including the core library.
    pub deps: Vec<usize>,
    /// The core library.
    pub core: bool,
}

impl Program {
    /// What functions' code needs ([`FnRefs::of`]).
    pub fn fn_refs(&self) -> FnRefs<'_> {
        // The `finalize` methods each struct's values may run: its own and
        // its fields' (types nest, and may refer back to themselves).
        let mut fins: Vec<Option<Vec<u32>>> = vec![None; self.structs.len()];
        fn walk<'t>(t: &'t Ty, out: &mut Vec<&'t Ty>) {
            match t {
                Ty::Struct(_) => out.push(t),
                Ty::Union(ms) => ms.iter().for_each(|m| walk(m, out)),
                Ty::Array(x)
                | Ty::Shared(x)
                | Ty::Weak(x)
                | Ty::Atomic(x)
                | Ty::Fiber(x)
                | Ty::StaticArray(x, _)
                | Ty::Ptr(x) => walk(x, out),
                _ => {}
            }
        }
        for root in 0..self.structs.len() {
            if fins[root].is_some() {
                continue;
            }
            let mut seen = std::collections::BTreeSet::new();
            let mut found = Vec::new();
            let mut todo = vec![root];
            while let Some(s) = todo.pop() {
                if !seen.insert(s) {
                    continue;
                }
                if let Some(done) = &fins[s] {
                    found.extend(done.iter().copied());
                    continue;
                }
                let d = &self.structs[s];
                found.extend(d.finalize.map(|f| f.0));
                let mut inner = Vec::new();
                for (_, ft) in &d.fields {
                    walk(ft, &mut inner);
                }
                for t in inner {
                    if let Ty::Struct(x) = t
                        && (*x as usize) < self.structs.len()
                    {
                        todo.push(*x as usize);
                    }
                }
            }
            found.sort_unstable();
            found.dedup();
            fins[root] = Some(found);
        }
        FnRefs { p: self, fins }
    }
}

/// What functions' code needs, from [`Program::fn_refs`].
pub struct FnRefs<'p> {
    p: &'p Program,
    /// The `finalize` methods each struct's values may run.
    fins: Vec<Option<Vec<u32>>>,
}

impl FnRefs<'_> {
    /// The functions function `f`'s code needs besides itself: those it
    /// calls, runs in fibers or `par_map`, the methods of the vtables it
    /// makes interface values with (procs' bodies among them) or narrows
    /// to, and the `finalize` methods its values' types run when dropped.
    /// Sorted, without repeats. `rain check`'s cache follows these through
    /// instances of generic code (what lowering a function compiled for it).
    pub fn of(&self, f: usize) -> Vec<FnId> {
        let fins = &self.fins;
        let this = self.p;
        let func = &this.funcs[f];
        let mut out: Vec<u32> = Vec::new();
        let vt = |v: u32, out: &mut Vec<u32>| {
            if let Some(t) = this.vtables.get(v as usize) {
                out.extend(t.methods.iter().map(|m| m.0));
            }
        };
        for b in &func.blocks {
            for (st, _) in &b.stmts {
                match st {
                    Statement::Assign(_, rv) => match rv {
                        Rvalue::Call(Callee::Fn(id), _)
                        | Rvalue::Spawn(_, id, _, _)
                        | Rvalue::ParMap(id, _, _) => out.push(id.0),
                        Rvalue::Dyn(v, _) => vt(*v, &mut out),
                        Rvalue::IsMember(op, ms) => {
                            if let Some(p) = op.place()
                                && let Ty::Dyn(_) = this.place_ty(func, p)
                            {
                                for m in ms {
                                    vt(*m, &mut out);
                                }
                            }
                        }
                        _ => {}
                    },
                    Statement::Detach(id, _) => out.push(id.0),
                    _ => {}
                }
            }
        }
        let mut structs = std::collections::BTreeSet::new();
        let mut todo: Vec<&Ty> = func.locals.iter().map(|l| &l.ty).collect();
        while let Some(t) = todo.pop() {
            match t {
                Ty::Struct(s) => {
                    structs.insert(*s as usize);
                }
                Ty::Union(ms) => todo.extend(ms.iter()),
                Ty::Array(x)
                | Ty::Shared(x)
                | Ty::Weak(x)
                | Ty::Atomic(x)
                | Ty::Fiber(x)
                | Ty::StaticArray(x, _)
                | Ty::Ptr(x) => todo.push(x),
                _ => {}
            }
        }
        for s in structs {
            if let Some(Some(v)) = fins.get(s) {
                out.extend(v.iter().copied());
            }
        }
        out.sort_unstable();
        out.dedup();
        out.retain(|&i| i as usize != f);
        out.into_iter().map(FnId).collect()
    }
}

impl Program {
    /// Whether values of this type are copied rather than moved.
    pub fn is_copy(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Prim(p) => *p != Prim::String,
            Ty::Struct(s) => self.structs[*s as usize].is_copy,
            Ty::Union(ms) => ms.iter().all(|m| self.is_copy(m)),
            // As Rust's `[T; N]` is `Copy` when `T` is, whatever `N`.
            Ty::StaticArray(e, _) => self.is_copy(e),
            Ty::Param(_)
            | Ty::Array(_)
            | Ty::Dyn(_)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Guard
            | Ty::Arena
            | Ty::Atomic(_)
            | Ty::Fiber(_)
            | Ty::Lock => false,
            Ty::Scope | Ty::Ptr(_) => true,
        }
    }

    /// Whether a value of `ty` is (or holds) one that's changed where it is,
    /// through a read-only borrow, so a copy of its bytes isn't the same
    /// value: an `Atomic`, a `Lock`, an arena, a scope or a guard.
    pub fn changed_in_place(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Atomic(_) | Ty::Lock | Ty::Arena | Ty::Scope | Ty::Guard => true,
            Ty::Struct(s) => self.structs[*s as usize]
                .fields
                .iter()
                .any(|(_, t)| self.changed_in_place(t)),
            Ty::Union(ms) => ms.iter().any(|m| self.changed_in_place(m)),
            Ty::StaticArray(e, _) => self.changed_in_place(e),
            _ => false,
        }
    }

    /// Whether dropping a value of this type runs code or frees memory.
    pub fn needs_drop(&self, ty: &Ty) -> bool {
        match ty {
            Ty::Prim(p) => *p == Prim::String,
            Ty::Struct(s) => self.structs[*s as usize].needs_drop,
            Ty::Union(ms) => ms.iter().any(|m| self.needs_drop(m)),
            Ty::StaticArray(e, n) => *n != Some(0) && self.needs_drop(e),
            Ty::Param(_)
            | Ty::Array(_)
            | Ty::Dyn(_)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Guard
            | Ty::Arena
            | Ty::Fiber(_)
            | Ty::Lock => true,
            Ty::Atomic(_) | Ty::Scope | Ty::Ptr(_) => false,
        }
    }

    /// Why a value of this type can't move to another thread (SPEC §9,
    /// `Send`): the type inside it that can't, or `None` if it can.
    /// Inferred from what it holds; an arena, a fiber handle and a scope
    /// stay where they were made. Interface values and procs are always
    /// `Send` and `Sync`: what goes into one is checked where it's made.
    pub fn not_send(&self, ty: &Ty) -> Option<String> {
        self.thread_bound(ty, &mut Vec::new())
    }

    /// Why a value of this type can't be read by fibers on several threads
    /// at once (SPEC §9, `Sync`), or `None` if it can. For now the same
    /// types as [`Program::not_send`].
    pub fn not_sync(&self, ty: &Ty) -> Option<String> {
        self.thread_bound(ty, &mut Vec::new())
    }

    /// Whether a value of this type may reach memory other owners reach
    /// too: a `Shared` or `Weak` handle's value, an interface value (a proc
    /// may capture a handle) or a fiber. A call given one inside an arena
    /// block may keep what it makes there, so it doesn't run in the arena
    /// (SPEC §10).
    pub fn may_share(&self, ty: &Ty) -> bool {
        self.shares(ty, &mut Vec::new())
    }

    fn shares(&self, ty: &Ty, seen: &mut Vec<u32>) -> bool {
        match ty {
            Ty::Shared(_) | Ty::Weak(_) | Ty::Dyn(_) | Ty::Fiber(_) | Ty::Param(_) => true,
            Ty::Prim(_)
            | Ty::Atomic(_)
            | Ty::Lock
            | Ty::Arena
            | Ty::Scope
            | Ty::Guard
            | Ty::Ptr(_) => false,
            Ty::Array(e) | Ty::StaticArray(e, _) => self.shares(e, seen),
            Ty::Union(ms) => ms.iter().any(|m| self.shares(m, seen)),
            Ty::Struct(s) => {
                if seen.contains(s) {
                    return false;
                }
                seen.push(*s);
                self.structs[*s as usize]
                    .fields
                    .iter()
                    .any(|(_, t)| self.shares(t, seen))
            }
        }
    }

    fn thread_bound(&self, ty: &Ty, seen: &mut Vec<u32>) -> Option<String> {
        match ty {
            Ty::Prim(_) | Ty::Dyn(_) | Ty::Atomic(_) | Ty::Param(_) | Ty::Lock => None,
            Ty::Arena | Ty::Fiber(_) | Ty::Scope | Ty::Guard | Ty::Ptr(_) => Some(self.ty_name(ty)),
            Ty::Array(e) | Ty::Shared(e) | Ty::Weak(e) | Ty::StaticArray(e, _) => {
                self.thread_bound(e, seen)
            }
            Ty::Union(ms) => ms.iter().find_map(|m| self.thread_bound(m, seen)),
            Ty::Struct(s) => {
                if seen.contains(s) {
                    return None;
                }
                seen.push(*s);
                self.structs[*s as usize]
                    .fields
                    .iter()
                    .find_map(|(_, t)| self.thread_bound(t, seen))
            }
        }
    }

    /// The C size and alignment of a C type: a number, `Bool` (a byte), a
    /// pointer, or a struct of those laid out as C does.
    pub fn c_size_align(&self, ty: &Ty) -> (u64, u64) {
        match ty {
            Ty::Prim(Prim::Int8 | Prim::UInt8 | Prim::Bool) => (1, 1),
            Ty::Prim(Prim::Int16 | Prim::UInt16) => (2, 2),
            Ty::Prim(Prim::Int32 | Prim::UInt32 | Prim::Float32 | Prim::Char) => (4, 4),
            Ty::Prim(Prim::Nil) => (0, 1),
            Ty::Struct(s) => {
                let (mut size, mut align) = (0u64, 1u64);
                for (_, f) in &self.structs[*s as usize].fields {
                    let (fs, fa) = self.c_size_align(f);
                    size = size.div_ceil(fa) * fa + fs;
                    align = align.max(fa);
                }
                (size.div_ceil(align) * align, align)
            }
            _ => (8, 8),
        }
    }

    /// The offset of each field of a C struct.
    pub fn c_offsets(&self, s: u32) -> Vec<u64> {
        let mut size = 0u64;
        let mut out = Vec::new();
        for (_, f) in &self.structs[s as usize].fields {
            let (fs, fa) = self.c_size_align(f);
            size = size.div_ceil(fa) * fa;
            out.push(size);
            size += fs;
        }
        out
    }

    /// The type of field (or union member) `i` of a value of type `ty`.
    pub fn field_ty(&self, ty: &Ty, i: u32) -> Ty {
        match ty {
            Ty::Struct(s) => self.structs[*s as usize].fields[i as usize].1.clone(),
            Ty::Union(ms) => ms[i as usize].clone(),
            Ty::Array(e) | Ty::Shared(e) | Ty::StaticArray(e, _) => (**e).clone(),
            other => other.clone(),
        }
    }

    /// A type as Rain source writes it.
    pub fn ty_name(&self, ty: &Ty) -> String {
        match ty {
            Ty::Prim(p) => p.name().to_string(),
            Ty::Struct(s) => self.structs[*s as usize].name.clone(),
            Ty::Param(p) => format!("T{p}"),
            Ty::Array(e) => format!("Array({})", self.ty_name(e)),
            Ty::StaticArray(e, Some(n)) => format!("StaticArray({}, {n})", self.ty_name(e)),
            Ty::StaticArray(e, None) => format!("StaticArray({}, N)", self.ty_name(e)),
            Ty::Dyn(d) => self.dyns[*d as usize].name.clone(),
            Ty::Shared(e) => format!("Shared({})", self.ty_name(e)),
            Ty::Weak(e) => format!("Weak({})", self.ty_name(e)),
            Ty::Atomic(e) => format!("Atomic({})", self.ty_name(e)),
            Ty::Guard => "(borrow)".into(),
            Ty::Arena => "Arena".into(),
            Ty::Fiber(e) => format!("Fiber({})", self.ty_name(e)),
            Ty::Scope => "Scope".into(),
            Ty::Lock => "Lock".into(),
            Ty::Ptr(e) if **e == Ty::Prim(Prim::Nil) => "Void*".into(),
            Ty::Ptr(e) => format!("{}*", self.ty_name(e)),
            Ty::Union(ms) => {
                if ms.len() == 2 && ms[1] == Ty::Prim(Prim::Nil) {
                    format!("{}?", self.ty_name(&ms[0]))
                } else {
                    ms.iter()
                        .map(|m| self.ty_name(m))
                        .collect::<Vec<_>>()
                        .join(" | ")
                }
            }
        }
    }

    /// The type of a place in a function.
    pub fn place_ty(&self, f: &Function, p: &Place) -> Ty {
        let mut ty = f.locals[p.local.0 as usize].ty.clone();
        for &i in &p.fields {
            ty = self.field_ty(&ty, i);
        }
        ty
    }
}

/// What an `Os` operation (std/os/os.rn) touches, for capability checks
/// (SPEC §12).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsCap {
    /// Nothing a drop must be granted.
    None,
    /// `fs.read`.
    FsRead,
    /// `fs.write`.
    FsWrite,
    /// `env`.
    Env,
    /// `exec`: running other programs.
    Exec,
}

/// An `Os` operation: its name, its parameters and result as letters, and
/// what it touches. Letters: `S` `String`, `I` `Int64`, `i` `Int32`, `C`
/// `Char`, `F` `Float64`, `B` `Bool`, `Y` `Array(UInt8)`, `A`
/// `Array(String)`, `L` `Array(Int64)`, `N` `Nil`.
///
/// The same table holds a few intrinsics of primitive types that need no
/// OS (`str_` for `String`, `i32_` for `Int32`, `f64_` for `Float64`): the
/// method `byte_index_raw` of `String` is the operation
/// `str_byte_index_raw`, with the receiver as its first operand.
/// Operations whose result is a `String` or an array set the thread's last
/// error (`Os.error`: 0, or the system's error number); those returning
/// `Int64` return a negative error number on failure.
#[derive(Clone, Copy, Debug)]
pub struct OsOp {
    /// The method name.
    pub name: &'static str,
    /// Parameter letters.
    pub params: &'static str,
    /// Result letter.
    pub ret: char,
    /// What it touches.
    pub cap: OsCap,
}

const fn os(name: &'static str, params: &'static str, ret: char, cap: OsCap) -> OsOp {
    OsOp {
        name,
        params,
        ret,
        cap,
    }
}

/// Every `Os` operation (std/os/os.rn documents each). The native runtime
/// implements them (`rain_os_NAME` in runtime/rain_rt.c), as the
/// interpreter did with the same system calls (tag `interpreter-final`).
pub const OS_OPS: &[OsOp] = &[
    os("read_file", "S", 'S', OsCap::FsRead),
    os("read_bytes", "S", 'Y', OsCap::FsRead),
    os("file_info", "SB", 'L', OsCap::FsRead),
    os("list_dir", "S", 'A', OsCap::FsRead),
    os("real_path", "S", 'S', OsCap::FsRead),
    os("read_link", "S", 'S', OsCap::FsRead),
    os("access", "SI", 'B', OsCap::FsRead),
    os("cwd", "", 'S', OsCap::FsRead),
    os("chdir", "S", 'I', OsCap::FsRead),
    os("open_read", "S", 'I', OsCap::FsRead),
    os("fd_read", "II", 'Y', OsCap::FsRead),
    os("fd_seek", "III", 'I', OsCap::FsRead),
    os("fd_close", "I", 'I', OsCap::FsRead),
    os("fd_info", "I", 'L', OsCap::FsRead),
    os("write_file", "SSB", 'I', OsCap::FsWrite),
    os("write_bytes", "SYB", 'I', OsCap::FsWrite),
    os("delete", "S", 'I', OsCap::FsWrite),
    os("rmdir", "S", 'I', OsCap::FsWrite),
    os("remove_tree", "S", 'I', OsCap::FsWrite),
    os("mkdir", "SI", 'I', OsCap::FsWrite),
    os("rename", "SS", 'I', OsCap::FsWrite),
    os("symlink", "SS", 'I', OsCap::FsWrite),
    os("chmod", "SI", 'I', OsCap::FsWrite),
    os("set_mtime", "SI", 'I', OsCap::FsWrite),
    os("set_times", "SIIB", 'I', OsCap::FsWrite),
    os("link", "SS", 'I', OsCap::FsWrite),
    os("fd_truncate", "II", 'I', OsCap::FsWrite),
    os("fd_chmod", "II", 'I', OsCap::FsWrite),
    os("fd_sync", "IB", 'I', OsCap::FsWrite),
    // Locking changes nothing on disk, so it needs only `fs.read`.
    os("fd_flock", "II", 'I', OsCap::FsRead),
    os("open_write", "SII", 'I', OsCap::FsWrite),
    os("fd_write", "IY", 'I', OsCap::FsWrite),
    os("env_has", "S", 'B', OsCap::Env),
    os("env_get", "S", 'S', OsCap::Env),
    os("env_set", "SS", 'N', OsCap::Env),
    os("env_unset", "S", 'N', OsCap::Env),
    os("env_keys", "", 'A', OsCap::Env),
    // Runs a program to completion (std/os/process.rn); its output is read
    // with `process_output` afterwards.
    os("process_run", "SAASYI", 'I', OsCap::Exec),
    os("process_output", "I", 'Y', OsCap::None),
    // Streaming processes (std/os/process.rn's `Process.start`): a child
    // with pipes, waiting for it without blocking the thread, signals, and
    // the pipes' non-blocking reads and writes. All of them `exec`, since
    // the pipes come only from `process_spawn`.
    os("process_spawn", "SAASLI", 'L', OsCap::Exec),
    os("process_wait", "IB", 'I', OsCap::Exec),
    os("process_exit_fd", "I", 'I', OsCap::Exec),
    os("process_kill", "II", 'I', OsCap::Exec),
    // Gives a child's `File` back what was read ahead of it.
    os("process_put_back", "II", 'I', OsCap::Exec),
    // Replaces this process with a program (`Process.exec`); returns only
    // if it couldn't.
    os("process_exec", "SAASI", 'I', OsCap::Exec),
    // Catching signals (std/os/signal.rn): a descriptor that's readable
    // while a watched signal waits, the next one's number, and letting
    // them go. Watching needs `exec`, the capability that guards sending
    // signals: a drop granted nothing that caught TERM and INT could keep
    // the program from ending. The others
    // only use a watcher already made.
    os("signal_watch", "L", 'I', OsCap::Exec),
    os("signal_take", "I", 'I', OsCap::None),
    os("signal_unwatch", "I", 'I', OsCap::None),
    os("signal_number", "I", 'I', OsCap::None),
    os("pipe_read", "II", 'Y', OsCap::Exec),
    os("pipe_write", "IYI", 'I', OsCap::Exec),
    os("pipe_close", "I", 'I', OsCap::Exec),
    os("ppid", "", 'I', OsCap::None),
    os("executable_path", "", 'S', OsCap::None),
    os("hostname", "", 'S', OsCap::None),
    os("cpu_count", "", 'I', OsCap::None),
    // Whether the program was built for Windows (`Os.windows?`).
    os("is_windows", "", 'B', OsCap::None),
    // An embedded file's contents by its id (SPEC §11): from the program
    // in release builds, from disk in dev mode.
    os("embed_read", "S", 'Y', OsCap::None),
    os("clock_real", "", 'I', OsCap::None),
    os("clock_mono", "", 'I', OsCap::None),
    os("random_bytes", "I", 'Y', OsCap::None),
    os("zone_data", "S", 'Y', OsCap::None),
    os("zone_name", "", 'S', OsCap::None),
    // In a test, the real clock, random source and environment instead of
    // the test's own (`Time.use_real_clock` and the like; runtime/rain_rt.c,
    // "the world a test sees"); nothing elsewhere. Moving a test's clock
    // forward (`Time.advance_test_clock`): false where it's the real one.
    os("real_clock", "", 'N', OsCap::None),
    os("real_random", "", 'N', OsCap::None),
    os("real_env", "", 'N', OsCap::None),
    // Whether little of the fiber's stack is left: readers of nested text
    // stop then, since running out ends the program.
    os("stack_low", "", 'B', OsCap::None),
    // In a test, the real files instead of its in-memory ones (`File.use_real`;
    // runtime/rain_rt.c, "the files a test sees"); nothing elsewhere.
    os("real_files", "", 'N', OsCap::None),
    // What `File.tempname` mixes into its names (the process id and the
    // monotonic clock), or 0 on a test's in-memory files.
    os("temp_salt", "", 'I', OsCap::None),
    os("clock_advance", "I", 'B', OsCap::None),
    os("write_err", "S", 'N', OsCap::None),
    os("write_out", "S", 'N', OsCap::None),
    // Writes what `write_out` (and `puts`) buffered now: the program's own
    // output, so no capability (STDOUT.flush).
    os("flush_out", "", 'N', OsCap::None),
    os("read_line", "", 'S', OsCap::None),
    os("fd_ready", "I", 'B', OsCap::None),
    os("fd_room", "I", 'B', OsCap::None),
    // Whether a descriptor is a terminal, and a line from a terminal
    // standard input without echo (`STDIN.tty?`, `STDIN.read_secret`).
    os("fd_tty", "I", 'B', OsCap::None),
    os("read_secret", "", 'S', OsCap::None),
    os("args", "", 'A', OsCap::None),
    os("test_choices", "", 'L', OsCap::None),
    os("exit", "I", 'N', OsCap::None),
    os("pid", "", 'I', OsCap::None),
    // How many swaps `rain dev` has finished in this program (0 outside
    // it), for a program that reacts to new code (SPEC §14).
    os("dev_swaps", "", 'I', OsCap::None),
    // `rain dev`'s latest check of the program's code, as JSON (always a
    // valid report; no diagnostics outside it).
    os("dev_diagnostics", "", 'S', OsCap::None),
    os("error", "", 'I', OsCap::None),
    os("error_message", "I", 'S', OsCap::None),
    os("error_kind", "I", 'I', OsCap::None),
    // Byte-level string access, for parsers (std/alloc/string.rn).
    os("str_byte_raw", "SI", 'I', OsCap::None),
    os("str_byte_slice_raw", "SII", 'S', OsCap::None),
    // `String.from_bytes(bytes, start, count)`: a run of an array of bytes
    // as text, in one copy.
    os("str_from_bytes_raw", "YII", 'S', OsCap::None),
    os("str_byte_index_raw", "SSI", 'I', OsCap::None),
    // Whether the receiver's bytes from an index start with another
    // string's, ASCII case ignored when the last argument is 1.
    os("str_bytes_at_raw", "SSII", 'I', OsCap::None),
    os("str_byte_rindex_raw", "SSI", 'I', OsCap::None),
    os("str_char_at_byte_raw", "SI", 'I', OsCap::None),
    os("str_to_f64_raw", "S", 'F', OsCap::None),
    os("i32_chr_raw", "i", 'C', OsCap::None),
    os("f64_round_raw", "FI", 'F', OsCap::None),
    os("f64_format_raw", "FI", 'S', OsCap::None),
];

/// The table operation behind an intrinsic method of a primitive type
/// (see [`OsOp`]): `String#byte_raw` is `str_byte_raw`.
pub fn prim_op(prefix: &str, method: &str) -> Option<&'static OsOp> {
    OS_OPS.iter().find(|o| {
        o.name
            .strip_prefix(prefix)
            .and_then(|r| r.strip_prefix('_'))
            == Some(method)
    })
}

/// The `Os` operation named `name`.
pub fn os_op(name: &str) -> Option<&'static OsOp> {
    OS_OPS.iter().find(|o| o.name == name)
}
