//! The syntax tree. Every node carries the span of the source it came from.
//!
//! Everything is an expression: declarations (`def`, `struct`)
//! are [`ExprKind`] variants too, and later passes check where they appear.
//! Ambiguities the parser can't settle (is `Box(Int64)` a generic type or a
//! call?) are kept as-is for name resolution to decide.

use rain_diagnostics::Span;

/// A parsed file.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct File {
    /// Top-level statements and declarations, in order.
    pub items: Vec<Expr>,
    /// Every comment in the file, in order. Used by the formatter.
    pub comments: Vec<Comment>,
}

/// A `#` comment.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Comment {
    /// From `#` to the end of the line, excluding the newline.
    pub span: Span,
}

/// An identifier with its location.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Name {
    /// The text.
    pub text: String,
    /// Where it is.
    pub span: Span,
}

/// A constant path such as `Foo`, `Shape::Circle` or `::Int64`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Path {
    /// `::Foo`: starts at the root namespace.
    pub global: bool,
    /// The segments, outermost first.
    pub names: Vec<Name>,
    /// Whole path.
    pub span: Span,
}

impl Path {
    /// The segments joined with `::`.
    pub fn text(&self) -> String {
        let joined = self
            .names
            .iter()
            .map(|n| n.text.as_str())
            .collect::<Vec<_>>()
            .join("::");
        if self.global {
            format!("::{joined}")
        } else {
            joined
        }
    }
}

/// A type written in source.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Type {
    /// What kind of type.
    pub kind: TypeKind,
    /// Where it is.
    pub span: Span,
}

/// The kinds of type expression.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum TypeKind {
    /// `Foo`, `Array(String)`, `Hash(K, V)`.
    Named {
        /// The name.
        path: Path,
        /// Generic arguments, if any.
        args: Vec<Type>,
    },
    /// `A | B | C`.
    Union(Vec<Type>),
    /// `T?`.
    Nilable(Box<Type>),
    /// `T*`, a raw pointer (only meaningful in `lib` and `unsafe`).
    Pointer(Box<Type>),
    /// `{A, B}`.
    Tuple(Vec<Type>),
    /// `(A, B) -> R` or `A -> R`; `ret` is `None` for `-> ` with nothing after it.
    Proc {
        /// Parameter types.
        params: Vec<Type>,
        /// Which parameters are `mut`: lent so the proc may change them.
        muts: Vec<bool>,
        /// Return type.
        ret: Option<Box<Type>>,
    },
    /// `self`.
    SelfType,
    /// An integer type argument, as written: the `16` of
    /// `StaticArray(UInt8, 16)` (SPEC §5, "Integer type parameters"). Only
    /// meaningful as a generic argument; the checker reads its value.
    Int(String),
}

/// An expression or declaration.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Expr {
    /// What kind of node.
    pub kind: ExprKind,
    /// Where it is.
    pub span: Span,
}

/// How a string-like literal was written.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct StrLit {
    /// Text and interpolations in order.
    pub parts: Vec<StrPart>,
}

/// One piece of a string literal.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum StrPart {
    /// Literal text with escapes already decoded.
    Text(String),
    /// `#{expr}`.
    Interp(Box<Expr>),
}

/// Binary operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[allow(missing_docs)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    FloorDiv,
    Mod,
    Pow,
    WrapAdd,
    WrapSub,
    WrapMul,
    WrapPow,
    Shl,
    Shr,
    BitAnd,
    BitOr,
    BitXor,
    Lt,
    Le,
    Gt,
    Ge,
    Cmp,
    Eq,
    Ne,
    CaseEq,
    Match,
    NotMatch,
    And,
    Or,
}

