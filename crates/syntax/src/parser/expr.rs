//! Expressions, calls, blocks, literals and control flow.

use super::{Abort, Ctx, PResult, Parser, describe};
use crate::ast::*;
use crate::lexer::{Tok, Token};
use rain_diagnostics::codes::{E0002, E0101, E0107, E0108, E0418};
use rain_diagnostics::{Applicability, Diagnostic, Edit, Fix, Span};

/// Binary operator levels, lowest first.
const LEVELS: &[&[&str]] = &[
    &["||"],
    &["&&"],
    &["==", "!=", "===", "=~", "!~"],
    &["<", "<=", ">", ">=", "<=>"],
    &["|", "^"],
    &["&"],
    &["<<", ">>"],
    &["+", "-", "&+", "&-"],
    &["*", "/", "//", "%", "&*"],
    &["**", "&**"],
];

const ASSIGN_OPS: &[&str] = &[
    "+=", "-=", "*=", "/=", "//=", "%=", "**=", "<<=", ">>=", "&=", "|=", "^=", "&&=", "||=",
    "&+=", "&-=", "&*=", "&**=",
];

/// Identifiers of other languages' features Rain leaves out, with advice.
fn excluded_call(name: &str) -> Option<&'static str> {
    Some(match name {
        "raise" => {
            "Rain has no exceptions; return an error in a union (`T | MyError`) and propagate it with `try`"
        }
        "typeof" => "`typeof` isn't in Rain; write the type",
        "responds_to?" => {
            "`responds_to?` isn't in Rain; use an interface (a module with abstract methods) and `is_a?`"
        }
        "forward_missing_to" => {
            "`forward_missing_to` isn't in Rain; list the forwarded methods with `delegate`"
        }
        "uninitialized" => "`uninitialized` isn't in Rain; give the variable a value",
        _ => return None,
    })
}

impl Parser {
    // ----- statements -----

    /// An expression used as a statement: allows a command call at its head,
    /// multiple assignment and `if`/`unless` suffixes.
    pub(crate) fn expr_statement(&mut self) -> PResult<Expr> {
        let start_tok = self.pos;
        let start = self.peek().span.start;
        let saved = self.stmt_start.replace(start_tok);
        let result = self.expr_statement_inner(start);
        self.stmt_start = saved;
        result
    }

    fn expr_statement_inner(&mut self, start: u32) -> PResult<Expr> {
        // `name : Type = value`
        if let Tok::Ident(n) = self.peek().tok.clone() {
            let colon = self.peek_at(1);
            if colon.is_op(":") && colon.space_before {
                let t = self.bump();
                let name = Name {
                    text: n.clone(),
                    span: t.span,
                };
                self.bump();
                let ty = self.ty()?;
                if !self.at_op("=") {
                    return Err(self.fatal(
                        Diagnostic::new(&E0101, format!("`{}` needs a value", name.text))
                            .at(self.span_from(start))
                            .help(format!(
                                "write `{} : Type = value`; Rain has no uninitialized variables",
                                name.text
                            )),
                    ));
                }
                self.bump();
                self.skip_newlines();
                let saved = self.stmt_start.take();
                let value = self.expr()?;
                self.stmt_start = saved;
                self.declare(&name.text);
                let e = Expr::new(
                    ExprKind::LocalDecl {
                        name,
                        ty,
                        value: Box::new(value),
                    },
                    self.span_from(start),
                );
                return Ok(e);
            }
        }
        let mut e = self.expr()?;
        if self.at_op(",") && is_assignable(&e) {
            let mut targets = vec![e];
            while self.eat_op(",") {
                self.skip_newlines();
                let t = self.postfix()?;
                if !is_assignable(&t) {
                    return Err(self.fatal(
                        Diagnostic::new(&E0101, "can't assign to this")
                            .at(t.span)
                            .label("not a variable, field or index"),
                    ));
                }
                targets.push(t);
            }
            if !self.at_op("=") {
                return Err(self.unexpected("`=` in a multiple assignment"));
            }
            self.bump();
            self.skip_newlines();
            let saved = self.stmt_start.take();
            let mut values = vec![self.expr()?];
            while self.eat_op(",") {
                self.skip_newlines();
                values.push(self.expr()?);
            }
            self.stmt_start = saved;
            for t in &targets {
                if let ExprKind::Ident(n) = &t.kind {
                    let n = n.clone();
                    self.declare(&n);
                }
            }
            e = Expr::new(
                ExprKind::MultiAssign { targets, values },
                self.span_from(start),
            );
        }
        // `stmt if cond` / `stmt unless cond`.
        loop {
            let unless = if self.at_kw("if") {
                false
            } else if self.at_kw("unless") {
                true
            } else {
                break;
            };
            self.bump();
            let saved = self.stmt_start.take();
            let cond = self.expr()?;
            self.stmt_start = saved;
            let span = self.span_from(start);
            e = Expr::new(
                if unless {
                    ExprKind::Unless {
                        cond: Box::new(cond),
                        then: vec![e],
                        els: None,
                        suffix: true,
                    }
                } else {
                    ExprKind::If {
                        cond: Box::new(cond),
                        then: vec![e],
                        elsifs: Vec::new(),
                        els: None,
                        suffix: true,
                    }
                },
                span,
            );
        }
        Ok(e)
    }

    // ----- expressions -----

    /// A full expression, including assignment.
    pub(crate) fn expr(&mut self) -> PResult<Expr> {
        self.nested(|p| p.expr_inner())
    }

