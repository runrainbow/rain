//! What other drops see of a drop's declarations: its interface trees
//! without the private declarations no other drop's check or build can
//! reach (docs/interfaces.md, "Hashes"; SPEC §3, drop-private).
//!
//! A drop's interface hash is made from this view, so editing a private
//! helper, even its signature, doesn't make dependents check again. Its
//! own check still sees every declaration (its records are keyed by all
//! of them, [`crate::strip_file`]).
//!
//! Other drops can't name a private declaration, but code they compile
//! can reach one: a generic or yielding body (monomorphized or inlined in
//! the caller's build), an interface's methods (compiled for each type
//! that includes it), a default (copied into each call), a field's type
//! (the layout). So a private declaration stays in the view when its
//! name is written anywhere such code, or a public declaration, could
//! reach it from:
//!
//! - every public declaration's signature, annotations, fields, constants,
//!   aliases, `include`s and `delegate`s, and a method's whole text when
//!   its body is compiled elsewhere (a one-line body other drops don't
//!   compile only counts as text: what it calls isn't reached through it);
//! - the names the compiler calls on its own (`to_s` for interpolation,
//!   `==`, `hash`, `clone`, `inspect`, `each`, `finalize`, ...);
//! - and, in turn, the text of every private declaration kept so.
//!
//! Names are matched as words, with no resolution: a public method `size`
//! anywhere keeps every private `size`. That only keeps more than needed.
//! A private instance method of a module is always kept: it's included
//! into other drops' types. `test` blocks are left out: no other drop
//! compiles them.

use std::collections::BTreeSet;

use rain_diagnostics::{FileId, Span};
use rain_syntax::ast::{self, ExprKind as AK};
use rain_syntax::lexer::{LexPart, Tok, Token};

/// Names the compiler calls without their being written: interpolation,
/// comparisons, derives, drops, `case`, indexing.
const IMPLICIT: &[&str] = &[
    "to_s", "inspect", "clone", "hash", "==", "!=", "===", "<=>", "=~", "size", "[]", "[]?", "[]=",
    "each", "finalize", "to_json", "to_yaml", "call", "new",
];

/// One file of a drop: its tree as parsed from source, its id and text.
pub struct ViewFile<'a> {
    /// The tree from source (not an interface file's stripped tree, whose
    /// left-out bodies would hide names).
    pub tree: &'a ast::File,
    /// Its id (spans point into it).
    pub id: FileId,
    /// Its text.
    pub text: &'a str,
}

/// A private declaration: kept once its name is reached.
struct Unit<'a> {
    name: String,
    item: &'a ast::Expr,
    file: usize,
    /// Kept whatever names say (a module's instance method).
    always: bool,
    /// Inside a generic type or a module (its methods are compiled
    /// elsewhere).
    ctx: Ctx,
}

#[derive(Clone, Copy)]
struct Ctx {
    generic: bool,
    module: bool,
}

struct Walk<'a> {
    tokens: Vec<Vec<Token>>,
    names: BTreeSet<String>,
    units: Vec<Unit<'a>>,
}

