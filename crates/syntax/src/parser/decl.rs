//! Statements and declarations.

use super::{Ctx, PResult, Parser};
use crate::ast::*;
use crate::lexer::Tok;
use rain_diagnostics::codes::{E0002, E0101, E0108, E0215};
use rain_diagnostics::{Applicability, Diagnostic, Span};

/// Statement keywords of other languages' features Rain leaves out.
fn excluded_statement(word: &str) -> Option<(&'static str, &'static str)> {
    Some(match word {
        "begin" | "rescue" | "ensure" => (
            "`begin`/`rescue`/`ensure` aren't in Rain",
            "Rain has no exceptions; return an error in a union (`T | MyError`) and handle it with `case` or propagate it with `try`",
        ),
        "macro" => (
            "macros aren't in Rain",
            "derives (`@[Derive(...)]`) and built-in keywords cover what macros were used for",
        ),
        "with" => (
            "`with ... yield` isn't in Rain",
            "pass the object to the block as an argument",
        ),
        _ => return None,
    })
}

impl Parser {
    /// One statement or declaration.
    pub(crate) fn statement(&mut self, ctx: Ctx) -> PResult<Expr> {
        let annotations = self.annotations()?;
        let t = self.peek().clone();
        let start = t.span.start;
        if !annotations.is_empty() {
            let ok = t.is_kw("def")
                || t.is_kw("private")
                || t.is_kw("abstract")
                || t.is_kw("struct")
                || t.is_kw("class")
                || t.is_kw("module")
                || t.is_kw("enum")
                || t.is_kw("lib")
                || matches!(t.tok, Tok::Field(_))
                || (ctx == Ctx::Enum && matches!(t.tok, Tok::Const(_)))
                || matches!(&t.tok, Tok::Ident(s) if matches!(s.as_str(), "getter" | "setter" | "property"));
            if !ok {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "an annotation must come before a declaration")
                        .at(annotations[0].span)
                        .label("annotates nothing")
                        .help("put it directly above a `def`, type, field or enum member"),
                ));
            }
        }
        // `def = ...`, `lib : String? = nil`: a keyword naming a local.
        if let Tok::Kw(k) = t.tok
            && !matches!(k, "self" | "nil" | "true" | "false")
            && matches!(self.peek_at(1).tok, Tok::Op("=") | Tok::Op(":"))
        {
            return Err(self.keyword_as_name(k, "a local variable"));
        }
        if !t.is_kw("require") && ctx == Ctx::File {
            self.seen_code = true;
        }
        match &t.tok {
            Tok::Kw("def") => self.def(annotations, false, false, start, ctx),
            // `override def`: `override` is a keyword only here.
            Tok::Ident(s) if s == "override" && self.peek_at(1).is_kw("def") => {
                self.bump();
                let mut e = self.def(annotations, false, false, start, ctx)?;
                if let ExprKind::Def(d) = &mut e.kind {
                    d.is_override = true;
                }
                Ok(e)
            }
            Tok::Kw("private") => self.private(annotations, start, ctx),
            // Other languages' words for drop-wide visibility.
            Tok::Ident(s)
                if matches!(s.as_str(), "protected" | "internal")
                    && (self.peek_at(1).is_kw("def")
                        || self.peek_at(1).is_kw("abstract")
                        || matches!(&self.peek_at(1).tok, Tok::Ident(n) if matches!(n.as_str(), "getter" | "setter" | "property" | "new"))) =>
            {
                Err(self.fatal(
                    Diagnostic::new(&E0108, format!("Rain has no `{s}`"))
                        .at(t.span)
                        .help("write `private(drop)` for what any code in the drop may use, or `private` for what only the type's own methods may (SPEC §3)")
                        .fix("write `private(drop)`", t.span, "private(drop)", Applicability::Suggestion),
                ))
            }
            Tok::Kw("abstract") => {
                self.bump();
                match self.peek().tok {
                    Tok::Kw("def") => self.def(annotations, false, true, start, ctx),
                    Tok::Kw("struct") | Tok::Kw("class") | Tok::Kw("module") => {
                        self.type_decl(annotations, false, true, start)
                    }
                    _ => Err(self.unexpected("`def`, `class` or `struct` after `abstract`")),
                }
            }
            Tok::Kw("struct") | Tok::Kw("class") | Tok::Kw("module") => {
                self.type_decl(annotations, false, false, start)
            }
            Tok::Kw("enum") => self.enum_decl(annotations, false, start),
            Tok::Kw("lib") => self.lib(annotations, start),
            Tok::Kw("alias") => self.alias(false, start),
            Tok::Kw("require") => self.require(ctx, start),
            Tok::Kw("include") => {
                self.bump();
                let ty = self.ty()?;
                if !matches!(ctx, Ctx::Type | Ctx::Enum) {
                    self.soft(
                        Diagnostic::new(
                            &E0101,
                            "`include` belongs in a struct, class, module or enum body",
                        )
                        .at(self.span_from(start)),
                    );
                }
                Ok(Expr::new(ExprKind::Include(ty), self.span_from(start)))
            }
            Tok::Kw("fun") => Err(self.fatal(
                Diagnostic::new(
                    &E0101,
                    "`fun` declares C functions and belongs in a `lib` block",
                )
                .at(t.span),
            )),
            Tok::Field(_) if matches!(ctx, Ctx::Type | Ctx::Enum) => {
                self.field(annotations, None, start)
            }
            Tok::Ident(s)
                if matches!(ctx, Ctx::Type | Ctx::Enum)
                    && matches!(s.as_str(), "getter" | "setter" | "property") =>
            {
                let kind = match s.as_str() {
                    "getter" => AccessorKind::Getter,
                    "setter" => AccessorKind::Setter,
                    _ => AccessorKind::Property,
                };
                self.bump();
                self.field(annotations, Some(kind), start)
            }
            Tok::Ident(s)
                if matches!(s.as_str(), "test" | "property" | "fuzz")
                    && matches!(self.peek_at(1).tok, Tok::Str(_))
                    && self.peek_at(1).space_before =>
            {
                self.test_block(ctx, start)
            }
            Tok::Ident(s) if matches!(ctx, Ctx::Type | Ctx::Enum) && s == "delegate" => {
                self.delegate(start)
            }
            Tok::Ident(_) if ctx == Ctx::Type && self.at_clause(true) => {
                let c = self.clause()?;
                if let ExprKind::Contract(cl) = &c.kind
                    && cl.kind != ClauseKind::Invariant
                {
                    return Err(self.fatal(
                        Diagnostic::new(
                            &E0101,
                            format!("`{}` belongs right after a method's signature", cl.kind.text()),
                        )
                        .at(c.span)
                        .help("put it on the lines between the `def` line and the method's body (SPEC §3, \"Contracts\")"),
                    ));
                }
                Ok(c)
            }
            Tok::Ident(_) if ctx != Ctx::Type && self.at_clause(true) => {
                let what = if self.at_clause(false) {
                    "contract clauses go right after the method's signature, before its body"
                } else {
                    "`invariant` belongs in a struct or class body"
                };
                Err(self.fatal(
                    Diagnostic::new(&E0101, what)
                        .at(t.span)
                        .help("write `expects` and `ensures` on the lines between the `def` line and the first statement, and `invariant` among a type's declarations (SPEC §3, \"Contracts\")"),
                ))
            }
            Tok::Const(_) if ctx == Ctx::Enum && self.peek().line_start => self.enum_member(start),
            Tok::Ident(s) if excluded_statement(s).is_some() && !self.is_local(s) => {
                let (msg, help) = excluded_statement(s).expect("checked");
                Err(self.fatal(Diagnostic::new(&E0108, msg).at(t.span).help(help)))
            }
            _ => {
                if matches!(ctx, Ctx::Type | Ctx::Enum) {
                    // Constants are the only other thing allowed in a type body.
                    if let Tok::Const(_) = t.tok
                        && self.peek_at(1).is_op("=")
                    {
                        return self.expr_statement();
                    }
                    if let Tok::Field(name) = &t.tok {
                        let _ = name;
                    }
                    let what = if ctx == Ctx::Enum {
                        "an enum"
                    } else {
                        "a type"
                    };
                    return Err(self.fatal(
                        Diagnostic::new(
                            &E0101,
                            format!("only declarations can appear in {what} body"),
                        )
                        .at(t.span)
                        .help("put code inside a method"),
                    ));
                }
                self.expr_statement()
            }
        }
    }

    /// What follows `private` or `private(drop)` (SPEC §3): a method, an
    /// accessor, `new`, a type, an alias or a constant.
    fn private(&mut self, annotations: Vec<Annotation>, start: u32, ctx: Ctx) -> PResult<Expr> {
        self.bump();
        // `private(drop)`: drop-private, where `private` alone would mean
        // the type.
        let mut drop = None;
        if self.at_op("(") && !self.peek().space_before {
            let open = self.bump();
            if !self.at_ident("drop") {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "`private(...)` takes only `drop`")
                        .at(self.peek().span)
                        .help("write `private(drop)` for the drop, or `private` alone"),
                ));
            }
            self.bump();
            let close = self.expect_op(")")?;
            drop = Some(Span::new(
                self.file,
                open.span.start as usize,
                close.span.end as usize,
            ));
        }
        // `private(drop)` where `private` already means the drop: a soft
        // error whose fix removes `(drop)`.
        let redundant = |p: &mut Self, what: &str| {
            if let Some(d) = drop {
                p.soft(
                    Diagnostic::new(
                        &E0101,
                        format!("`private` on {what} already means its drop"),
                    )
                    .at(d)
                    .label("not needed here")
                    .help("`private(drop)` is for methods, accessors and `new` in a type, where `private` alone means the type")
                    .fix("remove `(drop)`", d, "", Applicability::Auto),
                );
            }
        };
        if self.at_ident("new") {
            let nt = self.bump();
            if ctx != Ctx::Type {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "`private new` belongs in a struct or class body")
                        .at(Span::new(self.file, start as usize, nt.span.end as usize)),
                ));
            }
            return Ok(Expr::new(
                ExprKind::PrivateNew {
                    drop: drop.is_some(),
                },
                self.span_from(start),
            ));
        }
        if matches!(ctx, Ctx::Type | Ctx::Enum)
            && let Tok::Ident(s) = &self.peek().tok
            && matches!(s.as_str(), "getter" | "setter" | "property")
        {
            let word = s.clone();
            let kind = match s.as_str() {
                "getter" => AccessorKind::Getter,
                "setter" => AccessorKind::Setter,
                _ => AccessorKind::Property,
            };
            let kw = self.bump();
            if drop.is_none() {
                self.soft(
                    Diagnostic::new(&E0101, format!("`private {word}` would hide the accessors from everyone but the type, which reads the field already"))
                        .at(Span::new(self.file, start as usize, kw.span.end as usize))
                        .help("write `private(drop)` to keep the accessors within the drop, or declare just the field: `@name : Type`"),
                );
            }
            let mut e = self.field(annotations, Some(kind), start)?;
            if let ExprKind::FieldDecl(f) = &mut e.kind {
                f.private_drop = drop.is_some();
            }
            return Ok(e);
        }
        // A constant: `private NAME = value`.
        if matches!(self.peek().tok, Tok::Const(_)) && self.peek_at(1).is_op("=") {
            if ctx == Ctx::Code {
                return Err(self.fatal(
                    Diagnostic::new(
                        &E0101,
                        "a `private` constant belongs at the top level or in a type",
                    )
                    .at(self.peek().span),
                ));
            }
            redundant(self, "a constant");
            if !annotations.is_empty() {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "an annotation must come before a declaration")
                        .at(annotations[0].span)
                        .label("annotates nothing")
                        .help("put it directly above a `def`, type, field or enum member"),
                ));
            }
            let inner = self.expr_statement()?;
            return Ok(Expr::new(
                ExprKind::PrivateConst(Box::new(inner)),
                self.span_from(start),
            ));
        }
        let is_abstract = self.eat_kw("abstract");
        let is_override = !is_abstract
            && matches!(&self.peek().tok, Tok::Ident(s) if s == "override")
            && self.peek_at(1).is_kw("def");
        if is_override {
            self.bump();
        }
        match self.peek().tok {
            Tok::Kw("def") => {
                if !matches!(ctx, Ctx::Type | Ctx::Enum) {
                    redundant(self, "a top-level `def`");
                }
                let mut e = self.def(annotations, true, is_abstract, start, ctx)?;
                if let ExprKind::Def(d) = &mut e.kind {
                    d.private_drop = drop.is_some() && matches!(ctx, Ctx::Type | Ctx::Enum);
                    d.is_override = is_override;
                }
                Ok(e)
            }
            Tok::Kw("struct") | Tok::Kw("class") | Tok::Kw("module") if !is_override => {
                redundant(self, "a type");
                self.type_decl(annotations, true, is_abstract, start)
            }
            Tok::Kw("enum") if !is_abstract && !is_override => {
                redundant(self, "an enum");
                self.enum_decl(annotations, true, start)
            }
            Tok::Kw("alias") if !is_abstract && !is_override => {
                redundant(self, "an alias");
                self.alias(true, start)
            }
            _ => {
                Err(self
                    .unexpected("`def`, a type declaration, `alias` or a constant after `private`"))
            }
        }
    }

    /// `test "name" do ... end`, `property "name" do |n : Int64| ... end`
    /// or `fuzz "name" do |data : Array(UInt8)| ... end`.
    fn test_block(&mut self, ctx: Ctx, start: u32) -> PResult<Expr> {
        let kw = self.bump();
        let kind = match &kw.tok {
            Tok::Ident(w) if w == "property" => TestKind::Property,
            Tok::Ident(w) if w == "fuzz" => TestKind::Fuzz,
            _ => TestKind::Test,
        };
        if ctx != Ctx::File {
            return Err(self.fatal(
                Diagnostic::new(&E0101, "tests go at the top level of a file")
                    .at(kw.span)
                    .help("move the `test` block out of the method or type, next to it"),
            ));
        }
        let t = self.bump();
        let name = match &t.tok {
            Tok::Str(parts) => match parts.as_slice() {
                [crate::lexer::LexPart::Text(s)] => s.clone(),
                _ => {
                    return Err(self.fatal(
                        Diagnostic::new(&E0101, "a test's name can't use interpolation").at(t.span),
                    ));
                }
            },
            _ => unreachable!("checked by caller"),
        };
        if !self.at_kw("do") {
            return Err(self.fatal(
                Diagnostic::new(&E0101, "expected `do` after the test's name")
                    .at(self.peek().span)
                    .help("write `test \"name\" do ... end`"),
            ));
        }
        let do_tok = self.bump();
        self.push_scope(true);
        let mut params = Vec::new();
        if kind != TestKind::Test {
            if !self.at_op("|") {
                self.pop_scope();
                return Err(self.fatal(
                    Diagnostic::new(
                        &E0101,
                        format!("a `{}` block takes typed inputs", kind.keyword()),
                    )
                    .at(self.peek().span)
                    .help(if kind == TestKind::Fuzz {
                        "write `fuzz \"name\" do |data : Array(UInt8)| ... end`"
                    } else {
                        "write `property \"name\" do |n : Int64| ... end`"
                    }),
                ));
            }
            self.bump();
            loop {
                let p_start = self.peek().span.start;
                let t2 = self.peek().clone();
                let name = match &t2.tok {
                    Tok::Ident(n) => {
                        self.bump();
                        Name {
                            text: n.clone(),
                            span: t2.span,
                        }
                    }
                    Tok::Label(n) => {
                        self.bump();
                        Name {
                            text: n.clone(),
                            span: Span::new(
                                self.file,
                                t2.span.start as usize,
                                t2.span.end as usize - 1,
                            ),
                        }
                    }
                    _ => {
                        self.pop_scope();
                        return Err(self.unexpected("an input's name"));
                    }
                };
                if !matches!(t2.tok, Tok::Label(_)) && !self.eat_op(":") {
                    self.pop_scope();
                    return Err(self.fatal(
                        Diagnostic::new(&E0101, "each input needs a type: `|n : Int64|`")
                            .at(self.peek().span),
                    ));
                }
                self.declare(&name.text);
                let ty = self.ty_single_for_constraint()?;
                params.push(Param {
                    name,
                    mode: Mode::Borrow,
                    splat: false,
                    ty: Some(ty),
                    default: None,
                    span: self.span_from(p_start),
                });
                if !self.eat_op(",") {
                    break;
                }
            }
            if let Err(e) = self.expect_op("|") {
                self.pop_scope();
                return Err(e);
            }
        }
        let body = self.body(Ctx::Code);
        self.pop_scope();
        let body = body?;
        self.expect_end(&do_tok)?;
        Ok(Expr::new(
            ExprKind::Test {
                kind,
                name,
                name_span: t.span,
                params,
                body,
            },
            self.span_from(start),
        ))
    }

    /// `@[Name(args)]` lines.
    fn annotations(&mut self) -> PResult<Vec<Annotation>> {
        let mut out = Vec::new();
        while matches!(self.peek().tok, Tok::AnnotationStart) {
            let start = self.bump().span.start;
            let path = self.path()?;
            let args = if self.at_op("(") && !self.peek().space_before {
                self.bump();
                Some(self.call_args(")")?)
            } else {
                None
            };
            self.expect_op("]")?;
            out.push(Annotation {
                path,
                args,
                span: self.span_from(start),
            });
            if !self.at_newline() {
                return Err(self.unexpected("a new line after the annotation"));
            }
            self.skip_newlines();
        }
        Ok(out)
    }

    fn require(&mut self, ctx: Ctx, start: u32) -> PResult<Expr> {
        self.bump();
        let t = self.peek().clone();
        let path = match &t.tok {
            Tok::Str(parts) => match parts.as_slice() {
                [crate::lexer::LexPart::Text(s)] => s.clone(),
                _ => {
                    return Err(self.fatal(
                        Diagnostic::new(&E0101, "a require path can't use interpolation")
                            .at(t.span),
                    ));
                }
            },
            _ => return Err(self.unexpected("a string naming what to require")),
        };
        self.bump();
        let span = self.span_from(start);
        if ctx != Ctx::File {
            self.soft(
                Diagnostic::new(&E0215, "`require` must be at the top of the file")
                    .at(span)
                    .label("inside a declaration")
                    .help("move it to the top of the file, before any other code"),
            );
        } else if self.seen_code {
            self.soft(
                Diagnostic::new(&E0215, "requires must come before any other code")
                    .at(span)
                    .label("after other code")
                    .help("move it up with the other requires, so the top of the file lists everything it depends on"),
            );
        }
        Ok(Expr::new(
            ExprKind::Require {
                path,
                path_span: t.span,
            },
            span,
        ))
    }

    fn alias(&mut self, private: bool, start: u32) -> PResult<Expr> {
        self.bump();
        let name = self.const_name("the alias name")?;
        self.expect_op("=")?;
        let ty = self.ty()?;
        Ok(Expr::new(
            ExprKind::Alias { name, ty, private },
            self.span_from(start),
        ))
    }

    fn const_name(&mut self, what: &str) -> PResult<Name> {
        let t = self.peek().clone();
        match t.tok {
            Tok::Const(n) => {
                self.bump();
                Ok(Name {
                    text: n,
                    span: t.span,
                })
            }
            Tok::Ident(n) => {
                // Lowercase type name: parse it and let the naming check report it.
                self.bump();
                Ok(Name {
                    text: n,
                    span: t.span,
                })
            }
            _ => Err(self.unexpected(what)),
        }
    }

    /// A `:` that must have a space before it. Reports a soft error and
    /// continues if the previous token was a label (`x: Int64`).
    pub(crate) fn type_colon(&mut self, label_span: Option<Span>) -> PResult<()> {
        if let Some(span) = label_span {
            // The `:` was part of a label token.
            let colon = Span::new(self.file, span.end as usize - 1, span.end as usize);
            self.soft(
                Diagnostic::new(&E0101, "missing space before `:` in a type annotation")
                    .at(colon)
                    .fix(
                        "add a space",
                        Span::at(self.file, colon.start as usize),
                        " ",
                        Applicability::Auto,
                    ),
            );
            return Ok(());
        }
        if self.at_op(":") {
            self.bump();
            return Ok(());
        }
        Err(self.unexpected("`:` and a type"))
    }

    // ----- def -----

    fn def(
        &mut self,
        annotations: Vec<Annotation>,
        private: bool,
        is_abstract: bool,
        start: u32,
        ctx: Ctx,
    ) -> PResult<Expr> {
        let def_tok = self.bump();
        let mut class_method = false;
        if self.at_kw("self") && self.peek_at(1).is_op(".") {
            self.bump();
            self.bump();
            class_method = true;
        }
        let (name, label) = self.method_name()?;
        if name.text == "initialize" && !class_method {
            self.soft(
                Diagnostic::new(&E0108, "`initialize` isn't in Rain")
                    .at(name.span)
                    .help("structs and classes get a memberwise `new` from their fields; write custom constructors as `def self.name(...)` methods that call `new`"),
            );
        }
        self.push_scope(true);
        let result = self.def_rest(
            annotations,
            private,
            is_abstract,
            start,
            class_method,
            name,
            label,
            &def_tok,
            ctx,
        );
        self.pop_scope();
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn def_rest(
        &mut self,
        annotations: Vec<Annotation>,
        private: bool,
        is_abstract: bool,
        start: u32,
        class_method: bool,
        name: Name,
        label: Option<Span>,
        def_tok: &crate::lexer::Token,
        _ctx: Ctx,
    ) -> PResult<Expr> {
        let mut params = Vec::new();
        let mut block_param = None;
        let mut parens = false;
        if label.is_none() && self.at_op("(") && !self.peek().space_before {
            self.bump();
            parens = true;
            let (p, b) = self.def_params()?;
            params = p;
            block_param = b;
        }
        let ret = if label.is_some() || (self.at_op(":") && self.peek().space_before) {
            self.type_colon(label)?;
            Some(self.ty()?)
        } else if self.at_op(":") {
            let colon = self.peek().span;
            self.bump();
            self.soft(
                Diagnostic::new(&E0101, "missing space before `:` in a return type")
                    .at(colon)
                    .fix(
                        "add a space",
                        Span::at(self.file, colon.start as usize),
                        " ",
                        Applicability::Auto,
                    ),
            );
            Some(self.ty()?)
        } else {
            None
        };
        let mut forall = Vec::new();
        if self.eat_kw("forall") {
            loop {
                forall.push(self.type_param()?);
                if !self.eat_op(",") {
                    break;
                }
            }
        }
        let mut contracts = Vec::new();
        let (body, one_line) = if is_abstract {
            if self.at_op("=") {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "an abstract method has no body").at(self.peek().span),
                ));
            }
            // Its clauses, on the lines after the signature (no `end`).
            let saved = self.pos;
            self.skip_newlines();
            if self.at_clause(false) {
                contracts = self.clauses()?;
            } else {
                self.pos = saved;
            }
            (Vec::new(), false)
        } else if self.at_op("=") {
            self.bump();
            self.skip_newlines();
            let saved = self.stmt_start.take();
            let e = self.expr()?;
            self.stmt_start = saved;
            (vec![e], true)
        } else {
            if !self.at_newline() && !self.at_eof() {
                return Err(self.unexpected("a new line or `=` after the method signature"));
            }
            self.skip_newlines();
            if self.at_clause(false) {
                contracts = self.clauses()?;
            }
            let body = self.body(Ctx::Code)?;
            self.expect_end(def_tok)?;
            (body, false)
        };
        let def = Def {
            annotations,
            private,
            private_drop: false,
            is_abstract,
            is_override: false,
            class_method,
            name,
            parens,
            params,
            block_param,
            ret,
            forall,
            body,
            one_line,
            contracts,
        };
        Ok(Expr::new(
            ExprKind::Def(Box::new(def)),
            self.span_from(start),
        ))
    }

    /// Whether a contract clause starts here: `expects`, `ensures` (or,
    /// with `invariant`, also `invariant`), maybe after `dev`, followed on
    /// the same line by its condition. A local of that name, or the word
    /// used as a name (`expects = 1`, `expects.size`, `expects(x)`), isn't
    /// one.
    pub(crate) fn at_clause(&self, invariant: bool) -> bool {
        let mut i = 0;
        if matches!(&self.peek().tok, Tok::Ident(s) if s == "dev")
            && matches!(&self.peek_at(1).tok, Tok::Ident(_))
            && self.peek_at(1).space_before
        {
            i = 1;
        }
        let word = match &self.peek_at(i).tok {
            Tok::Ident(s) => s.as_str(),
            _ => return false,
        };
        let ok = matches!(word, "expects" | "ensures") || (invariant && word == "invariant");
        if !ok || self.is_local(word) {
            return false;
        }
        let next = self.peek_at(i + 1);
        next.space_before
            && !matches!(next.tok, Tok::Newline | Tok::Eof)
            && !next.is_op("=")
            && !matches!(&next.tok, Tok::Op(o) if o.ends_with('=') && !matches!(*o, "==" | "!=" | "<=" | ">=" | "==="))
    }

    /// Contract clauses, one per line, while they continue.
    fn clauses(&mut self) -> PResult<Vec<Expr>> {
        let mut out = Vec::new();
        loop {
            out.push(self.clause()?);
            if !self.at_newline() && !self.at_eof() {
                return Err(self.unexpected("the end of the clause"));
            }
            let saved = self.pos;
            self.skip_newlines();
            if !self.at_clause(false) {
                self.pos = saved;
                return Ok(out);
            }
        }
    }

    /// One clause: `[dev] expects|ensures|invariant cond[, "message"]`.
    pub(crate) fn clause(&mut self) -> PResult<Expr> {
        let start = self.peek().span.start;
        let dev = self.at_ident("dev");
        if dev {
            self.bump();
        }
        let kw = self.bump();
        let kind = match &kw.tok {
            Tok::Ident(s) if s == "expects" => ClauseKind::Expects,
            Tok::Ident(s) if s == "ensures" => ClauseKind::Ensures,
            _ => ClauseKind::Invariant,
        };
        let saved = self.stmt_start.take();
        let cond = self.expr();
        self.stmt_start = saved;
        let cond = cond?;
        let message = if self.eat_op(",") {
            let m = self.expr()?;
            let plain = matches!(&m.kind, ExprKind::Str(lit)
                if lit.parts.iter().all(|p| matches!(p, StrPart::Text(_))));
            if !plain {
                self.soft(
                    Diagnostic::new(&E0101, "a contract's message is a plain string literal")
                        .at(m.span)
                        .help("write the message as `\"...\"`, without interpolation"),
                );
            }
            Some(m)
        } else {
            None
        };
        let (a, b) = (cond.span.start as usize, cond.span.end as usize);
        let text = if cond.span.file == self.file && b <= self.src.len() && a < b {
            self.src[a..b].to_string()
        } else {
            crate::print::expr(&cond)
        };
        Ok(Expr::new(
            ExprKind::Contract(Box::new(Clause {
                kind,
                dev,
                cond,
                message,
                text,
            })),
            self.span_from(start),
        ))
    }

    /// The method name after `def`; returns the label span when it was
    /// written `name:` (missing space before the return type's colon).
    fn method_name(&mut self) -> PResult<(Name, Option<Span>)> {
        let t = self.peek().clone();
        match &t.tok {
            Tok::Ident(n) => {
                self.bump();
                // Setter: `def name=(value)`.
                if self.at_op("=") && !self.peek().space_before && self.peek_at(1).is_op("(") {
                    let eq = self.bump();
                    return Ok((
                        Name {
                            text: format!("{n}="),
                            span: Span::new(self.file, t.span.start as usize, eq.span.end as usize),
                        },
                        None,
                    ));
                }
                Ok((
                    Name {
                        text: n.clone(),
                        span: t.span,
                    },
                    None,
                ))
            }
            Tok::Label(n) => {
                self.bump();
                let span = Span::new(self.file, t.span.start as usize, t.span.end as usize - 1);
                Ok((
                    Name {
                        text: n.clone(),
                        span,
                    },
                    Some(t.span),
                ))
            }
            Tok::Op("[") => {
                self.bump();
                let close = self.expect_op("]")?;
                let mut text = "[]".to_string();
                let mut end = close.span.end;
                if (self.at_op("?") || self.at_op("=")) && !self.peek().space_before {
                    let s = self.bump();
                    text.push_str(if s.is_op("?") { "?" } else { "=" });
                    end = s.span.end;
                }
                Ok((
                    Name {
                        text,
                        span: Span::new(self.file, t.span.start as usize, end as usize),
                    },
                    None,
                ))
            }
            Tok::Op(op)
                if [
                    "+", "-", "*", "/", "//", "%", "**", "&", "|", "^", "<<", ">>", "==", "!=",
                    "<", "<=", ">", ">=", "<=>", "===", "=~", "!~", "!", "~", "&+", "&-", "&*",
                ]
                .contains(op) =>
            {
                self.bump();
                Ok((
                    Name {
                        text: op.to_string(),
                        span: t.span,
                    },
                    None,
                ))
            }
            Tok::Kw(k) => {
                // Keywords are allowed as method names (`def end`), rarely useful.
                self.bump();
                Ok((
                    Name {
                        text: k.to_string(),
                        span: t.span,
                    },
                    None,
                ))
            }
            Tok::Const(n) => {
                self.bump();
                Ok((
                    Name {
                        text: n.clone(),
                        span: t.span,
                    },
                    None,
                ))
            }
            _ => Err(self.unexpected("a method name")),
        }
    }

    /// Parameters after `(` up to and including `)`.
    fn def_params(&mut self) -> PResult<(Vec<Param>, Option<BlockParam>)> {
        let mut params = Vec::new();
        let mut block = None;
        self.skip_newlines();
        while !self.at_op(")") {
            if self.at_op("&") {
                let start = self.bump().span.start;
                let name = match self.peek().tok.clone() {
                    Tok::Ident(n) => {
                        let s = self.bump().span;
                        self.declare(&n);
                        Some((Name { text: n, span: s }, None))
                    }
                    Tok::Label(n) => {
                        let s = self.bump().span;
                        self.declare(&n);
                        Some((
                            Name {
                                text: n,
                                span: Span::new(self.file, s.start as usize, s.end as usize - 1),
                            },
                            Some(s),
                        ))
                    }
                    _ => None,
                };
                let label = name.as_ref().and_then(|(_, l)| *l);
                let ty = if label.is_some() || self.at_op(":") {
                    self.type_colon(label)?;
                    Some(self.ty()?)
                } else {
                    None
                };
                block = Some(BlockParam {
                    name: name.map(|(n, _)| n),
                    ty,
                    span: self.span_from(start),
                });
                self.skip_newlines();
                if !self.at_op(")") {
                    return Err(self.unexpected("`)`: the block parameter must be last"));
                }
                break;
            }
            params.push(self.param(true)?);
            self.skip_newlines();
            if !self.eat_op(",") {
                break;
            }
            self.skip_newlines();
        }
        self.skip_newlines();
        self.expect_op(")")?;
        Ok((params, block))
    }

    /// Parameters after `(` up to `)`, without a block parameter (procs, enum payloads).
    pub(crate) fn params_until_close(&mut self, allow_modes: bool) -> PResult<Vec<Param>> {
        let mut params = Vec::new();
        self.skip_newlines();
        while !self.at_op(")") {
            params.push(self.param(allow_modes)?);
            self.skip_newlines();
            if !self.eat_op(",") {
                break;
            }
            self.skip_newlines();
        }
        self.skip_newlines();
        self.expect_op(")")?;
        Ok(params)
    }

    fn param(&mut self, allow_modes: bool) -> PResult<Param> {
        let start = self.peek().span.start;
        let mut mode = Mode::Borrow;
        if allow_modes
            && let Tok::Ident(w) = &self.peek().tok
            && (w == "mut" || w == "own")
            && matches!(
                self.peek_at(1).tok,
                Tok::Ident(_) | Tok::Label(_) | Tok::Op("*")
            )
        {
            mode = if w == "mut" { Mode::Mut } else { Mode::Own };
            self.bump();
        }
        let splat = self.eat_op("*");
        let t = self.peek().clone();
        let (name, label) = match &t.tok {
            Tok::Ident(n) => {
                self.bump();
                (
                    Name {
                        text: n.clone(),
                        span: t.span,
                    },
                    None,
                )
            }
            Tok::Label(n) => {
                self.bump();
                (
                    Name {
                        text: n.clone(),
                        span: Span::new(self.file, t.span.start as usize, t.span.end as usize - 1),
                    },
                    Some(t.span),
                )
            }
            Tok::Field(n) => {
                return Err(self.fatal(
                    Diagnostic::new(
                        &E0108,
                        format!("parameters can't set fields directly (`@{n}`)"),
                    )
                    .at(t.span)
                    .help("Rain has no `initialize`; the generated `new` takes each field by name"),
                ));
            }
            _ => return Err(self.unexpected_name("a parameter name", "a parameter")),
        };
        self.declare(&name.text);
        let ty = if label.is_some() || self.at_op(":") {
            self.type_colon(label)?;
            Some(self.ty()?)
        } else {
            None
        };
        let default = if self.eat_op("=") {
            let saved = self.stmt_start.take();
            let e = self.expr()?;
            self.stmt_start = saved;
            Some(e)
        } else {
            None
        };
        Ok(Param {
            name,
            mode,
            splat,
            ty,
            default,
            span: self.span_from(start),
        })
    }

    /// `T` or `T : Constraint & Other`.
    pub(crate) fn type_param(&mut self) -> PResult<TypeParam> {
        let t = self.peek().clone();
        let (name, label) = match &t.tok {
            Tok::Const(n) => {
                self.bump();
                (
                    Name {
                        text: n.clone(),
                        span: t.span,
                    },
                    None,
                )
            }
            Tok::Label(n) => {
                self.bump();
                (
                    Name {
                        text: n.clone(),
                        span: Span::new(self.file, t.span.start as usize, t.span.end as usize - 1),
                    },
                    Some(t.span),
                )
            }
            _ => return Err(self.unexpected("a type parameter name")),
        };
        let mut constraints = Vec::new();
        if label.is_some() || (self.at_op(":") && self.peek().space_before) {
            self.type_colon(label)?;
            constraints.push(self.ty_single_for_constraint()?);
            while self.at_op("&") {
                self.bump();
                constraints.push(self.ty_single_for_constraint()?);
            }
        }
        Ok(TypeParam { name, constraints })
    }

    // ----- types -----

    fn type_decl(
        &mut self,
        annotations: Vec<Annotation>,
        private: bool,
        is_abstract: bool,
        start: u32,
    ) -> PResult<Expr> {
        let kw_tok = self.bump();
        let keyword = match kw_tok.tok {
            Tok::Kw("struct") => TypeKeyword::Struct,
            Tok::Kw("class") => TypeKeyword::Class,
            _ => TypeKeyword::Module,
        };
        let name = self.const_name("a type name")?;
        let mut params = Vec::new();
        if self.at_op("(") && !self.peek().space_before {
            self.bump();
            loop {
                params.push(self.type_param()?);
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op(")")?;
        }
        let parent = if self.at_op("<") {
            self.bump();
            Some(self.ty()?)
        } else {
            None
        };
        if !self.at_newline() {
            return Err(self.unexpected("a new line after the type's name"));
        }
        self.push_scope(true);
        let body = self.body(Ctx::Type)?;
        self.pop_scope();
        self.expect_end(&kw_tok)?;
        let decl = TypeDecl {
            annotations,
            keyword,
            private,
            is_abstract,
            name,
            params,
            parent,
            body,
        };
        Ok(Expr::new(
            ExprKind::TypeDecl(Box::new(decl)),
            self.span_from(start),
        ))
    }

    fn enum_decl(
        &mut self,
        annotations: Vec<Annotation>,
        private: bool,
        start: u32,
    ) -> PResult<Expr> {
        let kw_tok = self.bump();
        let name = self.const_name("an enum name")?;
        let base = if self.at_op(":") {
            self.bump();
            Some(self.ty()?)
        } else {
            None
        };
        if !self.at_newline() {
            return Err(self.unexpected("a new line after the enum's name"));
        }
        self.push_scope(true);
        let body = self.body(Ctx::Enum)?;
        self.pop_scope();
        self.expect_end(&kw_tok)?;
        let decl = EnumDecl {
            annotations,
            private,
            name,
            base,
            body,
        };
        Ok(Expr::new(
            ExprKind::Enum(Box::new(decl)),
            self.span_from(start),
        ))
    }

    fn enum_member(&mut self, start: u32) -> PResult<Expr> {
        let t = self.bump();
        let Tok::Const(text) = t.tok else {
            unreachable!("checked by caller")
        };
        let name = Name { text, span: t.span };
        let mut fields = None;
        let mut value = None;
        if self.at_op("(") && !self.peek().space_before {
            self.bump();
            fields = Some(self.params_until_close(false)?);
        } else if self.eat_op("=") {
            let saved = self.stmt_start.take();
            value = Some(self.expr()?);
            self.stmt_start = saved;
        }
        Ok(Expr::new(
            ExprKind::EnumMember(Box::new(EnumMember {
                name,
                value,
                fields,
            })),
            self.span_from(start),
        ))
    }

    fn field(
        &mut self,
        annotations: Vec<Annotation>,
        accessor: Option<AccessorKind>,
        start: u32,
    ) -> PResult<Expr> {
        let t = self.peek().clone();
        let (name, label) = match (&t.tok, accessor) {
            (Tok::Field(n), None) => {
                self.bump();
                (
                    Name {
                        text: n.clone(),
                        span: t.span,
                    },
                    None,
                )
            }
            (Tok::Ident(n), Some(_)) => {
                self.bump();
                (
                    Name {
                        text: n.clone(),
                        span: t.span,
                    },
                    None,
                )
            }
            // `getter private : Bool`: a keyword can name a field (SPEC §3,
            // Q12); `end` only when its type follows (Range's `begin` and
            // `end`), since it may close the type.
            (Tok::Kw(k), Some(_))
                if *k != "end" || matches!(&self.peek_at(1).tok, Tok::Op(":")) =>
            {
                let k = k.to_string();
                self.bump();
                (
                    Name {
                        text: k,
                        span: t.span,
                    },
                    None,
                )
            }
            (Tok::Label(n), Some(_)) => {
                self.bump();
                (
                    Name {
                        text: n.clone(),
                        span: Span::new(self.file, t.span.start as usize, t.span.end as usize - 1),
                    },
                    Some(t.span),
                )
            }
            (Tok::Field(n), Some(kind)) => {
                return Err(self.fatal(
                    Diagnostic::new(
                        &E0101,
                        format!("write `{} {n}`, without the `@`", kind.text()),
                    )
                    .at(t.span)
                    .fix(
                        "remove the `@`",
                        Span::new(self.file, t.span.start as usize, t.span.start as usize + 1),
                        "",
                        Applicability::Auto,
                    ),
                ));
            }
            _ => return Err(self.unexpected("a field name")),
        };
        if label.is_none() && !self.at_op(":") {
            let shown = match accessor {
                Some(k) => format!("{} {}", k.text(), name.text),
                None => format!("@{}", name.text),
            };
            if self.at_op("=") {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, format!("`{shown}` needs a type"))
                        .at(name.span)
                        .help(format!(
                            "declare fields with a type: `{shown} : Type = value`"
                        )),
                ));
            }
            return Err(self.fatal(
                Diagnostic::new(&E0101, format!("`{shown}` needs a type"))
                    .at(name.span)
                    .help(format!("write `{shown} : Type`")),
            ));
        }
        if label.is_none() && !self.peek().space_before {
            let colon = self.peek().span;
            self.soft(
                Diagnostic::new(&E0101, "missing space before `:` in a type annotation")
                    .at(colon)
                    .fix(
                        "add a space",
                        Span::at(self.file, colon.start as usize),
                        " ",
                        Applicability::Auto,
                    ),
            );
            self.bump();
        } else {
            self.type_colon(label)?;
        }
        let ty = self.ty()?;
        let default = if self.eat_op("=") {
            self.skip_newlines();
            let saved = self.stmt_start.take();
            let e = self.expr()?;
            self.stmt_start = saved;
            Some(e)
        } else {
            None
        };
        let field = Field {
            annotations,
            accessor,
            private_drop: false,
            name,
            ty,
            default,
        };
        Ok(Expr::new(
            ExprKind::FieldDecl(Box::new(field)),
            self.span_from(start),
        ))
    }

    fn delegate(&mut self, start: u32) -> PResult<Expr> {
        self.bump();
        let mut methods = Vec::new();
        loop {
            let t = self.peek().clone();
            match &t.tok {
                Tok::Ident(n) => {
                    self.bump();
                    methods.push(Name {
                        text: n.clone(),
                        span: t.span,
                    });
                    self.expect_op(",")?;
                }
                Tok::Label(l) if l == "to" => {
                    self.bump();
                    break;
                }
                _ => return Err(self.unexpected("a method name or `to:`")),
            }
        }
        if methods.is_empty() {
            return Err(self.fatal(
                Diagnostic::new(&E0101, "`delegate` needs at least one method name")
                    .at(self.span_from(start))
                    .help("write `delegate size, empty?, to: @items`"),
            ));
        }
        let saved = self.stmt_start.take();
        let to = self.expr()?;
        self.stmt_start = saved;
        Ok(Expr::new(
            ExprKind::Delegate {
                methods,
                to: Box::new(to),
            },
            self.span_from(start),
        ))
    }

    // ----- lib -----

    fn lib(&mut self, annotations: Vec<Annotation>, start: u32) -> PResult<Expr> {
        let kw_tok = self.bump();
        let name = self.const_name("the lib's name")?;
        if !self.at_newline() {
            return Err(self.unexpected("a new line after the lib's name"));
        }
        let mut funs = Vec::new();
        let mut items = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_kw("end") || self.at_eof() {
                break;
            }
            let item_start = self.peek().span.start;
            if self.at_kw("struct") {
                items.push(self.lib_struct(item_start)?);
                continue;
            }
            if self.at_kw("alias") {
                items.push(self.alias(false, item_start)?);
                if !self.at_newline() {
                    return Err(self.unexpected("a new line after the alias"));
                }
                continue;
            }
            let fun_annotations = self.annotations()?;
            if !self.at_kw("fun") {
                if self.at_ident("type") || self.at_kw("enum") {
                    return Err(self.fatal(
                        Diagnostic::new(&E0002, "`lib` blocks take `fun`, `struct` and `alias` declarations; C enums and `type` aren't supported yet")
                            .at(self.peek().span),
                    ));
                }
                return Err(self.unexpected("`fun`, `struct`, `alias` or `end`"));
            }
            self.bump();
            let t = self.peek().clone();
            let fname = match &t.tok {
                Tok::Ident(n) | Tok::Const(n) => {
                    self.bump();
                    Name {
                        text: n.clone(),
                        span: t.span,
                    }
                }
                _ => return Err(self.unexpected("a C function name")),
            };
            // `fun context_create = LLVMContextCreate(...)`.
            let c_name = if self.at_op("=") {
                self.bump();
                let t = self.peek().clone();
                match &t.tok {
                    Tok::Ident(n) | Tok::Const(n) => {
                        self.bump();
                        Some(Name {
                            text: n.clone(),
                            span: t.span,
                        })
                    }
                    _ => return Err(self.unexpected("the C function's name after `=`")),
                }
            } else {
                None
            };
            let mut params = Vec::new();
            let mut variadic = false;
            if self.at_op("(") {
                self.bump();
                self.skip_newlines();
                while !self.at_op(")") {
                    if self.at_op("...") {
                        self.bump();
                        variadic = true;
                        self.skip_newlines();
                        break;
                    }
                    let t = self.peek().clone();
                    let param = match &t.tok {
                        Tok::Ident(n) => {
                            self.bump();
                            self.type_colon(None)?;
                            (
                                Some(Name {
                                    text: n.clone(),
                                    span: t.span,
                                }),
                                self.ty()?,
                            )
                        }
                        Tok::Label(n) => {
                            self.bump();
                            self.type_colon(Some(t.span))?;
                            (
                                Some(Name {
                                    text: n.clone(),
                                    span: Span::new(
                                        self.file,
                                        t.span.start as usize,
                                        t.span.end as usize - 1,
                                    ),
                                }),
                                self.ty()?,
                            )
                        }
                        _ => (None, self.ty()?),
                    };
                    params.push(param);
                    self.skip_newlines();
                    if !self.eat_op(",") {
                        break;
                    }
                    self.skip_newlines();
                }
                self.expect_op(")")?;
            }
            let ret = if self.at_op(":") {
                self.bump();
                Some(self.ty()?)
            } else {
                None
            };
            funs.push(Fun {
                annotations: fun_annotations,
                name: fname,
                c_name,
                params,
                variadic,
                ret,
            });
            if !self.at_newline() {
                return Err(self.unexpected("a new line after the `fun` declaration"));
            }
        }
        self.expect_end(&kw_tok)?;
        Ok(Expr::new(
            ExprKind::Lib {
                annotations,
                name,
                funs,
                items,
            },
            self.span_from(start),
        ))
    }

    /// `struct Name NL (field : Type NL)* end` in a `lib` block: a C struct,
    /// whose fields are properties.
    fn lib_struct(&mut self, start: u32) -> PResult<Expr> {
        let kw_tok = self.bump();
        let name = self.const_name("the struct's name")?;
        if !self.at_newline() {
            return Err(self.unexpected("a new line after the struct's name"));
        }
        let mut body = Vec::new();
        loop {
            self.skip_newlines();
            if self.at_kw("end") || self.at_eof() {
                break;
            }
            let t = self.peek().clone();
            let fstart = t.span.start;
            let (fname, label) = match &t.tok {
                Tok::Ident(n) => {
                    self.bump();
                    (
                        Name {
                            text: n.clone(),
                            span: t.span,
                        },
                        None,
                    )
                }
                Tok::Label(n) => {
                    self.bump();
                    (
                        Name {
                            text: n.clone(),
                            span: Span::new(
                                self.file,
                                t.span.start as usize,
                                t.span.end as usize - 1,
                            ),
                        },
                        Some(t.span),
                    )
                }
                // A keyword can name a C struct's field too (SPEC §3).
                Tok::Kw(k) if matches!(&self.peek_at(1).tok, Tok::Op(":")) => {
                    let k = k.to_string();
                    self.bump();
                    (
                        Name {
                            text: k,
                            span: t.span,
                        },
                        None,
                    )
                }
                _ => {
                    return Err(self.unexpected("a field (`name : Type`) or `end`"));
                }
            };
            self.type_colon(label)?;
            let ty = self.ty()?;
            body.push(Expr::new(
                ExprKind::FieldDecl(Box::new(Field {
                    annotations: Vec::new(),
                    accessor: Some(AccessorKind::Property),
                    private_drop: false,
                    name: fname,
                    ty,
                    default: None,
                })),
                self.span_from(fstart),
            ));
            if !self.at_newline() {
                return Err(self.unexpected("a new line after the field"));
            }
        }
        self.expect_end(&kw_tok)?;
        Ok(Expr::new(
            ExprKind::TypeDecl(Box::new(TypeDecl {
                annotations: Vec::new(),
                keyword: TypeKeyword::Struct,
                private: false,
                is_abstract: false,
                name,
                params: Vec::new(),
                parent: None,
                body,
            })),
            self.span_from(start),
        ))
    }
}