    fn expr_inner(&mut self) -> PResult<Expr> {
        let start = self.peek().span.start;
        let lhs = self.ternary()?;
        if self.at_op("=") {
            if !is_assignable(&lhs) {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "can't assign to this")
                        .at(lhs.span)
                        .label("not a variable, field, index, setter or constant")
                        .help("use `==` to compare"),
                ));
            }
            self.bump();
            self.skip_newlines();
            let value = self.expr()?;
            if let ExprKind::Ident(n) = &lhs.kind {
                let n = n.clone();
                self.declare(&n);
            }
            return Ok(Expr::new(
                ExprKind::Assign {
                    target: Box::new(lhs),
                    value: Box::new(value),
                },
                self.span_from(start),
            ));
        }
        if let Tok::Op(op) = self.peek().tok
            && ASSIGN_OPS.contains(&op)
        {
            if !is_assignable(&lhs) {
                return Err(
                    self.fatal(Diagnostic::new(&E0101, "can't assign to this").at(lhs.span))
                );
            }
            self.bump();
            self.skip_newlines();
            let value = self.expr()?;
            if let ExprKind::Ident(n) = &lhs.kind {
                let n = n.clone();
                self.declare(&n);
            }
            return Ok(Expr::new(
                ExprKind::OpAssign {
                    target: Box::new(lhs),
                    op: op[..op.len() - 1].to_string(),
                    value: Box::new(value),
                },
                self.span_from(start),
            ));
        }
        Ok(lhs)
    }

    fn ternary(&mut self) -> PResult<Expr> {
        let start = self.peek().span.start;
        let cond = self.range()?;
        if !self.at_op("?") {
            return Ok(cond);
        }
        self.bump();
        self.skip_newlines();
        let then = self.ternary()?;
        self.skip_newlines();
        if !self.at_op(":") {
            if matches!(self.toks[self.pos.saturating_sub(1)].tok, Tok::Label(_)) {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "put spaces around `:` in a conditional expression")
                        .at(self.toks[self.pos - 1].span)
                        .help("write `cond ? a : b`"),
                ));
            }
            return Err(self.unexpected("`:` in the conditional expression"));
        }
        self.bump();
        self.skip_newlines();
        let els = self.ternary()?;
        Ok(Expr::new(
            ExprKind::Ternary {
                cond: Box::new(cond),
                then: Box::new(then),
                els: Box::new(els),
            },
            self.span_from(start),
        ))
    }

    fn range(&mut self) -> PResult<Expr> {
        let start = self.peek().span.start;
        let from = self.binary(0)?;
        if self.at_op("..") || self.at_op("...") {
            let exclusive = self.bump().is_op("...");
            let to = if self.can_start_expr(self.pos) && !self.at_newline() {
                Some(Box::new(self.binary(0)?))
            } else {
                None
            };
            return Ok(Expr::new(
                ExprKind::Range {
                    from: Some(Box::new(from)),
                    to,
                    exclusive,
                },
                self.span_from(start),
            ));
        }
        Ok(from)
    }

    /// Binary operators by precedence climbing: operators at `min_level`
    /// or tighter. One frame per operator, not per precedence level, so
    /// deeply nested input stays shallow on the stack.
    fn binary(&mut self, min_level: usize) -> PResult<Expr> {
        let start = self.peek().span.start;
        let mut lhs = self.unary()?;
        while let Tok::Op(op) = self.peek().tok {
            let Some(level) = LEVELS.iter().position(|ops| ops.contains(&op)) else {
                break;
            };
            if level < min_level {
                break;
            }
            self.bump();
            self.skip_newlines();
            // `**` is right-associative; everything else is left-associative.
            let next = if level == LEVELS.len() - 1 {
                level
            } else {
                level + 1
            };
            let rhs = self.binary(next)?;
            let op = BinOp::from_text(op).expect("listed operator");
            lhs = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                self.span_from(start),
            );
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> PResult<Expr> {
        self.nested(|p| p.unary_inner())
    }

    fn unary_inner(&mut self) -> PResult<Expr> {
        let start = self.peek().span.start;
        let op = match self.peek().tok {
            Tok::Op("!") => Some(UnOp::Not),
            Tok::Op("~") => Some(UnOp::BitNot),
            Tok::Op("-") => Some(UnOp::Neg),
            Tok::Op("+") => Some(UnOp::Plus),
            Tok::Op("&-") => Some(UnOp::WrapNeg),
            _ => None,
        };
        if let Some(op) = op {
            self.bump();
            let expr = self.unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op,
                    expr: Box::new(expr),
                },
                self.span_from(start),
            ));
        }
        if self.at_kw("try") {
            self.bump();
            let expr = self.postfix()?;
            return Ok(Expr::new(
                ExprKind::Try(Box::new(expr)),
                self.span_from(start),
            ));
        }
        if self.at_op("..") || self.at_op("...") {
            let exclusive = self.bump().is_op("...");
            let to = self.binary(0)?;
            return Ok(Expr::new(
                ExprKind::Range {
                    from: None,
                    to: Some(Box::new(to)),
                    exclusive,
                },
                self.span_from(start),
            ));
        }
        self.postfix()
    }

    /// A primary expression followed by calls, indexing and field access.
    pub(crate) fn postfix(&mut self) -> PResult<Expr> {
        let chain_start = self.pos;
        let e = self.primary()?;
        self.postfix_from(e, chain_start)
    }

    pub(crate) fn postfix_from(&mut self, mut e: Expr, chain_start: usize) -> PResult<Expr> {
        let start = e.span.start;
        loop {
            // `.name`, possibly on the next line.
            let mut look = self.pos;
            while matches!(self.toks[look].tok, Tok::Newline) {
                look += 1;
            }
            let dot_next =
                look != self.pos && self.toks[look].is_op(".") && self.toks[look].line_start;
            if self.at_op(".") || dot_next {
                self.skip_newlines();
                self.bump();
                self.skip_newlines();
                e = self.after_dot(e, start, chain_start)?;
                continue;
            }
            if self.at_op("[") && !self.peek().space_before {
                self.bump();
                let args = self.call_args("]")?;
                let nilable = self.at_op("?") && !self.peek().space_before && {
                    self.bump();
                    true
                };
                e = Expr::new(
                    ExprKind::Index {
                        recv: Box::new(e),
                        args,
                        nilable,
                    },
                    self.span_from(start),
                );
                continue;
            }
            break;
        }
        Ok(e)
    }

    fn after_dot(&mut self, recv: Expr, start: u32, chain_start: usize) -> PResult<Expr> {
        let t = self.bump();
        match t.tok {
            Tok::Field(name) => {
                let name = Name {
                    text: name,
                    span: t.span,
                };
                Ok(Expr::new(
                    ExprKind::OtherField {
                        recv: Box::new(recv),
                        name,
                    },
                    self.span_from(start),
                ))
            }
            Tok::Ident(name) => {
                let name = Name {
                    text: name,
                    span: t.span,
                };
                self.call_rest(Some(recv), name, start, chain_start)
            }
            Tok::Label(name) => Err(self.fatal(
                Diagnostic::new(&E0101, format!("unexpected `:` after `.{name}`"))
                    .at(t.span)
                    .help("named arguments go inside parentheses: `obj.method(name: value)`"),
            )),
            _ => {
                self.pos -= 1;
                Err(self.unexpected("a method name after `.`"))
            }
        }
    }

    /// Whether the token at `idx` can start an expression.
    pub(crate) fn can_start_expr(&self, idx: usize) -> bool {
        let t = &self.toks[idx];
        match &t.tok {
            Tok::Ident(_)
            | Tok::Const(_)
            | Tok::Field(_)
            | Tok::Int(_)
            | Tok::Float(_)
            | Tok::Char(_)
            | Tok::Str(_)
            | Tok::Heredoc { .. }
            | Tok::Symbol(_)
            | Tok::Regex { .. }
            | Tok::Magic(_)
            | Tok::Label(_) => true,
            Tok::Kw(k) => matches!(
                *k,
                "nil"
                    | "true"
                    | "false"
                    | "self"
                    | "if"
                    | "unless"
                    | "case"
                    | "while"
                    | "until"
                    | "try"
                    | "yield"
            ),
            Tok::Op(o) => matches!(
                *o,
                "(" | "[" | "{" | "->" | "!" | "~" | "-" | "+" | "::" | "&-" | ".." | "..."
            ),
            _ => false,
        }
    }

    /// Whether the token at `idx` starts the single argument of a command
    /// call (`puts x`): on the same line, after a space, and not a binary
    /// operator with spaces on both sides.
    fn is_command_arg_start(&self, idx: usize) -> bool {
        let t = &self.toks[idx];
        if !t.space_before || t.line_start {
            return false;
        }
        let next = &self.toks[(idx + 1).min(self.toks.len() - 1)];
        let next_tight = !next.space_before && !matches!(next.tok, Tok::Newline | Tok::Eof);
        match &t.tok {
            Tok::Op(o) => match *o {
                "(" | "[" | "->" | "!" | "~" => true,
                "-" | "+" | "*" | "&" | "&." | "::" | "&-" | "**" => next_tight,
                _ => false,
            },
            Tok::Kw(k) => matches!(*k, "nil" | "true" | "false" | "self" | "try"),
            Tok::Ident(s) => s != "do",
            _ => self.can_start_expr(idx),
        }
    }

    /// The rest of a call after its name: arguments, block, command form.
    pub(crate) fn call_rest(
        &mut self,
        recv: Option<Expr>,
        name: Name,
        start: u32,
        chain_start: usize,
    ) -> PResult<Expr> {
        let mut args = Vec::new();
        let mut parens = false;
        let mut style = CallStyle::Normal;
        if self.at_op("(") && !self.peek().space_before {
            self.bump();
            args = self.call_args(")")?;
            parens = true;
        } else if self.is_command_arg_start(self.pos) {
            style = CallStyle::Command;
            let saved = self.stmt_start.take();
            let saved_no_do = std::mem::replace(&mut self.no_do, true);
            let first = self.arg("");
            let first = match first {
                Ok(a) => a,
                Err(e) => {
                    self.no_do = saved_no_do;
                    return Err(e);
                }
            };
            args.push(first);
            while self.at_op(",") {
                self.bump();
                self.skip_newlines();
                match self.arg("") {
                    Ok(a) => args.push(a),
                    Err(e) => {
                        self.no_do = saved_no_do;
                        return Err(e);
                    }
                }
            }
            self.no_do = saved_no_do;
            self.stmt_start = saved;
        }
        let block = self.block()?;
        if style == CallStyle::Command {
            let at_stmt_start = self.stmt_start == Some(chain_start);
            let reason = if args.len() > 1 {
                Some("a call with more than one argument needs parentheses")
            } else if block.is_some() {
                Some("a call with a block needs parentheses around its argument")
            } else if !at_stmt_start {
                Some("parentheses can be left out only when the call is a whole statement")
            } else {
                None
            };
            if let Some(reason) = reason {
                let first = args[0].span();
                let last = args.last().expect("one argument").span();
                let open = Span::new(self.file, name.span.end as usize, first.start as usize);
                let d = Diagnostic::new(
                    &E0107,
                    format!("parentheses required in the call to `{}`", name.text),
                )
                .at(Span::new(
                    self.file,
                    name.span.start as usize,
                    last.end as usize,
                ))
                .label(reason);
                let mut d = d;
                d.fix = Some(Fix {
                    message: "add parentheses".to_string(),
                    edits: vec![
                        Edit {
                            span: open,
                            replacement: "(".to_string(),
                        },
                        Edit {
                            span: Span::at(self.file, last.end as usize),
                            replacement: ")".to_string(),
                        },
                    ],
                    applicability: Applicability::Auto,
                });
                self.soft(d);
                style = CallStyle::Normal;
                parens = true;
            }
        }
        if let Some(advice) = excluded_call(&name.text)
            && (recv.is_none() || name.text == "responds_to?")
        {
            self.soft(
                Diagnostic::new(&E0108, format!("`{}` isn't in Rain", name.text))
                    .at(name.span)
                    .help(advice),
            );
        }
        if recv.is_none() && args.is_empty() && !parens && block.is_none() {
            return Ok(Expr::new(ExprKind::Ident(name.text), name.span));
        }
        Ok(Expr::new(
            ExprKind::Call {
                recv: recv.map(Box::new),
                name,
                args,
                parens,
                block: block.map(Box::new),
                style,
            },
            self.span_from(start),
        ))
    }

    /// Arguments up to `close` (consumed).
    pub(crate) fn call_args(&mut self, close: &str) -> PResult<Vec<Arg>> {
        let saved_no_do = std::mem::replace(&mut self.no_do, false);
        let r = self.call_args_inner(close);
        self.no_do = saved_no_do;
        r
    }

    fn call_args_inner(&mut self, close: &str) -> PResult<Vec<Arg>> {
        let saved = self.stmt_start.take();
        let mut args = Vec::new();
        self.skip_newlines();
        while !self.at_op(close) {
            args.push(self.arg(close)?);
            self.skip_newlines();
            if !self.eat_op(",") {
                break;
            }
            self.skip_newlines();
        }
        self.skip_newlines();
        if !self.at_op(close) {
            self.stmt_start = saved;
            return Err(self.unexpected(&format!("`,` or `{close}`")));
        }
        self.bump();
        self.stmt_start = saved;
        Ok(args)
    }

    /// One call argument.
    pub(crate) fn arg(&mut self, close: &str) -> PResult<Arg> {
        let t = self.peek().clone();
        match &t.tok {
            Tok::Label(name) => {
                self.bump();
                self.skip_newlines();
                let value = self.expr()?;
                return Ok(Arg::Named(
                    Name {
                        text: name.clone(),
                        span: Span::new(self.file, t.span.start as usize, t.span.end as usize - 1),
                    },
                    value,
                ));
            }
            Tok::Op("*") => {
                self.bump();
                return Ok(Arg::Splat(self.expr()?));
            }
            Tok::Op("**") => {
                self.bump();
                self.soft(
                    Diagnostic::new(&E0108, "double splat (`**`) isn't in Rain")
                        .at(t.span)
                        .help("pass the options as a struct"),
                );
                return Ok(Arg::Splat(self.expr()?));
            }
            Tok::Op("&.") => {
                self.bump();
                let recv = Expr::new(
                    ExprKind::ImplicitObj,
                    Span::at(self.file, t.span.end as usize),
                );
                let chain_start = self.pos;
                let start = t.span.start;
                let first = self.after_dot(recv, start, chain_start)?;
                let chain = self.postfix_from(first, chain_start)?;
                return Ok(Arg::ShortBlock(chain));
            }
            Tok::Op("&") => {
                self.bump();
                return Ok(Arg::BlockPass(self.expr()?));
            }
            Tok::Ident(s)
                if s == "mut"
                    && self.peek_at(1).space_before
                    && self.can_start_expr(self.pos + 1) =>
            {
                self.bump();
                return Ok(Arg::Mut(self.expr()?));
            }
            Tok::Const(_) => {
                // A type argument (`Box(Int64)`, `is_a?(String?)`), if the
                // whole argument parses as a type.
                let save = self.pos;
                self.quiet += 1;
                let ty = self.ty();
                self.quiet -= 1;
                // With an integer argument (`Shape::Count(99)`, or
                // `StaticArray(UInt8, 16)`) it's read as an expression: the
                // checker tells a type from an enum variant or a call.
                if let Ok(ty) = ty.as_ref()
                    && !has_int_arg(ty)
                {
                    let ty = ty.clone();
                    let ends = if close.is_empty() {
                        self.at_newline()
                            || self.at_body_end()
                            || self.at_kw("if")
                            || self.at_kw("unless")
                            || self.at_op(",")
                    } else {
                        self.at_op(",")
                            || self.at_op(close)
                            || (self.at_newline() && self.next_non_newline_is(close))
                    };
                    if ends {
                        return Ok(Arg::Type(ty));
                    }
                }
                self.pos = save;
            }
            _ => {}
        }
        Ok(Arg::Pos(self.expr()?))
    }

    fn next_non_newline_is(&self, op: &str) -> bool {
        let mut i = self.pos;
        while matches!(self.toks[i].tok, Tok::Newline) {
            i += 1;
        }
        self.toks[i].is_op(op) || self.toks[i].is_op(",")
    }

    /// A `do ... end` or `{ ... }` block, if one follows.
    pub(crate) fn block(&mut self) -> PResult<Option<Block>> {
        let brace = if self.at_kw("do") && !self.no_do {
            false
        } else if self.at_op("{") {
            true
        } else {
            return Ok(None);
        };
        let open = self.bump();
        let saved = self.stmt_start.take();
        self.push_scope(false);
        let mut params = Vec::new();
        if self.at_op("||") {
            self.bump();
        } else if self.at_op("|") {
            self.bump();
            loop {
                let mut t = self.peek().clone();
                let modifier = matches!(&t.tok, Tok::Ident(w) if w == "mut" || w == "own")
                    && matches!(self.peek_at(1).tok, Tok::Ident(_));
                if modifier {
                    if matches!(&t.tok, Tok::Ident(w) if w == "own") {
                        self.soft(
                            Diagnostic::new(&E0418, "a block's parameters are lent, never `own`")
                                .at(t.span)
                                .help("write `mut` if the block changes it; to keep the value, take a copy (`.clone`)"),
                        );
                    }
                    self.bump();
                    t = self.peek().clone();
                }
                match t.tok {
                    Tok::Ident(n) => {
                        self.bump();
                        self.declare(&n);
                        params.push(BlockName {
                            name: Name {
                                text: n,
                                span: t.span,
                            },
                            mutable: modifier,
                        });
                    }
                    Tok::Op("(") => {
                        return Err(self.fatal(
                            Diagnostic::new(&E0002, "block parameter unpacking (`|(a, b)|`) isn't supported yet")
                                .at(t.span)
                                .help("take the tuple as one parameter and unpack it in the body: `a, b = pair`"),
                        ));
                    }
                    _ => {
                        return Err(
                            self.unexpected_name("a block parameter name", "a block parameter")
                        );
                    }
                }
                if !self.eat_op(",") {
                    break;
                }
            }
            self.expect_op("|")?;
        }
        let body = self.body(Ctx::Code)?;
        if brace {
            if !self.at_op("}") {
                if self.at_eof() {
                    return Err(self.fatal(
                        Diagnostic::new(
                            &rain_diagnostics::codes::E0106,
                            "`{` block is never closed",
                        )
                        .at(open.span)
                        .label("opened here"),
                    ));
                }
                return Err(self.unexpected("`}`"));
            }
            self.bump();
        } else {
            self.expect_end(&open)?;
        }
        self.pop_scope();
        self.stmt_start = saved;
        Ok(Some(Block {
            params,
            body,
            brace,
            span: self.span_from(open.span.start),
        }))
    }

    // ----- primary expressions -----

    fn primary(&mut self) -> PResult<Expr> {
        let t = self.peek().clone();
        let start = t.span.start;
        let chain_start = self.pos;
        match t.tok {
            Tok::Int(s) => {
                self.bump();
                Ok(Expr::new(ExprKind::Int(s), t.span))
            }
            Tok::Float(s) => {
                self.bump();
                Ok(Expr::new(ExprKind::Float(s), t.span))
            }
            Tok::Char(c) => {
                self.bump();
                Ok(Expr::new(ExprKind::Char(c), t.span))
            }
            Tok::Str(parts) => {
                self.bump();
                let lit = self.str_lit(parts)?;
                Ok(Expr::new(ExprKind::Str(lit), t.span))
            }
            Tok::Heredoc { parts, body } => {
                self.bump();
                let lit = self.str_lit(parts)?;
                Ok(Expr::new(ExprKind::Heredoc { lit, body }, t.span))
            }
            Tok::Symbol(s) => {
                self.bump();
                Ok(Expr::new(ExprKind::Symbol(s), t.span))
            }
            Tok::Regex { source, flags } => {
                self.bump();
                Ok(Expr::new(ExprKind::Regex { source, flags }, t.span))
            }
            Tok::Magic(s) => {
                self.bump();
                Ok(Expr::new(ExprKind::Magic(s), t.span))
            }
            Tok::Field(name) => {
                self.bump();
                Ok(Expr::new(ExprKind::Field(name), t.span))
            }
            Tok::Kw("true") | Tok::Kw("false") => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(t.is_kw("true")), t.span))
            }
            Tok::Kw("nil") => {
                self.bump();
                Ok(Expr::new(ExprKind::Nil, t.span))
            }
            Tok::Kw("self") => {
                self.bump();
                Ok(Expr::new(ExprKind::SelfValue, t.span))
            }
            Tok::Kw("if") => self.if_expr(),
            Tok::Kw("unless") => self.unless_expr(),
            Tok::Kw("while") | Tok::Kw("until") => self.while_expr(),
            Tok::Kw("case") => self.case_expr(),
            Tok::Kw("return") | Tok::Kw("next") | Tok::Kw("break") => self.jump(),
            Tok::Kw("yield") => self.yield_expr(chain_start),
            Tok::Kw("unsafe") => self.unsafe_expr(),
            Tok::Kw("super") => {
                self.bump();
                if !self.at_op("(") || self.peek().space_before {
                    return Err(self.fatal(
                        Diagnostic::new(&E0107, "`super` needs its arguments written: `super(...)`, or `super()` for none")
                            .at(t.span)
                            .help("Rain doesn't pass the method's arguments along implicitly (SPEC §3)"),
                    ));
                }
                self.bump();
                let args = self.call_args(")")?;
                Ok(Expr::new(ExprKind::Super(args), self.span_from(t.span.start)))
            }
            Tok::Op("(") => {
                self.bump();
                let saved = self.stmt_start.take();
                self.skip_newlines();
                let inner = self.expr()?;
                self.skip_newlines();
                self.stmt_start = saved;
                self.expect_op(")")?;
                Ok(Expr::new(ExprKind::Paren(Box::new(inner)), self.span_from(start)))
            }
            Tok::Op("[") => self.array_lit(),
            Tok::Op("{") => self.brace_lit(),
            Tok::Op("->") => self.proc_lit(),
            Tok::Op("::") | Tok::Const(_) => {
                let path = self.path()?;
                if self.at_op("(") && !self.peek().space_before {
                    // `Shape::Circle(1.0)` or `Box(Int64)`.
                    let mut names = path.names.clone();
                    let name = names.pop().expect("non-empty path");
                    let recv = if names.is_empty() {
                        None
                    } else {
                        let end = names.last().expect("non-empty").span.end;
                        Some(Expr::new(
                            ExprKind::Path(Path { global: path.global, names, span: Span::new(self.file, start as usize, end as usize) }),
                            Span::new(self.file, start as usize, end as usize),
                        ))
                    };
                    self.bump();
                    let args = self.call_args(")")?;
                    return Ok(Expr::new(
                        ExprKind::Call { recv: recv.map(Box::new), name, args, parens: true, block: None, style: CallStyle::Normal },
                        self.span_from(start),
                    ));
                }
                let span = path.span;
                Ok(Expr::new(ExprKind::Path(path), span))
            }
            Tok::Ident(name) => {
                self.bump();
                if self.is_local(&name) && !(self.at_op("(") && !self.peek().space_before) {
                    return Ok(Expr::new(ExprKind::Ident(name), t.span));
                }
                let name = Name { text: name, span: t.span };
                self.call_rest(None, name, start, chain_start)
            }
            Tok::Label(name) => Err(self.fatal(
                Diagnostic::new(&E0101, format!("unexpected label `{name}:`"))
                    .at(t.span)
                    .help("named arguments go inside a call's parentheses; a type annotation needs a space before `:`"),
            )),
            // `if of = x`: a keyword naming a local where it's bound.
            Tok::Kw(k) if matches!(self.peek_at(1).tok, Tok::Op("=")) => {
                Err(self.keyword_as_name(k, "a local variable"))
            }
            Tok::Kw("of") => Err(self.unexpected("an expression")),
            _ => Err(self.unexpected("an expression")),
        }
    }

    /// `Foo`, `Foo::Bar`, `::Foo`.
    pub(crate) fn path(&mut self) -> PResult<Path> {
        let start = self.peek().span.start;
        let global = self.eat_op("::");
        let mut names = Vec::new();
        loop {
            let t = self.peek().clone();
            match t.tok {
                Tok::Const(n) => {
                    self.bump();
                    names.push(Name {
                        text: n,
                        span: t.span,
                    });
                }
                _ => return Err(self.unexpected("a type or constant name")),
            }
            if self.at_op("::")
                && !self.peek().space_before
                && matches!(self.peek_at(1).tok, Tok::Const(_))
            {
                self.bump();
                continue;
            }
            break;
        }
        Ok(Path {
            global,
            names,
            span: self.span_from(start),
        })
    }

    fn array_lit(&mut self) -> PResult<Expr> {
        let start = self.bump().span.start;
        let saved = self.stmt_start.take();
        let mut elems = Vec::new();
        self.skip_newlines();
        while !self.at_op("]") {
            elems.push(self.expr()?);
            self.skip_newlines();
            if !self.eat_op(",") {
                break;
            }
            self.skip_newlines();
        }
        self.stmt_start = saved;
        if !self.at_op("]") {
            let open = Span::new(self.file, start as usize, start as usize + 1);
            let t = self.peek().clone();
            let d = Diagnostic::new(
                &E0101,
                format!("expected `,` or `]`, found {}", describe(&t.tok)),
            )
            .at(t.span)
            .label("expected `,` or `]`")
            .secondary(open, "this `[` is never closed");
            return Err(self.fatal(d));
        }
        self.bump();
        let of = if self.at_kw("of") {
            self.bump();
            Some(self.ty()?)
        } else {
            None
        };
        Ok(Expr::new(
            ExprKind::Array { elems, of },
            self.span_from(start),
        ))
    }

    /// `{}`, `{k => v}`, `{a, b}`.
    fn brace_lit(&mut self) -> PResult<Expr> {
        let open = self.bump();
        let start = open.span.start;
        let saved = self.stmt_start.take();
        self.skip_newlines();
        if self.at_op("}") {
            self.bump();
            self.stmt_start = saved;
            let of = if self.at_kw("of") {
                self.bump();
                let k = self.ty()?;
                self.expect_op("=>")?;
                let v = self.ty()?;
                Some((k, v))
            } else {
                None
            };
            return Ok(Expr::new(
                ExprKind::Hash {
                    entries: Vec::new(),
                    of,
                },
                self.span_from(start),
            ));
        }
        if let Tok::Label(_) = self.peek().tok {
            let t = self.peek().clone();
            self.soft(
                Diagnostic::new(&E0108, "named tuples aren't in Rain")
                    .at(t.span)
                    .help("declare a struct with these fields, or use a hash with string keys (`{\"name\" => value}`)"),
            );
            loop {
                if !matches!(self.peek().tok, Tok::Label(_)) {
                    return Err(self.unexpected("`name: value`"));
                }
                self.bump();
                self.skip_newlines();
                self.expr()?;
                self.skip_newlines();
                if !self.eat_op(",") {
                    break;
                }
                self.skip_newlines();
            }
            self.stmt_start = saved;
            self.expect_op("}")?;
            // Not while trying whether tokens parse (`quiet`), as for errors.
            self.hole |= self.quiet == 0;
            return Ok(Expr::new(ExprKind::Error, self.span_from(start)));
        }
        let first = self.expr()?;
        self.skip_newlines();
        if self.eat_op("=>") {
            self.skip_newlines();
            let v = self.expr()?;
            let mut entries = vec![(first, v)];
            self.skip_newlines();
            while self.eat_op(",") {
                self.skip_newlines();
                if self.at_op("}") {
                    break;
                }
                let k = self.expr()?;
                self.skip_newlines();
                self.expect_op("=>")?;
                self.skip_newlines();
                let v = self.expr()?;
                entries.push((k, v));
                self.skip_newlines();
            }
            self.stmt_start = saved;
            if !self.at_op("}") {
                return Err(self.unexpected("`,` or `}`"));
            }
            self.bump();
            return Ok(Expr::new(
                ExprKind::Hash { entries, of: None },
                self.span_from(start),
            ));
        }
        let mut elems = vec![first];
        while self.eat_op(",") {
            self.skip_newlines();
            if self.at_op("}") {
                break;
            }
            elems.push(self.expr()?);
            self.skip_newlines();
        }
        self.stmt_start = saved;
        if !self.at_op("}") {
            return Err(self.unexpected("`,` or `}`"));
        }
        self.bump();
        Ok(Expr::new(ExprKind::Tuple(elems), self.span_from(start)))
    }

    fn proc_lit(&mut self) -> PResult<Expr> {
        let start = self.bump().span.start;
        self.push_scope(false);
        let saved = self.stmt_start.take();
        let mut params = Vec::new();
        if self.at_op("(") {
            self.bump();
            params = self.params_until_close(true)?;
        }
        let ret = if self.at_op(":") {
            self.bump();
            Some(self.ty()?)
        } else {
            None
        };
        let (body, brace) = if self.at_op("{") {
            let open = self.bump();
            let body = self.body(Ctx::Code)?;
            if !self.at_op("}") {
                if self.at_eof() {
                    return Err(self.fatal(
                        Diagnostic::new(&rain_diagnostics::codes::E0106, "proc is never closed")
                            .at(open.span)
                            .label("opened here"),
                    ));
                }
                return Err(self.unexpected("`}`"));
            }
            self.bump();
            (body, true)
        } else if self.at_kw("do") {
            let open = self.bump();
            let body = self.body(Ctx::Code)?;
            self.expect_end(&open)?;
            (body, false)
        } else {
            return Err(self.unexpected("`{` or `do` starting the proc's body"));
        };
        self.stmt_start = saved;
        self.pop_scope();
        Ok(Expr::new(
            ExprKind::Proc {
                params,
                ret,
                body,
                brace,
            },
            self.span_from(start),
        ))
    }

    // ----- control flow -----

    /// Parses a condition and the newline after it.
    fn condition(&mut self) -> PResult<Expr> {
        let saved = self.stmt_start.take();
        let cond = self.expr()?;
        self.stmt_start = saved;
        if !self.at_newline() {
            if self.at_kw("then") {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "`then` is only used in `case` arms")
                        .at(self.peek().span)
                        .help("put the body on the next line"),
                ));
            }
            return Err(self.unexpected("a new line after the condition"));
        }
        Ok(cond)
    }

    fn if_expr(&mut self) -> PResult<Expr> {
        let open = self.bump();
        let start = open.span.start;
        let cond = self.condition()?;
        let then = self.body(Ctx::Code)?;
        let mut elsifs = Vec::new();
        while self.at_kw("elsif") {
            self.bump();
            let c = self.condition()?;
            let b = self.body(Ctx::Code)?;
            elsifs.push((c, b));
        }
        let els = if self.eat_kw("else") {
            Some(self.body(Ctx::Code)?)
        } else {
            None
        };
        self.expect_end(&open)?;
        Ok(Expr::new(
            ExprKind::If {
                cond: Box::new(cond),
                then,
                elsifs,
                els,
                suffix: false,
            },
            self.span_from(start),
        ))
    }

    fn unless_expr(&mut self) -> PResult<Expr> {
        let open = self.bump();
        let start = open.span.start;
        let cond = self.condition()?;
        let then = self.body(Ctx::Code)?;
        if self.at_kw("elsif") {
            return Err(self.fatal(
                Diagnostic::new(&E0101, "`unless` can't have `elsif`")
                    .at(self.peek().span)
                    .help("use `if` with the condition negated"),
            ));
        }
        let els = if self.eat_kw("else") {
            Some(self.body(Ctx::Code)?)
        } else {
            None
        };
        self.expect_end(&open)?;
        Ok(Expr::new(
            ExprKind::Unless {
                cond: Box::new(cond),
                then,
                els,
                suffix: false,
            },
            self.span_from(start),
        ))
    }

    fn while_expr(&mut self) -> PResult<Expr> {
        let open = self.bump();
        let until = open.is_kw("until");
        let start = open.span.start;
        let cond = self.condition()?;
        let body = self.body(Ctx::Code)?;
        self.expect_end(&open)?;
        Ok(Expr::new(
            ExprKind::While {
                cond: Box::new(cond),
                body,
                until,
            },
            self.span_from(start),
        ))
    }

    fn case_expr(&mut self) -> PResult<Expr> {
        let open = self.bump();
        let start = open.span.start;
        let saved = self.stmt_start.take();
        let subject = if self.at_newline() {
            None
        } else {
            Some(self.expr()?)
        };
        self.stmt_start = saved;
        self.skip_newlines();
        if self.at_kw("in") {
            let Some(subject) = subject else {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "`case ... in` needs a value to match")
                        .at(open.span)
                        .help("write `case value` on the first line"),
                ));
            };
            let mut arms = Vec::new();
            while self.at_kw("in") {
                let arm_start = self.bump().span.start;
                self.push_scope(false);
                let mut patterns = vec![self.pattern()?];
                while self.eat_op(",") {
                    self.skip_newlines();
                    patterns.push(self.pattern()?);
                }
                // `in Circle(r) if r > 1.0 then ...`: the guard sees the
                // pattern's names, so it's read inside the arm's scope.
                let guard = if self.eat_kw("if") {
                    let saved = self.stmt_start.take();
                    let g = self.expr()?;
                    self.stmt_start = saved;
                    Some(Box::new(g))
                } else {
                    None
                };
                let (body, then_form) = self.arm_body()?;
                self.pop_scope();
                arms.push(InArm {
                    patterns,
                    guard,
                    body,
                    then_form,
                    span: self.span_from(arm_start),
                });
                self.skip_newlines();
            }
            if self.at_kw("when") {
                return Err(self.fatal(
                    Diagnostic::new(&E0101, "a `case` can't mix `in` and `when`")
                        .at(self.peek().span),
                ));
            }
            let els = if self.eat_kw("else") {
                Some(self.body(Ctx::Code)?)
            } else {
                None
            };
            self.expect_end(&open)?;
            return Ok(Expr::new(
                ExprKind::CaseIn {
                    subject: Box::new(subject),
                    arms,
                    els,
                },
                self.span_from(start),
            ));
        }
        let mut whens = Vec::new();
        while self.at_kw("when") {
            let arm_start = self.bump().span.start;
            let mut values = vec![self.when_value()?];
            while self.eat_op(",") {
                self.skip_newlines();
                values.push(self.when_value()?);
            }
            let (body, then_form) = self.arm_body()?;
            whens.push(When {
                values,
                body,
                then_form,
                span: self.span_from(arm_start),
            });
            self.skip_newlines();
        }
        if whens.is_empty() {
            return Err(self.unexpected("`when` or `in`"));
        }
        if self.at_kw("in") {
            return Err(self.fatal(
                Diagnostic::new(&E0101, "a `case` can't mix `when` and `in`").at(self.peek().span),
            ));
        }
        let els = if self.eat_kw("else") {
            Some(self.body(Ctx::Code)?)
        } else {
            None
        };
        self.expect_end(&open)?;
        Ok(Expr::new(
            ExprKind::CaseWhen {
                subject: subject.map(Box::new),
                whens,
                els,
            },
            self.span_from(start),
        ))
    }

    fn when_value(&mut self) -> PResult<Expr> {
        let saved = self.stmt_start.take();
        let result = if self.at_op(".") {
            let t = self.peek().clone();
            self.bump();
            let recv = Expr::new(
                ExprKind::ImplicitObj,
                Span::at(self.file, t.span.start as usize),
            );
            let chain_start = self.pos;
            let first = self.after_dot(recv, t.span.start, chain_start)?;
            self.postfix_from(first, chain_start)
        } else {
            self.ternary()
        };
        self.stmt_start = saved;
        result
    }

    /// `then stmt` or a newline and a body.
    fn arm_body(&mut self) -> PResult<(Vec<Expr>, bool)> {
        if self.eat_kw("then") {
            let stmt = self.statement(Ctx::Code)?;
            if !self.at_newline() && !self.at_body_end() {
                return Err(self.unexpected("the end of the line"));
            }
            return Ok((vec![stmt], true));
        }
        if !self.at_newline() {
            return Err(self.unexpected("`then` or a new line"));
        }
        Ok((self.body(Ctx::Code)?, false))
    }

    fn jump(&mut self) -> PResult<Expr> {
        let t = self.bump();
        let start = t.span.start;
        let value = if !self.at_newline()
            && !self.at_body_end()
            && !self.at_kw("if")
            && !self.at_kw("unless")
            && self.can_start_expr(self.pos)
        {
            let saved = self.stmt_start.take();
            let v = self.expr()?;
            self.stmt_start = saved;
            Some(Box::new(v))
        } else {
            None
        };
        let kind = match t.tok {
            Tok::Kw("return") => ExprKind::Return(value),
            Tok::Kw("next") => ExprKind::Next(value),
            _ => ExprKind::Break(value),
        };
        Ok(Expr::new(kind, self.span_from(start)))
    }

    fn yield_expr(&mut self, chain_start: usize) -> PResult<Expr> {
        let t = self.bump();
        let start = t.span.start;
        if self.at_op("(") && !self.peek().space_before {
            self.bump();
            let args = self.call_args(")")?;
            return Ok(Expr::new(
                ExprKind::Yield { args, parens: true },
                self.span_from(start),
            ));
        }
        if self.is_command_arg_start(self.pos) {
            let saved = self.stmt_start.take();
            let mut args = vec![self.arg("")?];
            while self.at_op(",") {
                self.bump();
                self.skip_newlines();
                args.push(self.arg("")?);
            }
            self.stmt_start = saved;
            let ok = args.len() == 1 && self.stmt_start == Some(chain_start);
            if !ok {
                let first = args[0].span();
                let last = args.last().expect("one").span();
                let mut d = Diagnostic::new(&E0107, "parentheses required in `yield`")
                    .at(Span::new(self.file, start as usize, last.end as usize))
                    .label(if args.len() > 1 {
                        "`yield` with more than one value needs parentheses"
                    } else {
                        "parentheses can be left out only when `yield` is a whole statement"
                    });
                d.fix = Some(Fix {
                    message: "add parentheses".to_string(),
                    edits: vec![
                        Edit {
                            span: Span::new(self.file, t.span.end as usize, first.start as usize),
                            replacement: "(".into(),
                        },
                        Edit {
                            span: Span::at(self.file, last.end as usize),
                            replacement: ")".into(),
                        },
                    ],
                    applicability: Applicability::Auto,
                });
                self.soft(d);
                return Ok(Expr::new(
                    ExprKind::Yield { args, parens: true },
                    self.span_from(start),
                ));
            }
            return Ok(Expr::new(
                ExprKind::Yield {
                    args,
                    parens: false,
                },
                self.span_from(start),
            ));
        }
        Ok(Expr::new(
            ExprKind::Yield {
                args: Vec::new(),
                parens: false,
            },
            self.span_from(start),
        ))
    }

    fn unsafe_expr(&mut self) -> PResult<Expr> {
        let open = self.bump();
        let start = open.span.start;
        if !self.at_kw("do") {
            return Err(self.fatal(
                Diagnostic::new(&E0101, "expected `do` after `unsafe`")
                    .at(self.peek().span)
                    .help("write `unsafe do ... end`"),
            ));
        }
        let do_tok = self.bump();
        let saved = self.stmt_start.take();
        self.push_scope(false);
        let body = self.body(Ctx::Code)?;
        self.pop_scope();
        self.stmt_start = saved;
        self.expect_end(&do_tok)?;
        Ok(Expr::new(ExprKind::Unsafe(body), self.span_from(start)))
    }

    /// Reports an unexpected token found where Rain has no construct.
    #[allow(dead_code)]
    pub(crate) fn not_here(&mut self, t: &Token) -> Abort {
        let d = Diagnostic::new(&E0101, format!("unexpected {}", describe(&t.tok))).at(t.span);
        self.fatal(d)
    }
}

/// Whether an expression can be assigned to.
pub(crate) fn is_assignable(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Ident(_)
        | ExprKind::Field(_)
        | ExprKind::OtherField { .. }
        | ExprKind::Index { .. } => true,
        ExprKind::Path(p) => p.names.len() == 1 && !p.global,
        ExprKind::Call {
            recv: Some(_),
            args,
            parens: false,
            block: None,
            ..
        } => args.is_empty(),
        _ => false,
    }
}

/// Whether a type has an integer argument anywhere (`StaticArray(UInt8, 16)`).
fn has_int_arg(t: &Type) -> bool {
    match &t.kind {
        TypeKind::Int(_) => true,
        TypeKind::Named { args, .. } | TypeKind::Union(args) | TypeKind::Tuple(args) => {
            args.iter().any(has_int_arg)
        }
        TypeKind::Nilable(x) | TypeKind::Pointer(x) => has_int_arg(x),
        TypeKind::Proc { params, ret, .. } => {
            params.iter().any(has_int_arg) || ret.as_deref().is_some_and(has_int_arg)
        }
        TypeKind::SelfType => false,
    }
}
