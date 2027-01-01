//! Type expressions and `case ... in` patterns.

use super::{PResult, Parser};
use crate::ast::*;
use crate::lexer::Tok;
use rain_diagnostics::codes::{E0101, E0108, E0513};
use rain_diagnostics::{Diagnostic, Span};

impl Parser {
    /// A type: `A`, `A | B`, `T?`, `Array(T)`, `{A, B}`, `(A) -> B`, `self`.
    pub(crate) fn ty(&mut self) -> PResult<Type> {
        self.nested(|p| p.ty_inner())
    }

    fn ty_inner(&mut self) -> PResult<Type> {
        let start = self.peek().span.start;
        let first = self.ty_arrow()?;
        if !self.at_op("|") {
            return Ok(first);
        }
        let mut members = vec![first];
        while self.at_op("|") {
            self.bump();
            members.push(self.ty_arrow()?);
        }
        Ok(Type {
            kind: TypeKind::Union(members),
            span: self.span_from(start),
        })
    }

    /// A constraint in `forall T : A & B`.
    pub(crate) fn ty_single_for_constraint(&mut self) -> PResult<Type> {
        self.ty_arrow()
    }

    fn can_start_type(&self) -> bool {
        let t = self.peek();
        matches!(t.tok, Tok::Const(_))
            || t.is_op("::")
            || t.is_op("{")
            || t.is_op("(")
            || t.is_kw("self")
    }

    /// `mut` before a proc type's parameter (`mut List -> Nil`), if it's
    /// there.
    fn eat_proc_mut(&mut self) -> bool {
        let at = matches!(&self.peek().tok, Tok::Ident(w) if w == "mut");
        if at {
            self.bump();
        }
        at
    }

    /// A single type, optionally followed by `-> R` (a one-parameter proc).
    fn ty_arrow(&mut self) -> PResult<Type> {
        let start = self.peek().span.start;
        let mutable = self.eat_proc_mut();
        let single = self.ty_single()?;
        if mutable && !self.at_op("->") {
            return Err(self.unexpected("`->` after a proc type's `mut` parameter"));
        }
        if self.at_op("->") {
            self.bump();
            let ret = if self.can_start_type() {
                Some(Box::new(self.ty()?))
            } else {
                None
            };
            return Ok(Type {
                kind: TypeKind::Proc {
                    params: vec![single],
                    muts: vec![mutable],
                    ret,
                },
                span: self.span_from(start),
            });
        }
        Ok(single)
    }

    /// A generic argument: a type, or an integer (`StaticArray(UInt8, 16)`;
    /// a minus sign is kept so the checker can explain it, E0513).
    fn ty_arg(&mut self) -> PResult<Type> {
        let arg = self.ty_arg_inner()?;
        // `N + 1`: arithmetic on sizes isn't in Rain yet (E0513).
        let t = self.peek().clone();
        if ["+", "-", "*", "/", "//", "%", "**"]
            .iter()
            .any(|op| t.is_op(op))
        {
            return Err(self.fatal(
                Diagnostic::new(
                    &E0513,
                    "an integer type argument can't be computed: write a number or an integer parameter",
                )
                .at(t.span)
                .help("arithmetic on sizes (`N + 1`) may come later (SPEC §5); take the size as another parameter"),
            ));
        }
        Ok(arg)
    }

    fn ty_arg_inner(&mut self) -> PResult<Type> {
        let t = self.peek().clone();
        let neg = t.is_op("-") && matches!(self.peek_at(1).tok, Tok::Int(_));
        if !neg && !matches!(t.tok, Tok::Int(_)) {
            return self.ty();
        }
        let start = t.span.start;
        if neg {
            self.bump();
        }
        let Tok::Int(text) = self.bump().tok else {
            unreachable!("checked above")
        };
        let text = if neg { format!("-{text}") } else { text };
        Ok(Type {
            kind: TypeKind::Int(text),
            span: self.span_from(start),
        })
    }