impl BinOp {
    /// The operator as written.
    pub fn text(self) -> &'static str {
        use BinOp::*;
        match self {
            Add => "+",
            Sub => "-",
            Mul => "*",
            Div => "/",
            FloorDiv => "//",
            Mod => "%",
            Pow => "**",
            WrapAdd => "&+",
            WrapSub => "&-",
            WrapMul => "&*",
            WrapPow => "&**",
            Shl => "<<",
            Shr => ">>",
            BitAnd => "&",
            BitOr => "|",
            BitXor => "^",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
            Cmp => "<=>",
            Eq => "==",
            Ne => "!=",
            CaseEq => "===",
            Match => "=~",
            NotMatch => "!~",
            And => "&&",
            Or => "||",
        }
    }

    /// The operator for a token, if it is a binary operator.
    pub fn from_text(s: &str) -> Option<BinOp> {
        use BinOp::*;
        Some(match s {
            "+" => Add,
            "-" => Sub,
            "*" => Mul,
            "/" => Div,
            "//" => FloorDiv,
            "%" => Mod,
            "**" => Pow,
            "&+" => WrapAdd,
            "&-" => WrapSub,
            "&*" => WrapMul,
            "&**" => WrapPow,
            "<<" => Shl,
            ">>" => Shr,
            "&" => BitAnd,
            "|" => BitOr,
            "^" => BitXor,
            "<" => Lt,
            "<=" => Le,
            ">" => Gt,
            ">=" => Ge,
            "<=>" => Cmp,
            "==" => Eq,
            "!=" => Ne,
            "===" => CaseEq,
            "=~" => Match,
            "!~" => NotMatch,
            "&&" => And,
            "||" => Or,
            _ => return None,
        })
    }
}

/// Prefix operators.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[allow(missing_docs)]
pub enum UnOp {
    Not,
    BitNot,
    Neg,
    Plus,
    WrapNeg,
}

impl UnOp {
    /// The operator as written.
    pub fn text(self) -> &'static str {
        match self {
            UnOp::Not => "!",
            UnOp::BitNot => "~",
            UnOp::Neg => "-",
            UnOp::Plus => "+",
            UnOp::WrapNeg => "&-",
        }
    }
}

/// A call argument.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum Arg {
    /// `expr`.
    Pos(Expr),
    /// `name: expr`.
    Named(Name, Expr),
    /// `*expr`.
    Splat(Expr),
    /// `mut expr`: lends the argument for writing.
    Mut(Expr),
    /// A type argument (`Box(Int64)`, `is_a?(String)`). Name resolution
    /// decides whether a bare constant here is a type or a value.
    Type(Type),
    /// `&.name(args)...`: shorthand block. The chain's innermost receiver is
    /// [`ExprKind::ImplicitObj`].
    ShortBlock(Expr),
    /// `&expr`: pass a proc as the block.
    BlockPass(Expr),
}

impl Arg {
    /// Source span of the argument.
    pub fn span(&self) -> Span {
        match self {
            Arg::Pos(e) | Arg::Splat(e) | Arg::Mut(e) | Arg::ShortBlock(e) | Arg::BlockPass(e) => {
                e.span
            }
            Arg::Named(n, e) => Span::new(n.span.file, n.span.start as usize, e.span.end as usize),
            Arg::Type(t) => t.span,
        }
    }
}

/// A block attached to a call.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Block {
    /// `|a, mut b|`.
    pub params: Vec<BlockName>,
    /// Statements.
    pub body: Vec<Expr>,
    /// Written with `{ }` rather than `do ... end`.
    pub brace: bool,
    /// From `{`/`do` to `}`/`end`.
    pub span: Span,
}

/// A parameter of a block: `a`, or `mut a`, which the block may change.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct BlockName {
    /// Its name.
    pub name: Name,
    /// Written `mut`.
    pub mutable: bool,
}

/// What a test block is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TestKind {
    /// `test "name" do ... end`.
    Test,
    /// `property "name" do |n : Int64| ... end`: runs on generated inputs.
    Property,
    /// `fuzz "name" do |data : Array(UInt8)| ... end`: runs on mutated bytes.
    Fuzz,
}

impl TestKind {
    /// The keyword.
    pub fn keyword(self) -> &'static str {
        match self {
            TestKind::Test => "test",
            TestKind::Property => "property",
            TestKind::Fuzz => "fuzz",
        }
    }
}

/// How a parameter is passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    /// Read-only borrow (the default).
    Borrow,
    /// `mut`: exclusive borrow for writing.
    Mut,
    /// `own`: takes ownership.
    Own,
}

