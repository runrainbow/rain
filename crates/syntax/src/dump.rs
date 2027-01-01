//! A compact s-expression form of the tree, without spans or layout details
//! (parentheses on calls, `do` vs `{}`), so two trees that mean the same thing
//! dump the same. Used by parser tests and by `rain fmt` to check that
//! formatting never changes a program.

use crate::ast::*;

/// Dumps a file, one top-level item per line.
pub fn file(f: &File) -> String {
    f.items.iter().map(expr).collect::<Vec<_>>().join("\n")
}

/// Dumps one expression.
pub fn expr(e: &Expr) -> String {
    let mut out = String::new();
    write_expr(&mut out, e);
    out
}

fn list(out: &mut String, head: &str, items: &[Expr]) {
    out.push('(');
    out.push_str(head);
    for i in items {
        out.push(' ');
        write_expr(out, i);
    }
    out.push(')');
}

fn str_lit(out: &mut String, lit: &StrLit) {
    if let [StrPart::Text(t)] = lit.parts.as_slice() {
        out.push_str(&format!("{t:?}"));
        return;
    }
    out.push_str("(str");
    for p in &lit.parts {
        out.push(' ');
        match p {
            StrPart::Text(t) => out.push_str(&format!("{t:?}")),
            StrPart::Interp(e) => {
                out.push_str("#{");
                write_expr(out, e);
                out.push('}');
            }
        }
    }
    out.push(')');
}

/// Dumps a type.
pub fn ty(t: &Type) -> String {
    match &t.kind {
        TypeKind::Named { path, args } if args.is_empty() => path.text(),
        TypeKind::Named { path, args } => {
            format!(
                "({} {})",
                path.text(),
                args.iter().map(ty).collect::<Vec<_>>().join(" ")
            )
        }
        TypeKind::Union(m) => format!("(| {})", m.iter().map(ty).collect::<Vec<_>>().join(" ")),
        TypeKind::Nilable(t) => format!("{}?", ty(t)),
        TypeKind::Pointer(t) => format!("{}*", ty(t)),
        TypeKind::Tuple(m) => format!("{{{}}}", m.iter().map(ty).collect::<Vec<_>>().join(" ")),
        TypeKind::Proc { params, muts, ret } => format!(
            "(-> ({}) {})",
            params
                .iter()
                .zip(muts)
                .map(|(p, m)| format!("{}{}", if *m { "mut " } else { "" }, ty(p)))
                .collect::<Vec<_>>()
                .join(" "),
            ret.as_ref().map_or("_".to_string(), |r| ty(r))
        ),
        TypeKind::SelfType => "self".to_string(),
        TypeKind::Int(text) => text.clone(),
    }
}

fn arg(out: &mut String, a: &Arg) {
    match a {
        Arg::Pos(e) => write_expr(out, e),
        Arg::Named(n, e) => {
            out.push_str(&n.text);
            out.push_str(": ");
            write_expr(out, e);
        }
        Arg::Splat(e) => {
            out.push_str("(* ");
            write_expr(out, e);
            out.push(')');
        }
        Arg::Mut(e) => {
            out.push_str("(mut ");
            write_expr(out, e);
            out.push(')');
        }
        Arg::Type(t) => {
            out.push_str("(type ");
            out.push_str(&ty(t));
            out.push(')');
        }
        Arg::ShortBlock(e) => {
            out.push_str("(&. ");
            write_expr(out, e);
            out.push(')');
        }
        Arg::BlockPass(e) => {
            out.push_str("(& ");
            write_expr(out, e);
            out.push(')');
        }
    }
}

fn args(out: &mut String, a: &[Arg]) {
    for x in a {
        out.push(' ');
        arg(out, x);
    }
}

fn param(p: &Param) -> String {
    let mut s = String::new();
    match p.mode {
        Mode::Mut => s.push_str("mut "),
        Mode::Own => s.push_str("own "),
        Mode::Borrow => {}
    }
    if p.splat {
        s.push('*');
    }
    s.push_str(&p.name.text);
    if let Some(t) = &p.ty {
        s.push_str(" : ");
        s.push_str(&ty(t));
    }
    if let Some(d) = &p.default {
        s.push_str(" = ");
        s.push_str(&expr(d));
    }
    format!("[{s}]")
}