    fn ty_single(&mut self) -> PResult<Type> {
        let t = self.peek().clone();
        let start = t.span.start;
        let mut ty = match &t.tok {
            Tok::Kw("self") => {
                self.bump();
                Type {
                    kind: TypeKind::SelfType,
                    span: t.span,
                }
            }
            Tok::Op("{") => {
                self.bump();
                let mut elems = vec![self.ty()?];
                while self.eat_op(",") {
                    elems.push(self.ty()?);
                }
                self.expect_op("}")?;
                Type {
                    kind: TypeKind::Tuple(elems),
                    span: self.span_from(start),
                }
            }
            Tok::Op("(") => {
                self.bump();
                let mut params = Vec::new();
                let mut muts = Vec::new();
                if !self.at_op(")") {
                    loop {
                        // `(mut A, B) -> R`; in `(mut A -> B)` the `mut` is
                        // the inner proc's, which `ty` reads.
                        let save = self.pos;
                        let mutable = self.eat_proc_mut();
                        let mut t = self.ty()?;
                        if mutable
                            && matches!(&t.kind, TypeKind::Proc { params, .. } if params.len() == 1)
                            && !matches!(self.toks[save + 1].tok, Tok::Op("("))
                        {
                            self.pos = save;
                            t = self.ty()?;
                            muts.push(false);
                        } else {
                            muts.push(mutable);
                        }
                        params.push(t);
                        if !self.eat_op(",") {
                            break;
                        }
                    }
                }
                self.expect_op(")")?;
                if self.at_op("->") {
                    self.bump();
                    let ret = if self.can_start_type() {
                        Some(Box::new(self.ty()?))
                    } else {
                        None
                    };
                    return Ok(Type {
                        kind: TypeKind::Proc { params, muts, ret },
                        span: self.span_from(start),
                    });
                }
                if params.len() != 1 || muts[0] {
                    return Err(self.unexpected("`->` after a proc type's parameters"));
                }
                params.pop().expect("one")
            }
            Tok::Const(_) | Tok::Op("::") => {
                let path = self.path()?;
                let mut args = Vec::new();
                if self.at_op("(") && !self.peek().space_before {
                    self.bump();
                    args.push(self.ty_arg()?);
                    while self.eat_op(",") {
                        args.push(self.ty_arg()?);
                    }
                    self.expect_op(")")?;
                }
                Type {
                    kind: TypeKind::Named { path, args },
                    span: self.span_from(start),
                }
            }
            Tok::Ident(n) if n == "typeof" => {
                return Err(self.fatal(
                    Diagnostic::new(&E0108, "`typeof` isn't in Rain")
                        .at(t.span)
                        .help("write the type"),
                ));
            }
            _ => return Err(self.unexpected("a type")),
        };
        // Suffixes: `T?`, `T*`, `T**`.
        loop {
            let t = self.peek();
            if t.space_before {
                break;
            }
            if t.is_op("?") {
                self.bump();
                ty = Type {
                    kind: TypeKind::Nilable(Box::new(ty)),
                    span: self.span_from(start),
                };
            } else if t.is_op("*") {
                self.bump();
                ty = Type {
                    kind: TypeKind::Pointer(Box::new(ty)),
                    span: self.span_from(start),
                };
            } else if t.is_op("**") {
                self.bump();
                let inner = Type {
                    kind: TypeKind::Pointer(Box::new(ty)),
                    span: self.span_from(start),
                };
                ty = Type {
                    kind: TypeKind::Pointer(Box::new(inner)),
                    span: self.span_from(start),
                };
            } else {
                break;
            }
        }
        Ok(ty)
    }

    /// A `case ... in` pattern.
    pub(crate) fn pattern(&mut self) -> PResult<Pattern> {
        self.nested(|p| p.pattern_inner())
    }

