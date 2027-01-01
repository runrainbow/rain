//! The doc-example lint (SPEC §16, decided for M11): in a library drop and
//! the standard library, every public declaration's doc comment has a
//! ` ```rain ` example (L0004). Programs are exempt, and a drop whose
//! `rain.yml` says `doc_examples: false` turns it off.

use crate::doc_comments::Comments;
use crate::drop::{Drop, DropFile};
use rain_diagnostics::codes::L0004;
use rain_diagnostics::{Diagnostic, SourceMap, Span};
use rain_syntax::ast::{self, ExprKind as AK};

/// Whether a drop is a library: it has a `rain.yml` and its entry file is
/// `src/NAME.rn`, or it's a standard drop.
pub fn is_library(d: &Drop) -> bool {
    if d.std {
        return true;
    }
    d.manifest.is_some()
        && d.files
            .first()
            .is_some_and(|f| f.path.file_name().is_some_and(|n| n != "main.rn"))
}

/// Whether `rain check` reports L0004 for a drop: it's a library and its
/// `rain.yml` doesn't say `doc_examples: false`.
pub fn wanted(d: &Drop) -> bool {
    is_library(d) && d.manifest.as_ref().is_none_or(|m| m.doc_examples)
}

/// L0004 for each public declaration in `files` whose doc comment has no
/// ` ```rain ` example.
pub fn missing_examples(map: &SourceMap, files: &[DropFile]) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    // A type reopened in several places needs an example at one of them.
    let mut types: Vec<(String, bool, Span, &'static str)> = Vec::new();
    for f in files {
        let src = map.file(f.id);
        let comments = Comments::new(&src.text, &f.ast);
        let line_of = |pos: u32| comments.line_of(pos);
        // Whether the doc comment above line `l` has an example.
        let has_example = |l: usize| comments.above(l).contains(&"# ```rain");
        let mut decls = Vec::new();
        for item in &f.ast.items {
            public_decls(item, &mut decls);
        }
        for (what, name, span) in decls {
            let has = has_example(line_of(span.start));
            if what != "method" {
                match types.iter_mut().find(|t| t.0 == name) {
                    Some(t) => t.1 |= has,
                    None => types.push((name, has, span, what)),
                }
                continue;
            }
            if !has {
                out.push(
                    Diagnostic::new(&L0004, format!("public {what} `{name}` has no doc example"))
                        .at(span)
                        .help("add a ```rain example to its doc comment; `rain test` runs it"),
                );
            }
        }
    }
    for (name, has, span, what) in types {
        if !has {
            out.push(
                Diagnostic::new(&L0004, format!("public {what} `{name}` has no doc example"))
                    .at(span)
                    .help("add a ```rain example to its doc comment; `rain test` runs it"),
            );
        }
    }
    out.sort_by_key(|d| d.span.map(|s| (s.file, s.start)));
    out
}

/// Public declarations under `e`: what each is, its name and where.
fn public_decls(e: &ast::Expr, out: &mut Vec<(&'static str, String, Span)>) {
    match &e.kind {
        AK::Def(d) if !d.private && d.name.text != "finalize" => {
            out.push(("method", d.name.text.clone(), d.name.span));
        }
        AK::TypeDecl(t) if !t.private => {
            out.push(("type", t.name.text.clone(), t.name.span));
            for x in &t.body {
                public_decls(x, out);
            }
        }
        AK::Enum(en) if !en.private => {
            out.push(("enum", en.name.text.clone(), en.name.span));
            for x in &en.body {
                public_decls(x, out);
            }
        }
        _ => {}
    }
}