/// `files` as interface files keep them ([`crate::strip_file`]), less the
/// private declarations no other drop can reach and `test` blocks (see the
/// module's documentation). Names are drop-wide, so this takes every file.
pub fn public_view(files: &[ViewFile<'_>]) -> Vec<ast::File> {
    let mut w = Walk {
        tokens: files
            .iter()
            .map(|f| rain_syntax::lexer::lex(f.id, f.text).tokens)
            .collect(),
        names: IMPLICIT.iter().map(|s| s.to_string()).collect(),
        units: Vec::new(),
    };
    let top = Ctx {
        generic: false,
        module: false,
    };
    for (i, f) in files.iter().enumerate() {
        w.items(i, &f.tree.items, top);
    }
    // Keep private declarations whose names are reached, and what they
    // reach in turn, until nothing more is.
    let mut kept: BTreeSet<(usize, u32)> = BTreeSet::new();
    loop {
        let mut more = false;
        let mut i = 0;
        while i < w.units.len() {
            let u = &w.units[i];
            let key = (u.file, u.item.span.start);
            if !kept.contains(&key) && (u.always || w.names.contains(&u.name)) {
                kept.insert(key);
                let (file, item, ctx) = (u.file, u.item, u.ctx);
                w.kept(file, item, ctx);
                more = true;
            }
            i += 1;
        }
        if !more {
            break;
        }
    }
    let dropped: BTreeSet<(FileId, u32)> = w
        .units
        .iter()
        .filter(|u| !kept.contains(&(u.file, u.item.span.start)))
        .map(|u| (u.item.span.file, u.item.span.start))
        .collect();
    files
        .iter()
        .map(|f| {
            let s = crate::strip_file(f.tree);
            ast::File {
                items: filter(&s.items, &dropped),
                comments: Vec::new(),
            }
        })
        .collect()
}

/// `items` without the declarations at `dropped` and `test` blocks.
fn filter(items: &[ast::Expr], dropped: &BTreeSet<(FileId, u32)>) -> Vec<ast::Expr> {
    let mut out = Vec::new();
    for item in items {
        let at = (item.span.file, item.span.start);
        match &item.kind {
            AK::Test { .. } => continue,
            AK::Def(_) | AK::Alias { .. } | AK::PrivateConst(_) if dropped.contains(&at) => {
                continue;
            }
            AK::TypeDecl(t) => {
                if dropped.contains(&at) {
                    continue;
                }
                let mut t = (**t).clone();
                t.body = filter(&t.body, dropped);
                out.push(ast::Expr::new(AK::TypeDecl(Box::new(t)), item.span));
            }
            AK::Enum(e) => {
                if dropped.contains(&at) {
                    continue;
                }
                let mut e = (**e).clone();
                e.body = filter(&e.body, dropped);
                out.push(ast::Expr::new(AK::Enum(Box::new(e)), item.span));
            }
            _ => out.push(item.clone()),
        }
    }
    out
}

impl<'a> Walk<'a> {
    /// Adds the names written in `span` of file `file`.
    fn reach(&mut self, file: usize, span: Span) {
        let toks = &self.tokens[file];
        let first = toks.partition_point(|t| t.span.start < span.start);
        let mut names = Vec::new();
        for t in toks[first..].iter().take_while(|t| t.span.start < span.end) {
            token_names(t, &mut names);
        }
        self.names.extend(names);
    }

    fn reach_annotations(&mut self, file: usize, annotations: &[ast::Annotation]) {
        for a in annotations {
            self.reach(file, a.span);
        }
    }

    /// A private declaration, kept: what it names counts too.
    fn kept(&mut self, file: usize, item: &'a ast::Expr, ctx: Ctx) {
        match &item.kind {
            AK::TypeDecl(t) => {
                self.reach_annotations(file, &t.annotations);
                self.type_body(file, item, &t.body, t.keyword, !t.params.is_empty(), ctx);
            }
            AK::Enum(e) => {
                self.reach_annotations(file, &e.annotations);
                self.type_body(file, item, &e.body, ast::TypeKeyword::Struct, false, ctx);
            }
            AK::Def(d) => {
                self.reach_annotations(file, &d.annotations);
                self.reach(file, item.span);
            }
            _ => self.reach(file, item.span),
        }
    }

    /// A type's header (up to its first member) and members.
    fn type_body(
        &mut self,
        file: usize,
        item: &'a ast::Expr,
        body: &'a [ast::Expr],
        keyword: ast::TypeKeyword,
        generic: bool,
        ctx: Ctx,
    ) {
        let head_end = body.first().map_or(item.span.end, |m| m.span.start);
        self.reach(
            file,
            Span {
                end: head_end,
                ..item.span
            },
        );
        let inner = Ctx {
            generic: ctx.generic || generic,
            module: keyword == ast::TypeKeyword::Module,
        };
        self.items(file, body, inner);
    }

    fn items(&mut self, file: usize, items: &'a [ast::Expr], ctx: Ctx) {
        for item in items {
            self.item(file, item, ctx);
        }
    }

    fn unit(&mut self, name: &str, file: usize, item: &'a ast::Expr, ctx: Ctx, always: bool) {
        self.units.push(Unit {
            name: name.to_string(),
            item,
            file,
            always,
            ctx,
        });
    }

    fn item(&mut self, file: usize, item: &'a ast::Expr, ctx: Ctx) {
        match &item.kind {
            AK::Def(d) => {
                // A module's instance method becomes a method of each type
                // including it, in any drop.
                let included = ctx.module && !d.class_method;
                if d.private {
                    self.unit(&d.name.text, file, item, ctx, included);
                    return;
                }
                self.reach_annotations(file, &d.annotations);
                let compiled_elsewhere = ctx.generic
                    || included
                    || !d.forall.is_empty()
                    || d.block_param.is_some()
                    || crate::strip::body_yields(&d.body);
                // Otherwise only the signature: the body is compiled in this
                // drop, and other drops check against the written types (a
                // one-line body kept in the tree is hashed, but what it
                // calls isn't reached through it).
                let signature_end = match d.body.first() {
                    Some(b) if !compiled_elsewhere => b.span.start,
                    _ => item.span.end,
                };
                self.reach(
                    file,
                    Span {
                        end: signature_end,
                        ..item.span
                    },
                );
            }
            AK::TypeDecl(t) => {
                if t.private {
                    self.unit(&t.name.text, file, item, ctx, false);
                    return;
                }
                self.reach_annotations(file, &t.annotations);
                self.type_body(file, item, &t.body, t.keyword, !t.params.is_empty(), ctx);
            }
            AK::Enum(e) => {
                if e.private {
                    self.unit(&e.name.text, file, item, ctx, false);
                    return;
                }
                self.reach_annotations(file, &e.annotations);
                self.type_body(file, item, &e.body, ast::TypeKeyword::Struct, false, ctx);
            }
            AK::Alias { name, private, .. } => {
                if *private {
                    self.unit(&name.text, file, item, ctx, false);
                } else {
                    self.reach(file, item.span);
                }
            }
            AK::PrivateConst(inner) => {
                if let AK::Assign { target, .. } = &inner.kind
                    && let AK::Path(p) = &target.kind
                {
                    self.unit(&p.names[0].text, file, item, ctx, false);
                }
            }
            AK::FieldDecl(f) => {
                self.reach_annotations(file, &f.annotations);
                self.reach(file, item.span);
            }
            // Never compiled by another drop.
            AK::Test { .. } => {}
            // Code outside definitions (a program's entry file): only its
            // own drop runs it.
            _ if !item.is_declaration()
                && !matches!(
                    item.kind,
                    AK::Include(_)
                        | AK::Delegate { .. }
                        | AK::EnumMember(_)
                        | AK::PrivateNew { .. }
                ) => {}
            _ => self.reach(file, item.span),
        }
    }
}

/// The names a token can stand for in a call or a type.
fn token_names(t: &Token, out: &mut Vec<String>) {
    match &t.tok {
        Tok::Ident(s) | Tok::Label(s) => {
            out.push(s.clone());
            // `x.name = v` calls `name=`.
            out.push(format!("{s}="));
        }
        Tok::Const(s) => out.push(s.clone()),
        Tok::Op(o) => {
            out.push(o.to_string());
            match *o {
                "[" => out.extend(["[]", "[]?", "[]="].map(String::from)),
                "!=" => out.push("==".into()),
                // `a += b` calls `+`.
                o if o.len() > 1 && o.ends_with('=') && !matches!(o, "==" | "<=" | ">=") => {
                    out.push(o[..o.len() - 1].to_string())
                }
                _ => {}
            }
        }
        Tok::Str(parts) | Tok::Heredoc { parts, .. } => {
            for p in parts {
                if let LexPart::Interp(toks) = p {
                    out.push("to_s".into());
                    for t in toks {
                        token_names(t, out);
                    }
                }
            }
        }
        _ => {}
    }
}

/// The private declarations of `files` the view leaves out, by name
/// (each as often as it's declared): for tests and `RAIN_TIMINGS`.
pub fn left_out(files: &[ViewFile<'_>]) -> Vec<String> {
    fn walk(items: &[ast::Expr], out: &mut Vec<String>) {
        for i in items {
            match &i.kind {
                AK::Def(d) if d.private => out.push(d.name.text.clone()),
                AK::TypeDecl(t) if t.private => out.push(t.name.text.clone()),
                AK::Enum(e) if e.private => out.push(e.name.text.clone()),
                AK::Alias { name, private, .. } if *private => out.push(name.text.clone()),
                AK::PrivateConst(inner) => {
                    if let AK::Assign { target, .. } = &inner.kind
                        && let AK::Path(p) = &target.kind
                    {
                        out.push(p.names[0].text.clone());
                    }
                }
                _ => {}
            }
            match &i.kind {
                AK::TypeDecl(t) => walk(&t.body, out),
                AK::Enum(e) => walk(&e.body, out),
                _ => {}
            }
        }
    }
    let mut all = Vec::new();
    for f in files {
        walk(&f.tree.items, &mut all);
    }
    let mut seen = Vec::new();
    for v in public_view(files) {
        walk(&v.items, &mut seen);
    }
    for n in seen {
        if let Some(i) = all.iter().position(|x| *x == n) {
            all.remove(i);
        }
    }
    all.sort();
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(src: &str) -> Vec<String> {
        let p = rain_syntax::parse(FileId(0), src);
        assert!(p.errors.is_empty(), "{:?}", p.errors);
        left_out(&[ViewFile {
            tree: &p.file,
            id: FileId(0),
            text: src,
        }])
    }

    #[test]
    fn helpers_only_the_drop_calls_are_left_out() {
        let src = r#"class Conn
  @open : Bool = false

  def commit! : Nil
    finish!(true)
  end

  private(drop) def finish!(ok : Bool) : Nil
    @open = ok
  end

  private def reset! : Nil
    @open = false
  end
end

private def scale(n : Int64) : Int64 = n * 2

private LIMIT = 3

private alias Count = Int64

private struct Unused
  getter n : Count
end

def twice(n : Int64) : Int64
  scale(n) + LIMIT
end

test "scales" do
  assert_eq(scale(2), 4)
end
"#;
        assert_eq!(
            left(src),
            ["Count", "LIMIT", "Unused", "finish!", "reset!", "scale"]
        );
    }

    #[test]
    fn what_other_drops_compile_keeps_what_it_names() {
        let src = r#"struct Meter
  getter count : Int64 = 0
  @state : State = State.new(0)

  # Inlined into callers in other drops.
  def each_tick!(n : Int64, & : Int64 -> Nil) : Nil
    yield shown(n)
  end

  # Monomorphized in other drops.
  def total(xs : Array(T)) : Int64 forall T
    xs.size + base
  end

  # A default is copied into each call.
  def step(by : Int64 = default_step) : Int64
    by
  end

  # A one-line body is compiled here: what it calls isn't reached.
  def doubled(n : Int64) : Int64 = twice(n)

  private def twice(n : Int64) : Int64 = n * 2

  private(drop) def shown(n : Int64) : Int64 = n

  private def base : Int64 = 1

  private def default_step : Int64 = 1

  private def unrelated : Int64 = 2
end

# A field's type is part of the layout, and so are its fields' types.
private struct State
  @inner : Inner
end

private struct Inner
  @n : Int64 = 0
end

module Greets
  def greet : String = "hi #{name_of}"

  # Included into other drops' types: always kept.
  private def name_of : String = "x"
end

struct Box(T)
  @v : T

  def get : T = pick

  private def pick : T = @v
end
"#;
        assert_eq!(left(src), ["twice", "unrelated"]);
    }
}