fn body(out: &mut String, head: &str, b: &[Expr]) {
    list(out, head, b);
}

fn annotations(out: &mut String, a: &[Annotation]) {
    for an in a {
        out.push_str("@[");
        out.push_str(&an.path.text());
        if let Some(a) = &an.args {
            out.push('(');
            let mut s = String::new();
            args(&mut s, a);
            out.push_str(s.trim_start());
            out.push(')');
        }
        out.push_str("] ");
    }
}

fn type_param(tp: &TypeParam) -> String {
    if tp.constraints.is_empty() {
        tp.name.text.clone()
    } else {
        format!(
            "[{} : {}]",
            tp.name.text,
            tp.constraints
                .iter()
                .map(ty)
                .collect::<Vec<_>>()
                .join(" & ")
        )
    }
}

fn pattern(p: &Pattern) -> String {
    match &p.kind {
        PatternKind::Wildcard => "_".to_string(),
        PatternKind::Bind(n) => n.text.clone(),
        PatternKind::Literal(e) => expr(e),
        PatternKind::Path(path) => path.text(),
        PatternKind::Destructure { path, fields } => format!(
            "({} {})",
            path.text(),
            fields
                .iter()
                .map(|(l, p)| match l {
                    Some(l) => format!("{}: {}", l.text, pattern(p)),
                    None => pattern(p),
                })
                .collect::<Vec<_>>()
                .join(" ")
        ),
        PatternKind::Tuple(ps) => format!(
            "{{{}}}",
            ps.iter().map(pattern).collect::<Vec<_>>().join(" ")
        ),
    }
}

fn opt(out: &mut String, head: &str, e: &Option<Box<Expr>>) {
    match e {
        Some(e) => {
            out.push('(');
            out.push_str(head);
            out.push(' ');
            write_expr(out, e);
            out.push(')');
        }
        None => {
            out.push('(');
            out.push_str(head);
            out.push(')');
        }
    }
}

