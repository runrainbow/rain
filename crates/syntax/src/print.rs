//! Prints syntax the compiler builds itself, such as the methods a derive
//! writes (`rain query expand`), as Rain source. Unlike [`crate::fmt`], it
//! needs no source text: literals print from their values. It covers the
//! expressions generated code uses; anything else prints as its debug
//! form in a comment.

use crate::ast::{Arg, Def, Expr, ExprKind, Mode, StrPart, Type, TypeKind};

/// A method's definition: `def name(params) : ret` (the parameter and
/// return types are given, since generated methods leave them out), its
/// body, and `end`.
pub fn def(d: &Def, params: &[(Mode, String, String)], ret: &str) -> String {
    let ps: Vec<String> = params
        .iter()
        .map(|(mode, name, ty)| {
            let m = match mode {
                Mode::Own => "own ",
                Mode::Mut => "mut ",
                Mode::Borrow => "",
            };
            format!("{m}{name} : {ty}")
        })
        .collect();
    let mut out = format!("def {}", d.name.text);
    if !ps.is_empty() {
        out.push_str(&format!("({})", ps.join(", ")));
    }
    if !ret.is_empty() && ret != "Nil" {
        out.push_str(&format!(" : {ret}"));
    }
    out.push('\n');
    for e in &d.body {
        out.push_str(&stmt(e, 1));
    }
    out.push_str("end\n");
    out
}

/// A statement, indented `depth` levels, with its line break.
fn stmt(e: &Expr, depth: usize) -> String {
    let pad = "  ".repeat(depth);
    if let ExprKind::If {
        cond,
        then,
        elsifs,
        els,
        suffix: true,
    } = &e.kind
        && then.len() == 1
        && elsifs.is_empty()
        && els.is_none()
    {
        return format!("{pad}{} if {}\n", expr(&then[0]), expr(cond));
    }
    format!("{pad}{}\n", expr(e))
}

fn args(a: &[Arg]) -> String {
    a.iter()
        .map(|a| match a {
            Arg::Pos(e) => expr(e),
            Arg::Named(n, e) => format!("{}: {}", n.text, expr(e)),
            Arg::Mut(e) => format!("mut {}", expr(e)),
            Arg::Splat(e) => format!("*{}", expr(e)),
            #[allow(unreachable_patterns)]
            other => format!("{other:?}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// An expression on one line.
pub fn expr(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Nil => "nil".into(),
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::Int(t) | ExprKind::Float(t) => t.clone(),
        ExprKind::Char(c) => match c {
            '\'' => "'\\''".into(),
            '\\' => "'\\\\'".into(),
            '\n' => "'\\n'".into(),
            '\t' => "'\\t'".into(),
            '\0' => "'\\0'".into(),
            c => format!("'{c}'"),
        },
        ExprKind::Symbol(s) => format!(":{s}"),
        ExprKind::Array { elems, of } => {
            let items: Vec<String> = elems.iter().map(expr).collect();
            match of {
                Some(t) => format!("[{}] of {}", items.join(", "), ty(t)),
                None => format!("[{}]", items.join(", ")),
            }
        }
        ExprKind::Hash { entries, of } => {
            let items: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{} => {}", expr(k), expr(v)))
                .collect();
            match of {
                Some((k, v)) => format!("{{{}}} of {} => {}", items.join(", "), ty(k), ty(v)),
                None => format!("{{{}}}", items.join(", ")),
            }
        }
        ExprKind::Tuple(items) => {
            let items: Vec<String> = items.iter().map(expr).collect();
            format!("{{{}}}", items.join(", "))
        }
        ExprKind::Ident(n) => n.clone(),
        ExprKind::Field(f) => format!("@{f}"),
        ExprKind::OtherField { recv, name } => format!("{}.@{}", expr(recv), name.text),
        ExprKind::SelfValue => "self".into(),
        ExprKind::Path(p) => p.text(),
        ExprKind::Paren(inner) => format!("({})", expr(inner)),
        ExprKind::Binary { op, lhs, rhs } => format!("{} {} {}", expr(lhs), op.text(), expr(rhs)),
        ExprKind::Unary { op, expr: inner } => format!("{}{}", op.text(), expr(inner)),
        ExprKind::Assign { target, value } => format!("{} = {}", expr(target), expr(value)),
        ExprKind::Return(v) => match v {
            Some(v) => format!("return {}", expr(v)),
            None => "return".into(),
        },
        ExprKind::Str(lit) => {
            let mut out = String::from("\"");
            for part in &lit.parts {
                match part {
                    StrPart::Text(t) => {
                        let mut chars = t.chars().peekable();
                        while let Some(c) = chars.next() {
                            match c {
                                '"' => out.push_str("\\\""),
                                '\\' => out.push_str("\\\\"),
                                '\n' => out.push_str("\\n"),
                                '#' if chars.peek() == Some(&'{') => out.push_str("\\#"),
                                c => out.push(c),
                            }
                        }
                    }
                    StrPart::Interp(e) => out.push_str(&format!("#{{{}}}", expr(e))),
                }
            }
            out.push('"');
            out
        }
        ExprKind::Call {
            recv,
            name,
            args: a,
            ..
        } => {
            let head = match recv {
                Some(r) => format!("{}.{}", expr(r), name.text),
                None => name.text.clone(),
            };
            if a.is_empty() {
                head
            } else {
                format!("{head}({})", args(a))
            }
        }
        ExprKind::If {
            cond, then, els, ..
        } => {
            let then: Vec<String> = then.iter().map(expr).collect();
            match els {
                Some(e) => {
                    let e: Vec<String> = e.iter().map(expr).collect();
                    format!("{} ? {} : {}", expr(cond), then.join("; "), e.join("; "))
                }
                None => format!("{} if {}", then.join("; "), expr(cond)),
            }
        }
        other => format!("# {other:?}"),
    }
}

/// A type as written: `Array(String)`, `{Int32, Int32}`, `String?`.
pub fn ty(t: &Type) -> String {
    match &t.kind {
        TypeKind::Named { path, args } => {
            if args.is_empty() {
                path.text()
            } else {
                let a: Vec<String> = args.iter().map(ty).collect();
                format!("{}({})", path.text(), a.join(", "))
            }
        }
        TypeKind::Union(ms) => ms.iter().map(ty).collect::<Vec<_>>().join(" | "),
        TypeKind::Nilable(inner) => format!("{}?", ty(inner)),
        TypeKind::Pointer(inner) => format!("{}*", ty(inner)),
        TypeKind::Tuple(ms) => format!("{{{}}}", ms.iter().map(ty).collect::<Vec<_>>().join(", ")),
        TypeKind::Proc { params, muts, ret } => {
            let ps: Vec<String> = params
                .iter()
                .zip(muts)
                .map(|(p, m)| format!("{}{}", if *m { "mut " } else { "" }, ty(p)))
                .collect();
            let r = ret.as_ref().map(|r| ty(r)).unwrap_or_default();
            if ps.len() == 1 {
                format!("{} -> {r}", ps[0])
            } else {
                format!("({}) -> {r}", ps.join(", "))
            }
        }
        TypeKind::SelfType => "self".into(),
        TypeKind::Int(text) => text.clone(),
    }
}