/// A method parameter.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Param {
    /// Name.
    pub name: Name,
    /// `mut` / `own`.
    pub mode: Mode,
    /// `*args`.
    pub splat: bool,
    /// Declared type. Required on public methods (checked in M2).
    pub ty: Option<Type>,
    /// Default value.
    pub default: Option<Expr>,
    /// Whole parameter.
    pub span: Span,
}

/// The block parameter of a method: `&block : T -> U` or `& : T -> U`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct BlockParam {
    /// Name, if given.
    pub name: Option<Name>,
    /// Type, if given.
    pub ty: Option<Type>,
    /// Whole parameter.
    pub span: Span,
}

/// A generic parameter with its constraints: `T : Comparable(T) & Hashable`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TypeParam {
    /// Name.
    pub name: Name,
    /// Constraints joined with `&`.
    pub constraints: Vec<Type>,
}

/// `@[Name(args)]`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Annotation {
    /// The annotation's name.
    pub path: Path,
    /// Arguments; `None` when written without parentheses.
    pub args: Option<Vec<Arg>>,
    /// From `@[` to `]`.
    pub span: Span,
}

/// A method definition.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Def {
    /// Annotations before it.
    pub annotations: Vec<Annotation>,
    /// `private def`, or `private(drop) def` (then `private_drop` too).
    pub private: bool,
    /// `private(drop) def`: a method any code in its drop may call, not
    /// only its type's (SPEC §3).
    pub private_drop: bool,
    /// `abstract def` (no body).
    pub is_abstract: bool,
    /// `override def`: replaces a parent class's method that has a body.
    pub is_override: bool,
    /// `def self.name`: a class method.
    pub class_method: bool,
    /// Method name, including any `?`, `!` or `=` suffix, or an operator.
    pub name: Name,
    /// Whether the parameter list was written with parentheses.
    pub parens: bool,
    /// Parameters.
    pub params: Vec<Param>,
    /// Block parameter.
    pub block_param: Option<BlockParam>,
    /// Return type.
    pub ret: Option<Type>,
    /// `forall` generic parameters.
    pub forall: Vec<TypeParam>,
    /// The body. One expression for the one-line `= expr` form.
    pub body: Vec<Expr>,
    /// Written as `def name = expr`.
    pub one_line: bool,
    /// Its contract: `expects` and `ensures` clauses between the signature
    /// and the body, each an [`ExprKind::Contract`] (SPEC §3,
    /// "Contracts").
    #[serde(default)]
    pub contracts: Vec<Expr>,
}

/// Which kind of contract clause (SPEC §3, "Contracts").
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ClauseKind {
    /// `expects`: holds when the method is called; the caller answers for
    /// it.
    Expects,
    /// `ensures`: holds when the method returns; the method answers for
    /// it.
    Ensures,
    /// `invariant`: holds for every value of the type after it's made and
    /// after each public method that may change it.
    Invariant,
}

impl ClauseKind {
    /// The keyword.
    pub fn text(self) -> &'static str {
        match self {
            ClauseKind::Expects => "expects",
            ClauseKind::Ensures => "ensures",
            ClauseKind::Invariant => "invariant",
        }
    }
}

/// A contract clause: `[dev] expects|ensures|invariant cond[, "message"]`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Clause {
    /// Which kind.
    pub kind: ClauseKind,
    /// Marked `dev`: checked only in dev and test builds.
    pub dev: bool,
    /// The condition, a `Bool`.
    pub cond: Expr,
    /// The message, a string literal.
    pub message: Option<Expr>,
    /// The condition as written, for panic reports.
    pub text: String,
}

/// `struct`, `class` or `module`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TypeKeyword {
    /// `struct`.
    Struct,
    /// `class`.
    Class,
    /// `module`.
    Module,
}

impl TypeKeyword {
    /// The keyword.
    pub fn text(self) -> &'static str {
        match self {
            TypeKeyword::Struct => "struct",
            TypeKeyword::Class => "class",
            TypeKeyword::Module => "module",
        }
    }
}

/// `struct`, `class` or `module` declaration.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TypeDecl {
    /// Annotations.
    pub annotations: Vec<Annotation>,
    /// Which keyword.
    pub keyword: TypeKeyword,
    /// `private`.
    pub private: bool,
    /// `abstract`.
    pub is_abstract: bool,
    /// Name.
    pub name: Name,
    /// Generic parameters.
    pub params: Vec<TypeParam>,
    /// `< Parent`.
    pub parent: Option<Type>,
    /// Members.
    pub body: Vec<Expr>,
}

