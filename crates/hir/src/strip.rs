//! A file's declarations without the bodies a dependent never checks, as
//! an interface file keeps them (docs/interfaces.md).
//!
//! A program that requires a drop with an up-to-date interface file
//! collects that drop's declarations from these trees instead of parsing
//! its source: the same declarations in the same order, so every type,
//! function and constant gets the id a full build gives it. The bodies
//! left out come from the interface file's saved checked bodies
//! ([`crate::InputDrop::stripped`]).
//!
//! A body is left out only when nothing collecting or checking other code
//! needs from it: its return type is written (or it's public, so `Nil`),
//! its block type doesn't come from its first `yield`, it reads no
//! template or embedded file and no `__FILE__`, `__DIR__` or `__LINE__`
//! (whose values depend on where it is), and it isn't a one-line `def`
//! (whose line counts as its signature). What collecting still reads in a
//! body left out stays, as markers: each regex literal (a hidden constant
//! each, numbered in order) and whether it yields.

use rain_syntax::ast::{self, ExprKind as AK};

/// Whether an interface file leaves `def`'s body out (see the module's
/// documentation).
pub fn strippable(def: &ast::Def) -> bool {
    let known_ret = def.ret.is_some() || !def.private;
    let infers_block = def.private
        && match &def.block_param {
            Some(bp) => bp.ty.is_none(),
            None => body_yields(&def.body),
        };
    known_ret && !infers_block && !def.one_line && !def.body.iter().any(uses_file_macros)
}

/// Whether `e` reads a template or an embedded file (`template`, `embed`,
/// `embed_text`), or where it is (`__FILE__`, `__DIR__`, `__LINE__`):
/// checking it depends on more than its text.
pub(crate) fn uses_file_macros(e: &ast::Expr) -> bool {
    matches!(&e.kind, AK::Call { recv: None, name, .. }
        if name.text == "template" || name.text == "embed" || name.text == "embed_text")
        || matches!(&e.kind, AK::Magic(_))
        || e.children().into_iter().any(uses_file_macros)
}

/// Whether statements `yield` (outside nested definitions).
pub(crate) fn body_yields(stmts: &[ast::Expr]) -> bool {
    fn walk(e: &ast::Expr) -> bool {
        match &e.kind {
            AK::Yield { .. } => true,
            AK::Def(_) | AK::TypeDecl(_) | AK::Proc { .. } => false,
            _ => e.children().into_iter().any(walk),
        }
    }
    stmts.iter().any(walk)
}

/// The regex literals collecting would meet in `e`, in its order
/// (`Checker::collect_regexes`).
fn regexes(e: &ast::Expr, out: &mut Vec<ast::Expr>) {
    if let AK::Regex { .. } = &e.kind {
        out.push(e.clone());
        return;
    }
    for c in e.children() {
        regexes(c, out);
    }
}

/// `file` as an interface file keeps it: every declaration, with the
/// bodies [`strippable`] allows left out, statements outside definitions
/// reduced to their regex literals, and no comments.
pub fn strip_file(file: &ast::File) -> ast::File {
    ast::File {
        items: strip_items(&file.items),
        comments: Vec::new(),
    }
}

fn strip_items(items: &[ast::Expr]) -> Vec<ast::Expr> {
    let mut out = Vec::new();
    for item in items {
        match &item.kind {
            AK::Def(d) => out.push(ast::Expr::new(AK::Def(Box::new(strip_def(d))), item.span)),
            AK::TypeDecl(t) => {
                let mut t = (**t).clone();
                t.body = strip_items(&t.body);
                out.push(ast::Expr::new(AK::TypeDecl(Box::new(t)), item.span));
            }
            AK::Enum(e) => {
                let mut e = (**e).clone();
                e.body = strip_items(&e.body);
                out.push(ast::Expr::new(AK::Enum(Box::new(e)), item.span));
            }
            AK::Assign { target, .. } if matches!(target.kind, AK::Path(_)) => {
                out.push(item.clone())
            }
            AK::Require { .. }
            | AK::Alias { .. }
            | AK::Lib { .. }
            | AK::Test { .. }
            | AK::FieldDecl(_)
            | AK::Include(_)
            | AK::Delegate { .. }
            | AK::EnumMember(_)
            | AK::PrivateNew { .. }
            | AK::PrivateConst(_) => out.push(item.clone()),
            _ => regexes(item, &mut out),
        }
    }
    out
}

fn strip_def(def: &ast::Def) -> ast::Def {
    if !strippable(def) {
        return def.clone();
    }
    let mut body = Vec::new();
    for e in &def.body {
        regexes(e, &mut body);
    }
    if body_yields(&def.body) {
        body.push(ast::Expr::new(
            AK::Yield {
                args: Vec::new(),
                parens: false,
            },
            def.name.span,
        ));
    }
    ast::Def {
        annotations: def.annotations.clone(),
        private: def.private,
        private_drop: def.private_drop,
        is_abstract: def.is_abstract,
        is_override: def.is_override,
        class_method: def.class_method,
        name: def.name.clone(),
        parens: def.parens,
        params: def.params.clone(),
        block_param: def.block_param.clone(),
        ret: def.ret.clone(),
        forall: def.forall.clone(),
        body,
        one_line: def.one_line,
        contracts: def.contracts.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rain_diagnostics::FileId;

    fn parse(src: &str) -> ast::File {
        let p = rain_syntax::parse(FileId(0), src);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        p.file
    }

    fn def_bodies(f: &ast::File) -> Vec<(String, usize)> {
        let mut out = Vec::new();
        fn walk(items: &[ast::Expr], out: &mut Vec<(String, usize)>) {
            for i in items {
                match &i.kind {
                    AK::Def(d) => out.push((d.name.text.clone(), d.body.len())),
                    AK::TypeDecl(t) => walk(&t.body, out),
                    _ => {}
                }
            }
        }
        walk(&f.items, &mut out);
        out
    }

    #[test]
    fn bodies_left_out_keep_what_collecting_reads() {
        let f = parse(
            r#"struct Box
  getter v : Int64

  def big : Int64
    x = 1
    y = /a+/
    x + 2
  end

  def each(& : Int64 -> Nil) : Nil
    yield @v
  end

  private def helper
    @v + 1
  end

  private def walk(&)
    yield 1
  end

  def here : String
    __FILE__
  end

  def small : Int64 = 3
end

puts Box.new(1).big
X = /b/
"#,
        );
        let s = strip_file(&f);
        assert_eq!(
            def_bodies(&s),
            vec![
                ("big".into(), 1),    // its regex
                ("each".into(), 1),   // `yield`
                ("helper".into(), 1), // return type inferred: kept
                ("walk".into(), 1),   // block type inferred: kept
                ("here".into(), 1),   // `__FILE__`: kept
                ("small".into(), 1),  // one line: kept
            ]
        );
        // The statement went; the constant stayed.
        assert_eq!(s.items.len(), 2);
        assert!(matches!(s.items[1].kind, AK::Assign { .. }));
    }
}
