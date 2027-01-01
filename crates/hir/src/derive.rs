//! `@[Derive(Eq, Hash, Debug, Clone, Compare)]` (SPEC §3, §11): the methods
//! each derive writes, built as syntax and checked like any other method,
//! so a field type without what a derive needs is reported at the derive.
//! Every generated node carries the annotation's span.

use rain_diagnostics::Span;
use rain_syntax::ast::{
    Arg, BinOp, CallStyle, Def, Expr, ExprKind as AK, InArm, Mode, Name, Param, Path, Pattern,
    PatternKind, StrLit, StrPart, UnOp,
};

/// A field to derive over: its name and whether its type is copied.
pub struct DeriveField {
    pub name: String,
    pub copy: bool,
    /// A union field (`Int32?`): compared, hashed and cloned through a
    /// generated private helper (`derive_eq_NAME` and so on) that narrows
    /// it with `case` first.
    pub union: bool,
}

struct B {
    span: Span,
}

impl B {
    fn name(&self, s: &str) -> Name {
        Name {
            text: s.to_string(),
            span: self.span,
        }
    }

    fn e(&self, kind: AK) -> Expr {
        Expr::new(kind, self.span)
    }

    fn field(&self, f: &str) -> Expr {
        self.e(AK::Field(f.to_string()))
    }

    fn other_field(&self, f: &str) -> Expr {
        self.e(AK::OtherField {
            recv: Box::new(self.ident("other")),
            name: self.name(f),
        })
    }

    fn ident(&self, s: &str) -> Expr {
        self.e(AK::Ident(s.to_string()))
    }

    fn bin(&self, op: BinOp, l: Expr, r: Expr) -> Expr {
        self.e(AK::Binary {
            op,
            lhs: Box::new(l),
            rhs: Box::new(r),
        })
    }

    fn call(&self, recv: Option<Expr>, name: &str, args: Vec<Arg>) -> Expr {
        self.e(AK::Call {
            recv: recv.map(Box::new),
            name: self.name(name),
            parens: true,
            args,
            block: None,
            style: CallStyle::Normal,
        })
    }

    fn param(&self, name: &str, mode: Mode) -> Param {
        Param {
            name: self.name(name),
            mode,
            splat: false,
            ty: None,
            default: None,
            span: self.span,
        }
    }

    fn def(&self, name: &str, params: Vec<Param>, body: Vec<Expr>) -> Def {
        Def {
            annotations: Vec::new(),
            private: false,
            private_drop: false,
            is_abstract: false,
            is_override: false,
            class_method: false,
            name: self.name(name),
            parens: !params.is_empty(),
            params,
            block_param: None,
            ret: None,
            forall: Vec::new(),
            body,
            // Generated: no `end` keyword in the source to point at.
            one_line: true,
            contracts: Vec::new(),
        }
    }
}

/// `def ==(other : Self) : Bool`: every field equal.
pub fn eq(fields: &[DeriveField], span: Span) -> Def {
    let b = B { span };
    let mut body: Option<Expr> = None;
    for f in fields {
        let c = if f.union {
            let name = format!("derive_eq_{}", f.name);
            b.call(None, &name, vec![Arg::Pos(b.ident("other"))])
        } else {
            b.bin(BinOp::Eq, b.field(&f.name), b.other_field(&f.name))
        };
        body = Some(match body {
            Some(acc) => b.bin(BinOp::And, acc, c),
            None => c,
        });
    }
    let body = body.unwrap_or_else(|| b.e(AK::Bool(true)));
    b.def("==", vec![b.param("other", Mode::Borrow)], vec![body])
}

/// `def !=(other : Self) : Bool = !(self == other)`.
pub fn ne(span: Span) -> Def {
    let b = B { span };
    let eq = b.bin(BinOp::Eq, b.e(AK::SelfValue), b.ident("other"));
    let body = b.e(AK::Unary {
        op: UnOp::Not,
        expr: Box::new(b.e(AK::Paren(Box::new(eq)))),
    });
    b.def("!=", vec![b.param("other", Mode::Borrow)], vec![body])
}

/// `def hash(mut h : Hasher)`: each field added to the hasher.
pub fn hash(fields: &[DeriveField], span: Span) -> Def {
    let b = B { span };
    let mut body: Vec<Expr> = fields
        .iter()
        .map(|f| {
            if f.union {
                let name = format!("derive_hash_{}", f.name);
                b.call(None, &name, vec![Arg::Mut(b.ident("h"))])
            } else {
                b.call(Some(b.ident("h")), "add!", vec![Arg::Pos(b.field(&f.name))])
            }
        })
        .collect();
    if body.is_empty() {
        body.push(b.e(AK::Nil));
    }
    b.def("hash", vec![b.param("h", Mode::Mut)], body)
}

/// `def clone : Self`: a new value from each field, copied or cloned.
pub fn clone(type_path: &Path, fields: &[DeriveField], span: Span) -> Def {
    let b = B { span };
    let args = fields
        .iter()
        .map(|f| {
            let v = if f.union {
                b.call(None, &format!("derive_clone_{}", f.name), Vec::new())
            } else if f.copy {
                b.field(&f.name)
            } else {
                b.call(Some(b.field(&f.name)), "clone", Vec::new())
            };
            Arg::Named(b.name(&f.name), v)
        })
        .collect();
    let body = b.call(Some(b.e(AK::Path(type_path.clone()))), "new", args);
    b.def("clone", Vec::new(), vec![body])
}

/// `def <=>(other : Self) : Int32`: fields compared in order; the first
/// that differs decides.
pub fn compare(fields: &[DeriveField], span: Span) -> Def {
    let b = B { span };
    let mut body = Vec::new();
    for (i, f) in fields.iter().enumerate() {
        let cmp = b.bin(BinOp::Cmp, b.field(&f.name), b.other_field(&f.name));
        if i + 1 == fields.len() {
            body.push(cmp);
            break;
        }
        let c = format!("c{i}");
        body.push(b.e(AK::Assign {
            target: Box::new(b.ident(&c)),
            value: Box::new(cmp),
        }));
        body.push(b.e(AK::If {
            cond: Box::new(b.bin(BinOp::Ne, b.ident(&c), b.e(AK::Int("0".into())))),
            then: vec![b.e(AK::Return(Some(Box::new(b.ident(&c)))))],
            elsifs: Vec::new(),
            els: None,
            suffix: true,
        }));
    }
    if body.is_empty() {
        body.push(b.e(AK::Int("0".into())));
    }
    b.def("<=>", vec![b.param("other", Mode::Borrow)], body)
}

/// `def to_s : String` (or `inspect`) for an enum whose members carry no
/// data: the member's name (`Color::Red.to_s` is `"Red"`).
pub fn enum_name(method: &str, members: &[String], span: Span) -> Def {
    let b = B { span };
    let arms = members
        .iter()
        .map(|m| InArm {
            patterns: vec![Pattern {
                kind: PatternKind::Path(Path {
                    global: false,
                    names: vec![b.name(m)],
                    span,
                }),
                span,
            }],
            guard: None,
            body: vec![b.e(AK::Str(StrLit {
                parts: vec![StrPart::Text(m.clone())],
            }))],
            then_form: true,
            span,
        })
        .collect();
    let body = b.e(AK::CaseIn {
        subject: Box::new(b.e(AK::SelfValue)),
        arms,
        els: None,
    });
    b.def(method, Vec::new(), vec![body])
}