/// An enum declaration.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EnumDecl {
    /// Annotations.
    pub annotations: Vec<Annotation>,
    /// `private`.
    pub private: bool,
    /// Name.
    pub name: Name,
    /// `: UInt8`.
    pub base: Option<Type>,
    /// Members, then methods and other declarations, in source order.
    pub body: Vec<Expr>,
}

/// `getter` / `setter` / `property`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AccessorKind {
    /// Read.
    Getter,
    /// Write.
    Setter,
    /// Both.
    Property,
}

impl AccessorKind {
    /// The keyword.
    pub fn text(self) -> &'static str {
        match self {
            AccessorKind::Getter => "getter",
            AccessorKind::Setter => "setter",
            AccessorKind::Property => "property",
        }
    }
}

/// A field declaration, with or without accessors.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Field {
    /// Annotations.
    pub annotations: Vec<Annotation>,
    /// `getter`/`setter`/`property`, or `None` for a plain `@name : T`.
    pub accessor: Option<AccessorKind>,
    /// `private(drop) getter`: the accessors are drop-private (SPEC §3).
    pub private_drop: bool,
    /// Field name without `@`.
    pub name: Name,
    /// Type.
    pub ty: Type,
    /// Default value.
    pub default: Option<Expr>,
}

/// An enum member: `Red`, `Green = 2`, `Circle(r : Float64)`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct EnumMember {
    /// Name.
    pub name: Name,
    /// `= value`.
    pub value: Option<Expr>,
    /// Payload fields; `None` for a plain member.
    pub fields: Option<Vec<Param>>,
}

/// A C function in a `lib` block.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Fun {
    /// Annotations.
    pub annotations: Vec<Annotation>,
    /// Rain name: the C name too, unless `c_name` is given.
    pub name: Name,
    /// `fun name = CName(...)`: the C function's name, when it differs
    /// from the Rain one (`fun context_create = LLVMContextCreate`).
    pub c_name: Option<Name>,
    /// Parameters (name optional).
    pub params: Vec<(Option<Name>, Type)>,
    /// Trailing `...`.
    pub variadic: bool,
    /// Return type.
    pub ret: Option<Type>,
}

/// One `when` arm.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct When {
    /// Values, comma-separated.
    pub values: Vec<Expr>,
    /// Body.
    pub body: Vec<Expr>,
    /// Written as `when x then y` on one line.
    pub then_form: bool,
    /// From `when` to the end of the body.
    pub span: Span,
}

/// One `in` arm.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct InArm {
    /// Alternative patterns.
    pub patterns: Vec<Pattern>,
    /// `if cond` after the patterns: the arm is taken only when it's true.
    pub guard: Option<Box<Expr>>,
    /// Body.
    pub body: Vec<Expr>,
    /// Written as `in p then y` on one line.
    pub then_form: bool,
    /// From `in` to the end of the body.
    pub span: Span,
}

/// A `case ... in` pattern.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Pattern {
    /// Kind.
    pub kind: PatternKind,
    /// Where it is.
    pub span: Span,
}

/// Pattern kinds.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum PatternKind {
    /// `_`.
    Wildcard,
    /// A lowercase name: binds the value.
    Bind(Name),
    /// A literal: number, string, char, `true`, `false`, `nil`.
    Literal(Box<Expr>),
    /// A constant path: a type, an enum member or a payload-free variant.
    Path(Path),
    /// `Circle(r)`, `Point(x: 0, y)`: destructure a variant or struct.
    Destructure {
        /// What is destructured.
        path: Path,
        /// Field patterns, optionally labelled.
        fields: Vec<(Option<Name>, Pattern)>,
    },
    /// `{a, 0}`: a tuple's values in order.
    Tuple(Vec<Pattern>),
}

/// What the formatter needs to know about how a call was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CallStyle {
    /// `foo` or `foo(...)`.
    Normal,
    /// `foo x`: one argument without parentheses.
    Command,
}