fn write_expr(out: &mut String, e: &Expr) {
    match &e.kind {
        ExprKind::Nil => out.push_str("nil"),
        ExprKind::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        ExprKind::Int(s) | ExprKind::Float(s) => out.push_str(s),
        ExprKind::Char(c) => out.push_str(&format!("{c:?}")),
        ExprKind::Str(lit) => str_lit(out, lit),
        ExprKind::Heredoc { lit, .. } => {
            out.push_str("(heredoc ");
            str_lit(out, lit);
            out.push(')');
        }
        ExprKind::Symbol(s) => {
            out.push(':');
            out.push_str(s);
        }
        ExprKind::Regex { source, flags } => {
            out.push_str("(regex ");
            out.push_str(&format!("{source:?}"));
            out.push_str(flags);
            out.push(')');
        }
        ExprKind::Array { elems, of } => {
            list(out, "array", elems);
            if let Some(t) = of {
                out.push_str(&format!(" of {}", ty(t)));
            }
        }
        ExprKind::Hash { entries, of } => {
            out.push_str("(hash");
            for (k, v) in entries {
                out.push_str(" (");
                write_expr(out, k);
                out.push_str(" => ");
                write_expr(out, v);
                out.push(')');
            }
            out.push(')');
            if let Some((k, v)) = of {
                out.push_str(&format!(" of {} => {}", ty(k), ty(v)));
            }
        }
        ExprKind::Tuple(elems) => list(out, "tuple", elems),
        ExprKind::Range {
            from,
            to,
            exclusive,
        } => {
            out.push_str(if *exclusive { "(..." } else { "(.." });
            out.push(' ');
            match from {
                Some(f) => write_expr(out, f),
                None => out.push('_'),
            }
            out.push(' ');
            match to {
                Some(t) => write_expr(out, t),
                None => out.push('_'),
            }
            out.push(')');
        }
        ExprKind::Ident(n) => out.push_str(n),
        ExprKind::Field(n) => {
            out.push('@');
            out.push_str(n);
        }
        ExprKind::OtherField { recv, name } => {
            out.push_str("(.@ ");
            write_expr(out, recv);
            out.push(' ');
            out.push_str(&name.text);
            out.push(')');
        }
        ExprKind::Path(p) => out.push_str(&p.text()),
        ExprKind::SelfValue => out.push_str("self"),
        ExprKind::ImplicitObj => out.push_str("_obj"),
        ExprKind::Call {
            recv,
            name,
            args: a,
            block,
            ..
        } => {
            match recv {
                Some(r) => {
                    out.push_str("(. ");
                    write_expr(out, r);
                    out.push(' ');
                }
                None => out.push_str("(call "),
            }
            out.push_str(&name.text);
            args(out, a);
            if let Some(b) = block {
                out.push_str(" (block [");
                out.push_str(
                    &b.params
                        .iter()
                        .map(|p| {
                            let m = if p.mutable { "mut " } else { "" };
                            format!("{m}{}", p.name.text)
                        })
                        .collect::<Vec<_>>()
                        .join(" "),
                );
                out.push(']');
                for s in &b.body {
                    out.push(' ');
                    write_expr(out, s);
                }
                out.push(')');
            }
            out.push(')');
        }
        ExprKind::Index {
            recv,
            args: a,
            nilable,
        } => {
            out.push_str(if *nilable { "([]? " } else { "([] " });
            write_expr(out, recv);
            args(out, a);
            out.push(')');
        }
        ExprKind::Binary { op, lhs, rhs } => {
            out.push('(');
            out.push_str(op.text());
            out.push(' ');
            write_expr(out, lhs);
            out.push(' ');
            write_expr(out, rhs);
            out.push(')');
        }
        ExprKind::Unary { op, expr: inner } => {
            out.push('(');
            out.push_str(op.text());
            out.push_str("u ");
            write_expr(out, inner);
            out.push(')');
        }
        ExprKind::Ternary { cond, then, els } => list(
            out,
            "?",
            &[(**cond).clone(), (**then).clone(), (**els).clone()],
        ),
        ExprKind::Assign { target, value } => {
            list(out, "=", &[(**target).clone(), (**value).clone()])
        }
        ExprKind::OpAssign { target, op, value } => list(
            out,
            &format!("{op}="),
            &[(**target).clone(), (**value).clone()],
        ),
        ExprKind::LocalDecl { name, ty: t, value } => {
            out.push_str(&format!("(let {} : {} ", name.text, ty(t)));
            write_expr(out, value);
            out.push(')');
        }
        ExprKind::MultiAssign { targets, values } => {
            out.push_str("(multi= ");
            list(out, "", targets);
            out.push(' ');
            list(out, "", values);
            out.push(')');
        }
        ExprKind::If {
            cond,
            then,
            elsifs,
            els,
            suffix,
        } => {
            out.push_str(if *suffix { "(if-suffix " } else { "(if " });
            write_expr(out, cond);
            out.push(' ');
            body(out, "then", then);
            for (c, b) in elsifs {
                out.push_str(" (elsif ");
                write_expr(out, c);
                out.push(' ');
                body(out, "then", b);
                out.push(')');
            }
            if let Some(b) = els {
                out.push(' ');
                body(out, "else", b);
            }
            out.push(')');
        }
        ExprKind::Unless {
            cond,
            then,
            els,
            suffix,
        } => {
            out.push_str(if *suffix {
                "(unless-suffix "
            } else {
                "(unless "
            });
            write_expr(out, cond);
            out.push(' ');
            body(out, "then", then);
            if let Some(b) = els {
                out.push(' ');
                body(out, "else", b);
            }
            out.push(')');
        }
        ExprKind::While {
            cond,
            body: b,
            until,
        } => {
            out.push_str(if *until { "(until " } else { "(while " });
            write_expr(out, cond);
            out.push(' ');
            body(out, "do", b);
            out.push(')');
        }
        ExprKind::CaseWhen {
            subject,
            whens,
            els,
        } => {
            out.push_str("(case ");
            match subject {
                Some(s) => write_expr(out, s),
                None => out.push('_'),
            }
            for w in whens {
                out.push_str(" (when ");
                list(out, "", &w.values);
                out.push(' ');
                body(out, "then", &w.body);
                out.push(')');
            }
            if let Some(b) = els {
                out.push(' ');
                body(out, "else", b);
            }
            out.push(')');
        }
        ExprKind::CaseIn { subject, arms, els } => {
            out.push_str("(case-in ");
            write_expr(out, subject);
            for a in arms {
                out.push_str(" (in [");
                out.push_str(
                    &a.patterns
                        .iter()
                        .map(pattern)
                        .collect::<Vec<_>>()
                        .join(", "),
                );
                out.push_str("] ");
                if let Some(g) = &a.guard {
                    out.push_str("(if ");
                    write_expr(out, g);
                    out.push_str(") ");
                }
                body(out, "then", &a.body);
                out.push(')');
            }
            if let Some(b) = els {
                out.push(' ');
                body(out, "else", b);
            }
            out.push(')');
        }
        ExprKind::Return(v) => opt(out, "return", v),
        ExprKind::Next(v) => opt(out, "next", v),
        ExprKind::Break(v) => opt(out, "break", v),
        ExprKind::Yield { args: a, .. } => {
            out.push_str("(yield");
            args(out, a);
            out.push(')');
        }
        ExprKind::Super(a) => {
            out.push_str("(super");
            args(out, a);
            out.push(')');
        }
        ExprKind::Try(inner) => opt(out, "try", &Some(inner.clone())),
        ExprKind::Unsafe(b) => body(out, "unsafe", b),
        ExprKind::Proc {
            params,
            ret,
            body: b,
            ..
        } => {
            out.push_str("(proc (");
            out.push_str(&params.iter().map(param).collect::<Vec<_>>().join(" "));
            out.push(')');
            if let Some(r) = ret {
                out.push_str(&format!(" : {}", ty(r)));
            }
            for s in b {
                out.push(' ');
                write_expr(out, s);
            }
            out.push(')');
        }
        ExprKind::Paren(inner) => opt(out, "paren", &Some(inner.clone())),
        ExprKind::Magic(m) => out.push_str(m),
        ExprKind::Require { path, .. } => out.push_str(&format!("(require {path:?})")),
        ExprKind::Def(d) => {
            out.push('(');
            annotations(out, &d.annotations);
            if d.private_drop {
                out.push_str("private-drop ");
            } else if d.private {
                out.push_str("private ");
            }
            if d.is_abstract {
                out.push_str("abstract ");
            }
            if d.is_override {
                out.push_str("override ");
            }
            out.push_str("def ");
            if d.class_method {
                out.push_str("self.");
            }
            out.push_str(&d.name.text);
            out.push_str(" (");
            let mut ps: Vec<String> = d.params.iter().map(param).collect();
            if let Some(b) = &d.block_param {
                ps.push(format!(
                    "[&{}{}]",
                    b.name.as_ref().map_or("", |n| n.text.as_str()),
                    b.ty.as_ref()
                        .map_or(String::new(), |t| format!(" : {}", ty(t)))
                ));
            }
            out.push_str(&ps.join(" "));
            out.push(')');
            if let Some(r) = &d.ret {
                out.push_str(&format!(" : {}", ty(r)));
            }
            if !d.forall.is_empty() {
                out.push_str(&format!(
                    " forall {}",
                    d.forall
                        .iter()
                        .map(type_param)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            for s in d.contracts.iter().chain(&d.body) {
                out.push(' ');
                write_expr(out, s);
            }
            out.push(')');
        }
        ExprKind::Contract(c) => {
            out.push('(');
            if c.dev {
                out.push_str("dev ");
            }
            out.push_str(c.kind.text());
            out.push(' ');
            write_expr(out, &c.cond);
            if let Some(m) = &c.message {
                out.push(' ');
                write_expr(out, m);
            }
            out.push(')');
        }
        ExprKind::TypeDecl(t) => {
            out.push('(');
            annotations(out, &t.annotations);
            if t.private {
                out.push_str("private ");
            }
            if t.is_abstract {
                out.push_str("abstract ");
            }
            out.push_str(t.keyword.text());
            out.push(' ');
            out.push_str(&t.name.text);
            if !t.params.is_empty() {
                out.push_str(&format!(
                    "({})",
                    t.params
                        .iter()
                        .map(type_param)
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            if let Some(p) = &t.parent {
                out.push_str(&format!(" < {}", ty(p)));
            }
            for s in &t.body {
                out.push(' ');
                write_expr(out, s);
            }
            out.push(')');
        }
        ExprKind::Enum(en) => {
            out.push('(');
            annotations(out, &en.annotations);
            if en.private {
                out.push_str("private ");
            }
            out.push_str("enum ");
            out.push_str(&en.name.text);
            if let Some(b) = &en.base {
                out.push_str(&format!(" : {}", ty(b)));
            }
            for s in &en.body {
                out.push(' ');
                write_expr(out, s);
            }
            out.push(')');
        }
        ExprKind::EnumMember(m) => {
            out.push_str("(member ");
            out.push_str(&m.name.text);
            if let Some(f) = &m.fields {
                out.push_str(&format!(
                    " ({})",
                    f.iter().map(param).collect::<Vec<_>>().join(" ")
                ));
            }
            if let Some(v) = &m.value {
                out.push_str(" = ");
                write_expr(out, v);
            }
            out.push(')');
        }
        ExprKind::FieldDecl(f) => {
            out.push('(');
            annotations(out, &f.annotations);
            if f.private_drop {
                out.push_str("private-drop ");
            }
            match f.accessor {
                Some(k) => {
                    out.push_str(k.text());
                    out.push(' ');
                }
                None => out.push_str("field "),
            }
            out.push_str(&f.name.text);
            out.push_str(" : ");
            out.push_str(&ty(&f.ty));
            if let Some(d) = &f.default {
                out.push_str(" = ");
                write_expr(out, d);
            }
            out.push(')');
        }
        ExprKind::Include(t) => out.push_str(&format!("(include {})", ty(t))),
        ExprKind::Delegate { methods, to } => {
            out.push_str("(delegate ");
            out.push_str(
                &methods
                    .iter()
                    .map(|m| m.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
            );
            out.push_str(" to: ");
            write_expr(out, to);
            out.push(')');
        }
        ExprKind::PrivateNew { drop } => out.push_str(if *drop {
            "(private-drop new)"
        } else {
            "(private new)"
        }),
        ExprKind::PrivateConst(inner) => {
            out.push_str("(private ");
            write_expr(out, inner);
            out.push(')');
        }
        ExprKind::Test {
            kind,
            name,
            body: b,
            ..
        } => body(out, &format!("{} {name:?}", kind.keyword()), b),
        ExprKind::Alias {
            name,
            ty: t,
            private,
        } => out.push_str(&format!(
            "({}alias {} = {})",
            if *private { "private " } else { "" },
            name.text,
            ty(t)
        )),
        ExprKind::Lib {
            annotations: a,
            name,
            funs,
            items,
        } => {
            out.push('(');
            annotations(out, a);
            out.push_str("lib ");
            out.push_str(&name.text);
            for f in funs {
                out.push_str(" (fun ");
                annotations(out, &f.annotations);
                out.push_str(&f.name.text);
                if let Some(c) = &f.c_name {
                    out.push_str(" = ");
                    out.push_str(&c.text);
                }
                out.push_str(" (");
                let ps: Vec<String> = f
                    .params
                    .iter()
                    .map(|(n, t)| match n {
                        Some(n) => format!("{} : {}", n.text, ty(t)),
                        None => ty(t),
                    })
                    .collect();
                out.push_str(&ps.join(", "));
                if f.variadic {
                    out.push_str(", ...");
                }
                out.push(')');
                if let Some(r) = &f.ret {
                    out.push_str(&format!(" : {}", ty(r)));
                }
                out.push(')');
            }
            for i in items {
                out.push(' ');
                write_expr(out, i);
            }
            out.push(')');
        }
        ExprKind::Error => out.push_str("<error>"),
    }
}