    fn pattern_inner(&mut self) -> PResult<Pattern> {
        let t = self.peek().clone();
        let start = t.span.start;
        let kind = match &t.tok {
            Tok::Ident(n) if n == "_" => {
                self.bump();
                PatternKind::Wildcard
            }
            Tok::Ident(n) => {
                self.bump();
                self.declare(n);
                PatternKind::Bind(Name {
                    text: n.clone(),
                    span: t.span,
                })
            }
            Tok::Int(_)
            | Tok::Float(_)
            | Tok::Char(_)
            | Tok::Kw("true")
            | Tok::Kw("false")
            | Tok::Kw("nil") => {
                let e = self.literal_pattern()?;
                PatternKind::Literal(Box::new(e))
            }
            Tok::Str(parts) => {
                if parts
                    .iter()
                    .any(|p| matches!(p, crate::lexer::LexPart::Interp(_)))
                {
                    return Err(self.fatal(
                        Diagnostic::new(&E0101, "a string pattern can't use interpolation")
                            .at(t.span),
                    ));
                }
                let e = self.literal_pattern()?;
                PatternKind::Literal(Box::new(e))
            }
            Tok::Op("-") if matches!(self.peek_at(1).tok, Tok::Int(_) | Tok::Float(_)) => {
                let e = self.literal_pattern()?;
                PatternKind::Literal(Box::new(e))
            }
            Tok::Const(_) | Tok::Op("::") => {
                let path = self.path()?;
                if self.at_op("(") && !self.peek().space_before {
                    self.bump();
                    let mut fields = Vec::new();
                    self.skip_newlines();
                    while !self.at_op(")") {
                        let t = self.peek().clone();
                        let label = if let Tok::Label(l) = &t.tok {
                            self.bump();
                            Some(Name {
                                text: l.clone(),
                                span: Span::new(
                                    self.file,
                                    t.span.start as usize,
                                    t.span.end as usize - 1,
                                ),
                            })
                        } else {
                            None
                        };
                        let p = self.pattern()?;
                        fields.push((label, p));
                        self.skip_newlines();
                        if !self.eat_op(",") {
                            break;
                        }
                        self.skip_newlines();
                    }
                    self.expect_op(")")?;
                    PatternKind::Destructure { path, fields }
                } else {
                    PatternKind::Path(path)
                }
            }
            // `{a, 0}`: a tuple's values.
            Tok::Op("{") => {
                self.bump();
                let mut ps = Vec::new();
                self.skip_newlines();
                while !self.at_op("}") {
                    ps.push(self.pattern()?);
                    self.skip_newlines();
                    if !self.eat_op(",") {
                        break;
                    }
                    self.skip_newlines();
                }
                self.expect_op("}")?;
                if ps.len() < 2 {
                    return Err(self.fatal(
                        Diagnostic::new(&E0101, "a tuple pattern needs at least two values")
                            .at(self.span_from(start)),
                    ));
                }
                PatternKind::Tuple(ps)
            }
            _ => return Err(self.unexpected("a pattern")),
        };
        Ok(Pattern {
            kind,
            span: self.span_from(start),
        })
    }

    fn literal_pattern(&mut self) -> PResult<Expr> {
        let t = self.bump();
        let start = t.span.start;
        Ok(match t.tok {
            Tok::Int(s) => Expr::new(ExprKind::Int(s), t.span),
            Tok::Float(s) => Expr::new(ExprKind::Float(s), t.span),
            Tok::Char(c) => Expr::new(ExprKind::Char(c), t.span),
            Tok::Kw("true") => Expr::new(ExprKind::Bool(true), t.span),
            Tok::Kw("false") => Expr::new(ExprKind::Bool(false), t.span),
            Tok::Kw("nil") => Expr::new(ExprKind::Nil, t.span),
            Tok::Str(parts) => {
                let lit = self.str_lit(parts)?;
                Expr::new(ExprKind::Str(lit), t.span)
            }
            Tok::Op("-") => {
                let inner = self.literal_pattern()?;
                Expr::new(
                    ExprKind::Unary {
                        op: UnOp::Neg,
                        expr: Box::new(inner),
                    },
                    self.span_from(start),
                )
            }
            _ => unreachable!("caller checked"),
        })
    }
}