/// The kinds of expression and declaration.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum ExprKind {
    /// `nil`.
    Nil,
    /// `true` / `false`.
    Bool(bool),
    /// An integer literal as written.
    Int(String),
    /// A float literal as written.
    Float(String),
    /// A char literal, decoded.
    Char(char),
    /// A string literal.
    Str(StrLit),
    /// A heredoc. `body` spans the body lines and terminator, for the formatter.
    Heredoc {
        /// Contents.
        lit: StrLit,
        /// Body lines through the terminator line.
        body: Span,
    },
    /// `:name`.
    Symbol(String),
    /// `/source/flags`, `%r{source}flags`.
    Regex {
        /// The pattern, with `\/` turned into `/`.
        source: String,
        /// Option letters.
        flags: String,
    },
    /// `[a, b]`, optionally `[] of T`.
    Array {
        /// Elements.
        elems: Vec<Expr>,
        /// `of T`.
        of: Option<Type>,
    },
    /// `{k => v}` or `{}`, optionally `{} of K => V`.
    Hash {
        /// Entries.
        entries: Vec<(Expr, Expr)>,
        /// `of K => V`.
        of: Option<(Type, Type)>,
    },
    /// `{a, b}`.
    Tuple(Vec<Expr>),
    /// `a..b`, `a...b`, `a..`, `..b`.
    Range {
        /// Start.
        from: Option<Box<Expr>>,
        /// End.
        to: Option<Box<Expr>>,
        /// `...`.
        exclusive: bool,
    },
    /// A lowercase identifier with no arguments: a local or a call.
    Ident(String),
    /// `@name`.
    Field(String),
    /// `other.@name`.
    OtherField {
        /// The object.
        recv: Box<Expr>,
        /// Field name without `@`.
        name: Name,
    },
    /// A constant path used as a value.
    Path(Path),
    /// `self`.
    SelfValue,
    /// The implicit receiver in `&.name` and `when .empty?`.
    ImplicitObj,
    /// A method call.
    Call {
        /// Receiver; `None` for `foo(...)`.
        recv: Option<Box<Expr>>,
        /// Method name (for `Shape::Circle(1.0)`, `Circle`; for `Box(Int64)`, `Box`).
        name: Name,
        /// Arguments.
        args: Vec<Arg>,
        /// Whether `(...)` was written.
        parens: bool,
        /// Attached block.
        block: Option<Box<Block>>,
        /// How it was written.
        style: CallStyle,
    },
    /// `a[i]`, `a[i]?`.
    Index {
        /// Indexed value.
        recv: Box<Expr>,
        /// Indices.
        args: Vec<Arg>,
        /// `[]?`.
        nilable: bool,
    },
    /// `a op b`.
    Binary {
        /// Operator.
        op: BinOp,
        /// Left.
        lhs: Box<Expr>,
        /// Right.
        rhs: Box<Expr>,
    },
    /// `op a`.
    Unary {
        /// Operator.
        op: UnOp,
        /// Operand.
        expr: Box<Expr>,
    },
    /// `cond ? a : b`.
    Ternary {
        /// Condition.
        cond: Box<Expr>,
        /// Then value.
        then: Box<Expr>,
        /// Else value.
        els: Box<Expr>,
    },
    /// `target = value`.
    Assign {
        /// Target: local, field, index, setter call, or constant.
        target: Box<Expr>,
        /// Value.
        value: Box<Expr>,
    },
    /// `target op= value`.
    OpAssign {
        /// Target.
        target: Box<Expr>,
        /// Operator without the `=`, e.g. `+` or `||`.
        op: String,
        /// Value.
        value: Box<Expr>,
    },
    /// `count : Int32 = 0`: a local declared with a type.
    LocalDecl {
        /// Name.
        name: Name,
        /// Declared type.
        ty: Type,
        /// Initial value.
        value: Box<Expr>,
    },
    /// `a, b = x, y` or `a, b = pair`.
    MultiAssign {
        /// Targets.
        targets: Vec<Expr>,
        /// Values.
        values: Vec<Expr>,
    },
    /// `if` / `elsif` / `else`, or a statement with an `if` suffix.
    If {
        /// Condition.
        cond: Box<Expr>,
        /// Then branch.
        then: Vec<Expr>,
        /// `elsif` branches.
        elsifs: Vec<(Expr, Vec<Expr>)>,
        /// Else branch.
        els: Option<Vec<Expr>>,
        /// `stmt if cond`.
        suffix: bool,
    },
    /// `unless`, or a statement with an `unless` suffix.
    Unless {
        /// Condition.
        cond: Box<Expr>,
        /// Body.
        then: Vec<Expr>,
        /// Else branch.
        els: Option<Vec<Expr>>,
        /// `stmt unless cond`.
        suffix: bool,
    },
    /// `while` or `until`.
    While {
        /// Condition.
        cond: Box<Expr>,
        /// Body.
        body: Vec<Expr>,
        /// `until`.
        until: bool,
    },
    /// `case ... when`.
    CaseWhen {
        /// Subject; `None` for `case` with conditions in each `when`.
        subject: Option<Box<Expr>>,
        /// Arms.
        whens: Vec<When>,
        /// `else`.
        els: Option<Vec<Expr>>,
    },
    /// `case ... in`.
    CaseIn {
        /// Subject.
        subject: Box<Expr>,
        /// Arms.
        arms: Vec<InArm>,
        /// `else`.
        els: Option<Vec<Expr>>,
    },
    /// `return`.
    Return(Option<Box<Expr>>),
    /// `next`.
    Next(Option<Box<Expr>>),
    /// `break`.
    Break(Option<Box<Expr>>),
    /// `yield`, `yield x`, `yield(a, b)`.
    Yield {
        /// Arguments.
        args: Vec<Arg>,
        /// Written with parentheses.
        parens: bool,
    },
    /// `try expr`.
    Try(Box<Expr>),
    /// `unsafe do ... end`.
    Unsafe(Vec<Expr>),
    /// `super(args)`: the parent class's version of the current method.
    Super(Vec<Arg>),
    /// `->(params) { body }`.
    Proc {
        /// Parameters.
        params: Vec<Param>,
        /// Return type.
        ret: Option<Type>,
        /// Body.
        body: Vec<Expr>,
        /// `{ }` rather than `do ... end`.
        brace: bool,
    },
    /// `(expr)`, kept so the formatter preserves the parentheses.
    Paren(Box<Expr>),
    /// `__FILE__`, `__LINE__`, `__DIR__`.
    Magic(String),
    /// `require "path"`.
    Require {
        /// The path as written.
        path: String,
        /// The string literal's span.
        path_span: Span,
    },
    /// `def`.
    Def(Box<Def>),
    /// `struct` / `class` / `module`.
    TypeDecl(Box<TypeDecl>),
    /// `enum`.
    Enum(Box<EnumDecl>),
    /// An enum member inside an enum body.
    EnumMember(Box<EnumMember>),
    /// A field, optionally with accessors.
    FieldDecl(Box<Field>),
    /// `include Type`.
    Include(Type),
    /// A contract clause: in a [`Def`]'s `contracts`, or an `invariant` in
    /// a struct or class body.
    Contract(Box<Clause>),
    /// `delegate a, b, to: target`.
    Delegate {
        /// Method names.
        methods: Vec<Name>,
        /// Target.
        to: Box<Expr>,
    },
    /// `private new`, or `private(drop) new` when `drop`.
    PrivateNew {
        /// `private(drop) new`: the drop's code may construct the type.
        drop: bool,
    },
    /// `private NAME = value`: a constant visible only in its drop. The
    /// inner expression is the constant's `Assign`.
    PrivateConst(Box<Expr>),
    /// `test "name" do ... end`.
    Test {
        /// `test`, `property` or `fuzz`.
        kind: TestKind,
        /// The test's name, decoded.
        name: String,
        /// The string literal.
        name_span: Span,
        /// A property's or fuzz test's typed inputs (`|n : Int64|`).
        params: Vec<Param>,
        /// Body.
        body: Vec<Expr>,
    },
    /// `alias Name = Type`.
    Alias {
        /// Name.
        name: Name,
        /// Aliased type.
        ty: Type,
        /// `private`.
        private: bool,
    },
    /// `lib Name ... end`.
    Lib {
        /// Annotations.
        annotations: Vec<Annotation>,
        /// Name.
        name: Name,
        /// Functions.
        funs: Vec<Fun>,
        /// C structs (`TypeDecl`s whose fields are properties) and aliases,
        /// in source order.
        items: Vec<Expr>,
    },
    /// Placeholder after a syntax error; never formatted.
    Error,
}

impl Expr {
    /// A node.
    pub fn new(kind: ExprKind, span: Span) -> Expr {
        Expr { kind, span }
    }

    /// Whether this node is a declaration rather than a statement.
    pub fn is_declaration(&self) -> bool {
        match &self.kind {
            ExprKind::Def(_)
            | ExprKind::TypeDecl(_)
            | ExprKind::Enum(_)
            | ExprKind::Alias { .. }
            | ExprKind::Lib { .. }
            | ExprKind::Test { .. }
            | ExprKind::PrivateConst(_)
            | ExprKind::Require { .. } => true,
            ExprKind::Assign { target, .. } => matches!(target.kind, ExprKind::Path(_)),
            _ => false,
        }
    }
}

impl Expr {
    /// Direct child expressions, in source order: operands, arguments,
    /// block and branch bodies, defaults and members. Patterns and types are
    /// not expressions and aren't included.
    pub fn children(&self) -> Vec<&Expr> {
        fn args<'a>(out: &mut Vec<&'a Expr>, a: &'a [Arg]) {
            for x in a {
                match x {
                    Arg::Pos(e)
                    | Arg::Named(_, e)
                    | Arg::Splat(e)
                    | Arg::Mut(e)
                    | Arg::ShortBlock(e)
                    | Arg::BlockPass(e) => out.push(e),
                    Arg::Type(_) => {}
                }
            }
        }
        fn params<'a>(out: &mut Vec<&'a Expr>, p: &'a [Param]) {
            out.extend(p.iter().filter_map(|p| p.default.as_ref()));
        }
        let mut out: Vec<&Expr> = Vec::new();
        match &self.kind {
            ExprKind::Nil
            | ExprKind::Bool(_)
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Char(_)
            | ExprKind::Symbol(_)
            | ExprKind::Regex { .. }
            | ExprKind::Ident(_)
            | ExprKind::Field(_)
            | ExprKind::Path(_)
            | ExprKind::SelfValue
            | ExprKind::ImplicitObj
            | ExprKind::Magic(_)
            | ExprKind::Require { .. }
            | ExprKind::Include(_)
            | ExprKind::PrivateNew { .. }
            | ExprKind::Alias { .. }
            | ExprKind::Lib { .. }
            | ExprKind::Error => {}
            ExprKind::Str(lit) | ExprKind::Heredoc { lit, .. } => {
                for p in &lit.parts {
                    if let StrPart::Interp(e) = p {
                        out.push(e);
                    }
                }
            }
            ExprKind::Array { elems, .. } | ExprKind::Tuple(elems) => out.extend(elems),
            ExprKind::Hash { entries, .. } => {
                for (k, v) in entries {
                    out.push(k);
                    out.push(v);
                }
            }
            ExprKind::Range { from, to, .. } => {
                out.extend(from.as_deref());
                out.extend(to.as_deref());
            }
            ExprKind::OtherField { recv, .. } => out.push(recv),
            ExprKind::Call {
                recv,
                args: a,
                block,
                ..
            } => {
                out.extend(recv.as_deref());
                args(&mut out, a);
                if let Some(b) = block {
                    out.extend(&b.body);
                }
            }
            ExprKind::Index { recv, args: a, .. } => {
                out.push(recv);
                args(&mut out, a);
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                out.push(lhs);
                out.push(rhs);
            }
            ExprKind::Unary { expr, .. }
            | ExprKind::Try(expr)
            | ExprKind::Paren(expr)
            | ExprKind::PrivateConst(expr) => out.push(expr),
            ExprKind::Ternary { cond, then, els } => {
                out.push(cond);
                out.push(then);
                out.push(els);
            }
            ExprKind::Assign { target, value } | ExprKind::OpAssign { target, value, .. } => {
                out.push(target);
                out.push(value);
            }
            ExprKind::MultiAssign { targets, values } => {
                out.extend(targets);
                out.extend(values);
            }
            ExprKind::LocalDecl { value, .. } => out.push(value),
            ExprKind::If {
                cond,
                then,
                elsifs,
                els,
                suffix,
            } => {
                if *suffix {
                    out.extend(then);
                    out.push(cond);
                } else {
                    out.push(cond);
                    out.extend(then);
                }
                for (c, b) in elsifs {
                    out.push(c);
                    out.extend(b);
                }
                if let Some(b) = els {
                    out.extend(b);
                }
            }
            ExprKind::Unless {
                cond,
                then,
                els,
                suffix,
            } => {
                if *suffix {
                    out.extend(then);
                    out.push(cond);
                } else {
                    out.push(cond);
                    out.extend(then);
                }
                if let Some(b) = els {
                    out.extend(b);
                }
            }
            ExprKind::While { cond, body, .. } => {
                out.push(cond);
                out.extend(body);
            }
            ExprKind::CaseWhen {
                subject,
                whens,
                els,
            } => {
                out.extend(subject.as_deref());
                for w in whens {
                    out.extend(&w.values);
                    out.extend(&w.body);
                }
                if let Some(b) = els {
                    out.extend(b);
                }
            }
            ExprKind::CaseIn { subject, arms, els } => {
                out.push(subject);
                for a in arms {
                    out.extend(a.guard.as_deref());
                    out.extend(&a.body);
                }
                if let Some(b) = els {
                    out.extend(b);
                }
            }
            ExprKind::Return(v) | ExprKind::Next(v) | ExprKind::Break(v) => {
                out.extend(v.as_deref())
            }
            ExprKind::Yield { args: a, .. } | ExprKind::Super(a) => args(&mut out, a),
            ExprKind::Unsafe(body) => out.extend(body),
            ExprKind::Proc {
                params: p, body, ..
            } => {
                params(&mut out, p);
                out.extend(body);
            }
            ExprKind::Def(d) => {
                params(&mut out, &d.params);
                out.extend(&d.contracts);
                out.extend(&d.body);
            }
            ExprKind::Contract(c) => {
                out.push(&c.cond);
                out.extend(c.message.as_ref());
            }
            ExprKind::TypeDecl(t) => out.extend(&t.body),
            ExprKind::Enum(e) => out.extend(&e.body),
            ExprKind::EnumMember(m) => {
                if let Some(f) = &m.fields {
                    params(&mut out, f);
                }
                out.extend(m.value.as_ref());
            }
            ExprKind::FieldDecl(f) => out.extend(f.default.as_ref()),
            ExprKind::Delegate { to, .. } => out.push(to),
            ExprKind::Test { body, .. } => out.extend(body),
        }
        out
    }
}

/// Loading a tree (an interface file's declarations, docs/interfaces.md)
/// treats it as untrusted: each recursive node counts one level of
/// nesting ([`rain_diagnostics::span_codec::nest`]), so a crafted file
/// fails to load instead of overflowing the stack.
mod guarded {
    use super::*;
    use rain_diagnostics::span_codec::nest;
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer};

    #[derive(Deserialize)]
    #[serde(remote = "Expr")]
    struct ExprDe {
        kind: ExprKind,
        span: Span,
    }

    #[derive(Deserialize)]
    #[serde(remote = "Type")]
    struct TypeDe {
        kind: TypeKind,
        span: Span,
    }

    #[derive(Deserialize)]
    #[serde(remote = "Pattern")]
    struct PatternDe {
        kind: PatternKind,
        span: Span,
    }

    impl<'de> Deserialize<'de> for Expr {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Expr, D::Error> {
            let _level = nest().ok_or_else(|| D::Error::custom("a tree nested too deeply"))?;
            ExprDe::deserialize(d)
        }
    }

    impl<'de> Deserialize<'de> for Type {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Type, D::Error> {
            let _level = nest().ok_or_else(|| D::Error::custom("a tree nested too deeply"))?;
            TypeDe::deserialize(d)
        }
    }

    impl<'de> Deserialize<'de> for Pattern {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Pattern, D::Error> {
            let _level = nest().ok_or_else(|| D::Error::custom("a tree nested too deeply"))?;
            PatternDe::deserialize(d)
        }
    }
}
