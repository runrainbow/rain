//! The definition index (docs/index.md):
//! a SQLite database beside the source, rebuilt from it,
//! holding every top-level and type-level definition of a drop with its
//! hashes and the definitions it names, and `rain test`'s results cached by
//! hash.
//!
//! Source stays in `.rn` files; the index only ever holds what can be
//! worked out from them again. `rain check` updates it after each check
//! whose program could be lowered, from what that check already has: the
//! declarations, each body's text, and what each body names after name
//! resolution, which the check cache keeps for the bodies it leaves out
//! (`refs` in its records). Deleting it and checking again gives the same
//! rows.
//!
//! Each definition has five hashes:
//!
//! - `text_hash`: its text from `def` to `end`, the hash `rain check`'s
//!   cache keys the body by;
//! - `body_hash`: its body without its name, position or comments (lines
//!   trimmed), so a renamed, moved or re-commented definition keeps it;
//! - `signature_hash`: its header without its name or comments
//!   (whitespace collapsed);
//!   a type's own declarations (fields, `include`s), without its methods;
//! - `contract_hash`: its contract clauses (SPEC §3, "Contracts": a
//!   method's `expects` and `ensures`, a type's `invariant`s), empty
//!   without any; the other hashes leave the clauses out, so a change to
//!   them alone shows here only;
//! - `definition_hash`: its kind, signature and body with the
//!   definition hashes of everything it names, so a change shows up in
//!   everything that depends on it. Definitions that name each other
//!   (recursion) are hashed together as one group. Names in other drops
//!   count with that drop's source hash.

use crate::check_cache;
use crate::drop::{Drop, Project};
use rain_diagnostics::{FileId, Span};
use rain_hir::{FuncBody, FuncId, Owner, Program, Ty, TypeKind};
use rain_syntax::ast::{self, ExprKind as AK};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The schema's version (the `meta` table's `schema`). A database of
/// another version is emptied and filled again: it only holds what the
/// source gives back.
/// 3: test results moved to the content store (`crate::store`).
/// 4: body, signature and contract hashes leave comments out.
pub const SCHEMA: u32 = 4;

/// The JSON listing's version (`rain query definitions --format=json`).
/// 2: body, signature, contract and definition hashes leave comments out,
/// so they can't be compared with version 1's.
pub const LISTING_VERSION: u32 = 2;

/// Something a definition names: a function (by key), a type or a
/// constant, in its drop.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dep {
    /// The drop it's in.
    pub drop: String,
    /// `function`, `type` or `constant`.
    pub kind: String,
    /// Its name in the drop: a function's key without the drop
    /// (`Cart#total/0`), a type's or constant's full name.
    pub name: String,
}

/// One definition's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Def {
    /// Stable identity: `drop|Cart#total/0`, `drop|Cart`, `drop|MAX`,
    /// `drop|test "adds"`; `~2` and on for a second definition with the
    /// same key.
    pub key: String,
    /// As people write it: `Cart#total`, `Cart.new`, `tax_for`, `Cart`.
    pub name: String,
    /// `def`, `method`, `class_method`, `struct`, `class`, `module`,
    /// `enum`, `lib`, `c_struct`, `constant`, `test`, `property`, `fuzz`.
    pub kind: String,
    /// Its drop.
    pub drop: String,
    /// Its file, relative to the drop's folder.
    pub file: String,
    /// 1-based start line and column, end line and column.
    pub span: (u32, u32, u32, u32),
    /// Byte offsets in the file.
    pub bytes: (u32, u32),
    /// Its doc comment's first and last line (1-based), if it has one.
    pub doc: Option<(u32, u32)>,
    pub text_hash: String,
    pub body_hash: String,
    pub signature_hash: String,
    /// Its contract clauses' hash; empty without any.
    pub contract_hash: String,
    pub definition_hash: String,
    /// What it names, sorted.
    pub deps: Vec<Dep>,
    /// What it names as the check cache's records keep it (`f:KEY`,
    /// `t:drop|Type`, `c:drop|NAME`), for a row just worked out; `deps`
    /// is made from it only for the rows written.
    pub refs: Option<check_cache::Refs>,
}

/// A drop's index as worked out from a check.
pub struct Index {
    pub drop: String,
    /// Each file: its path in the drop and its text's hash.
    pub files: Vec<(String, String)>,
    /// Sorted by file and position.
    pub defs: Vec<Def>,
}

/// A short hex hash (as the check cache's), of `parts` joined by NULs.
pub(crate) fn hash(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            h.update([0u8]);
        }
        h.update(p.as_bytes());
    }
    hex(&h.finalize()[..10])
}

/// Lowercase hex digits of `bytes`.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 15) as usize] as char);
    }
    out
}

/// The hash of `text`'s lines trimmed of leading and trailing space, blank
/// ones left out, after `tag`: what a body hash covers, so indenting or
/// moving a definition keeps it.
pub(crate) fn trimmed_hash(tag: &str, text: &str) -> String {
    let mut h = Sha256::new();
    h.update(tag.as_bytes());
    h.update([0u8]);
    for l in text.lines() {
        let l = l.trim();
        if !l.is_empty() {
            h.update(l.as_bytes());
            h.update(b"\n");
        }
    }
    hex(&h.finalize()[..10])
}

/// `text` without its comments: whole comment lines and trailing ones, as
/// the lexer finds them, so a `#` in a string, an interpolation, a heredoc,
/// a char or a regex literal stays. The body, signature and contract hashes
/// read code this way: a comment, a doc comment or a doc example
/// is no change to the code. `text` is a definition's text or a piece of
/// one that starts and ends between tokens.
pub(crate) fn without_comments(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('#') {
        return std::borrow::Cow::Borrowed(text);
    }
    let lexed = rain_syntax::lexer::lex(FileId(0), text);
    if lexed.comments.is_empty() {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0usize;
    for c in &lexed.comments {
        let (a, b) = (c.span.start as usize, c.span.end as usize);
        if a < at || b > text.len() {
            continue;
        }
        out.push_str(&text[at..a]);
        at = b;
    }
    out.push_str(&text[at..]);
    std::borrow::Cow::Owned(out)
}

/// The comments in `text`, each trimmed, in order: what
/// [`without_comments`] leaves out.
pub(crate) fn comments_of(text: &str) -> Vec<&str> {
    if !text.contains('#') {
        return Vec::new();
    }
    rain_syntax::lexer::lex(FileId(0), text)
        .comments
        .iter()
        .filter_map(|c| text.get(c.span.start as usize..c.span.end as usize))
        .map(str::trim)
        .collect()
}

/// What function `id`'s code names after name resolution, as the check
/// cache's records keep it: `f:KEY` for functions, `t:drop|Type` and
/// `c:drop|NAME`, sorted. Its body, its parameters' defaults and its
/// signature's types count, and its owner type. A generated constructor,
/// getter or setter counts as its type; a default's thunk (`<field default
/// P.list>`) as what it names.
pub fn func_refs(prog: &Program, keys: &[String], id: FuncId) -> Vec<String> {
    let mut out = BTreeSet::new();
    let mut seen = BTreeSet::from([id]);
    collect_func(prog, keys, id, &mut out, &mut seen);
    out.into_iter().collect()
}

fn collect_func(
    prog: &Program,
    keys: &[String],
    id: FuncId,
    out: &mut BTreeSet<String>,
    seen: &mut BTreeSet<FuncId>,
) {
    let f = prog.func(id);
    let mut refs = Vec::new();
    if let FuncBody::Code(b) = &f.body {
        refs.push(rain_hir::refs_of(prog, b));
    }
    for p in &f.params {
        if let Some(d) = &p.default {
            refs.push(rain_hir::refs_of(prog, d));
        }
    }
    let mut sig: Vec<Ty> = f.params.iter().map(|p| p.ty).collect();
    sig.push(f.ret);
    if let Some(b) = &f.block {
        sig.extend(b.params.iter().copied());
        sig.push(b.ret);
    }
    refs.push(rain_hir::refs_of(prog, &sig));
    if let Owner::Instance(t) | Owner::Class(t) = f.owner {
        add_type(prog, t, out);
    }
    for r in refs {
        for g in r.funcs {
            if g == id {
                continue;
            }
            let gf = prog.func(g);
            match gf.body {
                FuncBody::Constructor(_) | FuncBody::Getter(_) | FuncBody::Setter(_) => {
                    if let Owner::Instance(t) | Owner::Class(t) = gf.owner {
                        add_type(prog, t, out);
                    }
                }
                FuncBody::Code(_) if gf.name.starts_with('<') => {
                    if seen.insert(g) {
                        collect_func(prog, keys, g, out, seen);
                    }
                }
                _ => {
                    if let Some(k) = keys.get(g.0 as usize) {
                        out.insert(format!("f:{k}"));
                    }
                }
            }
        }
        for t in r.types {
            add_type(prog, t, out);
        }
        for c in r.consts {
            let k = &prog.consts[c.0 as usize];
            if !k.hidden
                && let Some(d) = prog.drops.get(k.drop)
            {
                out.insert(format!("c:{d}|{}", k.name));
            }
        }
    }
}

/// Type `t` as a reference: an enum's variant counts as its enum.
fn add_type(prog: &Program, t: rain_hir::TypeId, out: &mut BTreeSet<String>) {
    let mut td = prog.ty(t);
    if let Some((e, _)) = td.variant_of {
        td = prog.ty(e);
    }
    if let Some(d) = prog.drops.get(td.drop) {
        out.insert(format!("t:{d}|{}", td.name));
    }
}

/// A `f:`/`t:`/`c:` reference as a [`Dep`].
fn dep_of(r: &str) -> Option<Dep> {
    let (kind, rest) = r.split_once(':')?;
    let (drop, name) = rest.split_once('|')?;
    let kind = match kind {
        "f" => "function",
        "t" => "type",
        "c" => "constant",
        _ => return None,
    };
    Some(Dep {
        drop: drop.to_string(),
        kind: kind.to_string(),
        name: name.to_string(),
    })
}

/// A file's path in its drop: relative to the drop's folder, or its name
/// for a file on its own.
pub(crate) fn rel(path: &Path, root: Option<&Path>) -> String {
    match root {
        Some(_) => crate::iface::rel_path(path, root),
        None => path.file_name().map_or_else(
            || crate::display(path),
            |n| n.to_string_lossy().into_owned(),
        ),
    }
}

/// Runs of whitespace as one space.
pub(crate) fn collapsed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A definition's text split into its header (the first line, continued
/// while parentheses are open; for a one-line `def f(x) = x`, up to the
/// `=`) and the rest.
pub(crate) fn split_header(text: &str) -> (&str, &str) {
    let h = check_cache::head_of(text, 0);
    match h.eq {
        Some(eq) => (&text[..eq], &text[eq + 1..]),
        None => text.split_at(h.end),
    }
}

/// `header` with the definition's own name (the first time it follows
/// `def `, `def self.` or a type keyword) left out.
pub(crate) fn without_name(header: &str, name: &str) -> String {
    let short = name.rsplit("::").next().unwrap_or(name);
    for lead in [
        "def self.",
        "def ",
        "struct ",
        "class ",
        "module ",
        "enum ",
        "lib ",
    ] {
        if let Some(at) = header.find(lead) {
            let from = at + lead.len();
            for n in [name, short] {
                if header[from..].starts_with(n) {
                    return format!("{}{}", &header[..from], &header[from + n.len()..]);
                }
            }
        }
    }
    header.to_string()
}

/// A test's header without its name (the string literal).
fn without_test_name(header: &str) -> String {
    match (header.find('"'), header.rfind('"')) {
        (Some(a), Some(b)) if b > a => format!("{}{}", &header[..a], &header[b + 1..]),
        _ => header.to_string(),
    }
}

/// From the syntax trees: each type's and constant's declaration, by where
/// its name starts: the whole declaration, and its own text (a type's
/// without the definitions inside it; a constant's value).
struct Decl {
    full: Span,
    own: String,
    /// Its contract clauses as text (empty without any), and where each
    /// is.
    contract: String,
    clauses: Vec<Span>,
}

/// A contract clause as its hash reads it: kind, `dev`, condition and
/// message, whitespace collapsed.
fn clause_text(e: &ast::Expr, text: &str) -> Option<String> {
    let AK::Contract(c) = &e.kind else {
        return None;
    };
    let msg = c
        .message
        .as_ref()
        .and_then(|m| text.get(m.span.start as usize..m.span.end as usize))
        .unwrap_or("");
    Some(collapsed(&format!(
        "{}{} {} {msg}",
        if c.dev { "dev " } else { "" },
        c.kind.text(),
        without_comments(&c.text)
    )))
}

/// The hash of a definition's contract text; empty for none.
fn contract_hash(contract: &str) -> String {
    if contract.is_empty() {
        String::new()
    } else {
        hash(&["contract", contract])
    }
}

fn clauses_of(items: &[ast::Expr], text: &str) -> (String, Vec<Span>) {
    let mut out = Vec::new();
    let mut spans = Vec::new();
    for e in items {
        if let Some(t) = clause_text(e, text) {
            out.push(t);
            spans.push(e.span);
        }
    }
    (out.join("\n"), spans)
}

fn ast_decls(file: &ast::File, text: &str) -> BTreeMap<u32, Decl> {
    let mut out = BTreeMap::new();
    walk_items(&file.items, text, &mut out);
    out
}

/// The text of `span`, less the spans in `holes` (sorted, inside it).
fn text_without(text: &str, span: Span, holes: &[Span]) -> String {
    let mut out = String::new();
    let mut at = span.start as usize;
    for h in holes {
        let (a, b) = (h.start as usize, h.end as usize);
        if a >= at && b <= span.end as usize {
            out.push_str(text.get(at..a).unwrap_or(""));
            at = b;
        }
    }
    out.push_str(text.get(at..span.end as usize).unwrap_or(""));
    out
}

/// Whether `e` is a definition of its own (its text isn't part of the
/// type around it).
fn is_definition(e: &ast::Expr) -> bool {
    match &e.kind {
        AK::Def(_)
        | AK::TypeDecl(_)
        | AK::Enum(_)
        | AK::Lib { .. }
        | AK::Test { .. }
        | AK::PrivateConst(_) => true,
        AK::Assign { target, .. } => matches!(target.kind, AK::Path(_)),
        _ => false,
    }
}

fn walk_items(items: &[ast::Expr], text: &str, out: &mut BTreeMap<u32, Decl>) {
    for e in items {
        match &e.kind {
            AK::TypeDecl(t) => {
                // A type's own text leaves out its invariants: their hash
                // is its contract's.
                let holes: Vec<Span> = t
                    .body
                    .iter()
                    .filter(|m| is_definition(m) || matches!(m.kind, AK::Contract(_)))
                    .map(|m| m.span)
                    .collect();
                let (contract, clauses) = clauses_of(&t.body, text);
                out.insert(
                    t.name.span.start,
                    Decl {
                        full: e.span,
                        own: text_without(text, e.span, &holes),
                        contract,
                        clauses,
                    },
                );
                walk_items(&t.body, text, out);
            }
            AK::Enum(en) => {
                let holes: Vec<Span> = en
                    .body
                    .iter()
                    .filter(|m| is_definition(m))
                    .map(|m| m.span)
                    .collect();
                out.insert(
                    en.name.span.start,
                    Decl {
                        full: e.span,
                        own: text_without(text, e.span, &holes),
                        contract: String::new(),
                        clauses: Vec::new(),
                    },
                );
                walk_items(&en.body, text, out);
            }
            AK::Lib { name, items, .. } => {
                out.insert(
                    name.span.start,
                    Decl {
                        full: e.span,
                        own: text_without(text, e.span, &[]),
                        contract: String::new(),
                        clauses: Vec::new(),
                    },
                );
                walk_items(items, text, out);
            }
            AK::Assign { target, value } => {
                if let AK::Path(p) = &target.kind
                    && let Some(n) = p.names.first()
                {
                    out.insert(
                        n.span.start,
                        Decl {
                            full: e.span,
                            own: text_without(text, value.span, &[]),
                            contract: String::new(),
                            clauses: Vec::new(),
                        },
                    );
                }
            }
            // A method's clauses, by its name's place (a function's span).
            AK::Def(d) if !d.contracts.is_empty() => {
                let (contract, clauses) = clauses_of(&d.contracts, text);
                out.insert(
                    d.name.span.start,
                    Decl {
                        full: e.span,
                        own: String::new(),
                        contract,
                        clauses,
                    },
                );
            }
            AK::PrivateConst(inner) => {
                if let AK::Assign { target, value } = &inner.kind
                    && let AK::Path(p) = &target.kind
                    && let Some(n) = p.names.first()
                {
                    out.insert(
                        n.span.start,
                        Decl {
                            full: e.span,
                            own: text_without(text, value.span, &[]),
                            contract: String::new(),
                            clauses: Vec::new(),
                        },
                    );
                }
            }
            _ => {}
        }
    }
}

/// What each drop's names count as in definition hashes: its source hash.
struct Versions<'a> {
    project: &'a Project,
    known: BTreeMap<String, String>,
}

impl Versions<'_> {
    fn of(&mut self, drop: &str) -> String {
        if let Some(v) = self.known.get(drop) {
            return v.clone();
        }
        let p = self.project;
        let found: Option<&Drop> = p.drops.iter().chain(p.core.iter()).find(|d| d.name == drop);
        let v = match found {
            Some(d) if d.from_interface => d
                .interface
                .as_ref()
                .map_or_else(String::new, |i| i.header().source_hash.clone()),
            Some(d) => crate::iface::source_hash(&p.map, d),
            // The core library the checker loaded itself (no interface
            // files): the compiler's.
            None => format!("compiler {}", env!("CARGO_PKG_VERSION")),
        };
        self.known.insert(drop.to_string(), v.clone());
        v
    }
}

/// The index of `project`'s drop (its first) from a check of it:
/// `program` is the checked program, and `saved_refs(key, text_hash)` what
/// the check cache's record of a function says it names (for a body the
/// check left out).
pub fn build(
    project: &Project,
    program: &Program,
    saved_refs: &dyn Fn(&str, &str) -> Option<check_cache::Refs>,
) -> Option<Index> {
    let main = project.drops.first()?;
    let mut defs = collect(project, program, main, saved_refs, true)?;
    let mut versions = Versions {
        project,
        known: BTreeMap::new(),
    };
    definition_hashes(&mut defs, &mut versions);
    // Files: their text's hash (the file's bytes as read, so a reader can
    // work it out again: docs/index.md, "The listing").
    let map = &project.map;
    let root = main.root.as_deref();
    let mut out_files: Vec<(String, String)> = main
        .files
        .iter()
        .map(|f| (rel(&f.path, root), hash(&[&map.file(f.id).text])))
        .collect();
    out_files.sort();
    out_files.dedup_by(|a, b| a.0 == b.0);
    Some(Index {
        drop: main.name.clone(),
        files: out_files,
        defs,
    })
}

/// The rows of `main`'s definitions (before their definition hashes),
/// sorted by file and position, with what each names (from the check
/// cache's records, `saved_refs`, where it has them). With `full`, the
/// drop being checked; without, a dependency drop as `rain ripple` keeps
/// it (docs/index.md, "Dependency drops"): no tests or doc comments, and
/// for a function an interface file left the body out of and the records
/// don't cover, nothing it names.
fn collect(
    project: &Project,
    program: &Program,
    main: &Drop,
    saved_refs: &dyn Fn(&str, &str) -> Option<check_cache::Refs>,
    full: bool,
) -> Option<Vec<Def>> {
    let d = program.drops.iter().position(|n| *n == main.name)?;
    let map = &project.map;
    let root = main.root.as_deref();
    let keys = program.func_keys();
    let files: BTreeMap<FileId, &crate::drop::DropFile> =
        main.files.iter().map(|f| (f.id, f)).collect();
    // The syntax trees' declarations, and comments, by file.
    let mut decls: BTreeMap<FileId, BTreeMap<u32, Decl>> = BTreeMap::new();
    let mut comments: BTreeMap<FileId, crate::doc_comments::Comments> = BTreeMap::new();
    for f in &main.files {
        let text = &map.file(f.id).text;
        decls.insert(f.id, ast_decls(&f.ast, text));
        if full {
            comments.insert(f.id, crate::doc_comments::Comments::new(text, &f.ast));
        }
    }
    let position = |span: Span| -> (u32, u32, u32, u32) {
        let f = map.file(span.file);
        let a = f.line_col(span.start);
        let b = f.line_col(span.end);
        (a.line, a.col, b.line, b.col)
    };
    let doc_of = |span: Span| -> Option<(u32, u32)> {
        let c = comments.get(&span.file)?;
        let r = c.above_lines(c.line_of(span.start));
        (!r.is_empty()).then(|| (r.start as u32 + 1, r.end as u32))
    };
    // Rows before their definition hashes, with their references.
    struct Pending {
        def: Def,
        refs: check_cache::Refs,
    }
    let mut rows: Vec<Pending> = Vec::new();
    let add = |rows: &mut Vec<Pending>,
               key: String,
               name: String,
               kind: &str,
               full: Span,
               texts: (String, String, String, String),
               refs: check_cache::Refs| {
        let Some(file) = files.get(&full.file) else {
            return;
        };
        rows.push(Pending {
            def: Def {
                key,
                name,
                kind: kind.to_string(),
                drop: main.name.clone(),
                file: rel(&file.path, root),
                span: position(full),
                bytes: (full.start, full.end),
                doc: doc_of(full),
                text_hash: texts.0,
                body_hash: texts.1,
                signature_hash: texts.2,
                contract_hash: texts.3,
                definition_hash: String::new(),
                deps: Vec::new(),
                refs: None,
            },
            refs,
        });
    };
    // Types.
    for t in &program.types {
        if t.drop != d || t.variant_of.is_some() || !files.contains_key(&t.span.file) {
            continue;
        }
        let Some(decl) = decls.get(&t.span.file).and_then(|m| m.get(&t.span.start)) else {
            continue;
        };
        let kind = match t.kind {
            TypeKind::Struct if t.c_struct => "c_struct",
            TypeKind::Struct if t.class => "class",
            TypeKind::Struct => "struct",
            TypeKind::Module => "module",
            TypeKind::Enum => "enum",
            TypeKind::Lib => "lib",
            TypeKind::Primitive(_) | TypeKind::Unsupported => continue,
        };
        // Without comments: its members' doc comments and examples sit in
        // its own text, between the members.
        let own_hash = trimmed_hash("type", &without_name(&without_comments(&decl.own), &t.name));
        if !full {
            // A dependency's type names only its parent and what it
            // includes: `rain ripple` follows a changed method to the same
            // method of those (calls through them can land in it), and
            // its fields' types would take it to every method of that
            // name in them (a `Json::Any` holding `String`, `Array` and
            // `Hash` to their `#[]`).
            let mut tys: Vec<Ty> = t.includes.clone();
            tys.extend(t.parent.map(Ty::Named));
            let mut refs = BTreeSet::new();
            for x in rain_hir::refs_of(program, &tys).types {
                add_type(program, x, &mut refs);
            }
            refs.remove(&format!("t:{}|{}", main.name, t.name));
            add(
                &mut rows,
                format!("{}|{}", main.name, t.name),
                t.name.clone(),
                kind,
                decl.full,
                (
                    hash(&[&decl.own]),
                    own_hash.clone(),
                    own_hash,
                    contract_hash(&decl.contract),
                ),
                check_cache::refs_from(refs.into_iter().collect()),
            );
            continue;
        }
        // What its declarations name: fields' types, its parent, what it
        // includes, its variants' fields.
        let mut tys: Vec<Ty> = t.fields.iter().map(|f| f.ty).collect();
        tys.extend(t.includes.iter().copied());
        if let Some(p) = t.parent {
            tys.push(Ty::Named(p));
        }
        for v in &t.variants {
            tys.extend(program.ty(*v).fields.iter().map(|f| f.ty));
        }
        let r = rain_hir::refs_of(program, &tys);
        let mut refs = BTreeSet::new();
        for x in r.types {
            add_type(program, x, &mut refs);
        }
        refs.remove(&format!("t:{}|{}", main.name, t.name));
        for f in &t.fields {
            if let Some(e) = &f.default {
                let r = rain_hir::refs_of(program, e);
                for x in r.types {
                    add_type(program, x, &mut refs);
                }
                for g in r.funcs {
                    refs.insert(format!("f:{}", keys[g.0 as usize]));
                }
            }
        }
        add(
            &mut rows,
            format!("{}|{}", main.name, t.name),
            t.name.clone(),
            kind,
            decl.full,
            (
                hash(&[&decl.own]),
                own_hash.clone(),
                own_hash,
                contract_hash(&decl.contract),
            ),
            check_cache::refs_from(refs.into_iter().collect()),
        );
    }
    // Functions and tests.
    let tests: BTreeMap<FuncId, &rain_hir::TestDef> =
        program.tests.iter().map(|t| (t.func, t)).collect();
    for (i, f) in program.funcs.iter().enumerate() {
        let id = FuncId(i as u32);
        if f.drop != d || program.main == Some(id) || (!full && tests.contains_key(&id)) {
            continue;
        }
        let Some(span) = program.def_spans.get(i).copied().flatten() else {
            continue;
        };
        if !files.contains_key(&span.file) {
            continue;
        }
        let text = &map.file(span.file).text;
        let whole = text
            .get(span.start as usize..span.end as usize)
            .unwrap_or("");
        let text_hash = check_cache::text_hash(map, span);
        // Its clauses: hashed on their own, left out of its body.
        let decl = decls.get(&span.file).and_then(|m| m.get(&f.span.start));
        let contract = decl.map_or(String::new(), |d| contract_hash(&d.contract));
        let without = match decl {
            Some(d) if !d.clauses.is_empty() => text_without(text, span, &d.clauses),
            _ => whole.to_string(),
        };
        // Comments don't count in its body or signature; its
        // text hash keeps them.
        let without = without_comments(&without);
        let (head, rest) = split_header(&without);
        let (kind, name, head) = match (tests.get(&id), f.owner) {
            (Some(t), _) => {
                let kind = match t.kind {
                    ast::TestKind::Test => "test",
                    ast::TestKind::Property => "property",
                    ast::TestKind::Fuzz => "fuzz",
                };
                (kind, format!("test {:?}", t.name), without_test_name(head))
            }
            (None, Owner::Free) => ("def", f.name.clone(), without_name(head, &f.name)),
            (None, Owner::Instance(t)) => (
                "method",
                format!("{}#{}", program.ty(t).name, f.name),
                without_name(head, &f.name),
            ),
            (None, Owner::Class(t)) => (
                "class_method",
                format!("{}.{}", program.ty(t).name, f.name),
                without_name(head, &f.name),
            ),
        };
        let body_hash = trimmed_hash("body", rest);
        let sig_hash = hash(&[kind, &collapsed(&head)]);
        // What it names: the check cache's record (this check's, or a
        // dependency's interface file's), else worked out from its body
        // (unless its body was left out of an interface file's tree).
        let refs = saved_refs(&keys[i], &text_hash)
            .or_else(|| {
                main.interface
                    .as_ref()
                    .and_then(|l| l.records.get(&keys[i]))
                    .filter(|r| r.hash == text_hash)
                    .map(|r| r.refs.clone())
            })
            .unwrap_or_else(|| {
                if full || !main.from_interface {
                    check_cache::refs_from(func_refs(program, &keys, id))
                } else {
                    check_cache::refs_from(Vec::new())
                }
            });
        add(
            &mut rows,
            keys[i].clone(),
            name,
            kind,
            span,
            (text_hash, body_hash, sig_hash, contract),
            refs,
        );
    }
    // Constants.
    for c in &program.consts {
        if c.drop != d || c.hidden || !files.contains_key(&c.span.file) {
            continue;
        }
        let Some(decl) = decls.get(&c.span.file).and_then(|m| m.get(&c.span.start)) else {
            continue;
        };
        let text = &map.file(c.span.file).text;
        let full_text = text
            .get(decl.full.start as usize..decl.full.end as usize)
            .unwrap_or("");
        let mut refs = BTreeSet::new();
        if let Some(v) = &c.value {
            let r = rain_hir::refs_of(program, v);
            for x in r.types {
                add_type(program, x, &mut refs);
            }
            for g in r.funcs {
                refs.insert(format!("f:{}", keys[g.0 as usize]));
            }
            for k in r.consts {
                let k = &program.consts[k.0 as usize];
                if !k.hidden {
                    refs.insert(format!("c:{}|{}", program.drops[k.drop], k.name));
                }
            }
        }
        add(
            &mut rows,
            format!("{}|{}", main.name, c.name),
            c.name.clone(),
            "constant",
            decl.full,
            (
                hash(&[full_text]),
                trimmed_hash("body", &without_comments(&decl.own)),
                hash(&["constant", &collapsed(&without_comments(&decl.own))]),
                String::new(),
            ),
            check_cache::refs_from(refs.into_iter().collect()),
        );
    }
    // Sorted by file and position, then key; a key two definitions share
    // gets `~2`, `~3` in that order.
    rows.sort_by(|a, b| {
        (&a.def.file, a.def.bytes.0, &a.def.key).cmp(&(&b.def.file, b.def.bytes.0, &b.def.key))
    });
    let mut count: BTreeMap<String, usize> = BTreeMap::new();
    for r in &mut rows {
        let n = count.entry(r.def.key.clone()).or_default();
        *n += 1;
        if *n > 1 {
            r.def.key = format!("{}~{n}", r.def.key);
        }
    }
    for r in &mut rows {
        // A definition doesn't depend on itself.
        let me = own_ref(&r.def);
        let refs = if r.refs.iter().any(|x| **x == *me) {
            r.refs
                .iter()
                .filter(|x| ***x != *me)
                .cloned()
                .collect::<Vec<_>>()
                .into()
        } else {
            std::rc::Rc::clone(&r.refs)
        };
        r.def.refs = Some(refs);
    }
    let mut defs: Vec<Def> = rows.into_iter().map(|r| r.def).collect();
    if !full {
        for d in &mut defs {
            d.deps = deps_of(d);
            d.refs = None;
        }
    }
    Some(defs)
}

/// How the check cache's records name definition `d` (its key without a
/// `~2`).
fn own_ref(d: &Def) -> String {
    let key = d.key.split('~').next().unwrap_or(&d.key);
    let kind = match d.kind.as_str() {
        "struct" | "class" | "module" | "enum" | "lib" | "c_struct" => 't',
        "constant" => 'c',
        _ => 'f',
    };
    format!("{kind}:{key}")
}

/// `d`'s dependencies from its references, sorted.
fn deps_of(d: &Def) -> Vec<Dep> {
    let mut deps: Vec<Dep> = d
        .refs
        .iter()
        .flat_map(|r| r.iter())
        .filter_map(|x| dep_of(x))
        .collect();
    deps.sort();
    deps.dedup();
    deps
}

/// The hash of everything a row holds but its place (file, span, doc
/// comment): what tells a changed row from one that only moved.
fn content_hash(d: &Def) -> String {
    let mut h = Sha256::new();
    for part in [
        &d.name,
        &d.kind,
        &d.drop,
        &d.text_hash,
        &d.body_hash,
        &d.signature_hash,
        &d.contract_hash,
        &d.definition_hash,
    ] {
        h.update(part.as_bytes());
        h.update([0u8]);
    }
    for x in d.refs.iter().flat_map(|r| r.iter()) {
        h.update(x.as_bytes());
        h.update([0u8]);
    }
    hex(&h.finalize()[..10])
}

/// A row's place: file, span, bytes and doc comment lines.
type Place = (String, (u32, u32, u32, u32), (u32, u32), Option<(u32, u32)>);

fn place_of(d: &Def) -> Place {
    (d.file.clone(), d.span, d.bytes, d.doc)
}

/// Each definition's hash: its kind, signature and body hashes with the
/// definition hashes of what it names in its drop and, for other drops,
/// the name and that drop's source hash. Definitions that name each other
/// are one group (Tarjan's strongly connected components), hashed
/// together.
fn definition_hashes(defs: &mut [Def], versions: &mut Versions) {
    // Each definition as others name it.
    let names: Vec<String> = defs.iter().map(own_ref).collect();
    let local: BTreeMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let refs: Vec<check_cache::Refs> = defs
        .iter()
        .map(|d| d.refs.clone().unwrap_or_else(|| Vec::new().into()))
        .collect();
    // Per definition, per reference: the definition it is, if local.
    let targets: Vec<Vec<Option<usize>>> = refs
        .iter()
        .map(|r| r.iter().map(|x| local.get(&**x).copied()).collect())
        .collect();
    let edges: Vec<Vec<usize>> = targets
        .iter()
        .map(|t| t.iter().flatten().copied().collect())
        .collect();
    let own: Vec<String> = defs
        .iter()
        .map(|d| {
            if d.contract_hash.is_empty() {
                hash(&[&d.kind, &d.signature_hash, &d.body_hash])
            } else {
                hash(&[&d.kind, &d.signature_hash, &d.body_hash, &d.contract_hash])
            }
        })
        .collect();
    // Names in other drops, each once: the name and its drop's version.
    let mut outside: BTreeMap<&str, String> = BTreeMap::new();
    for (d, (r, t)) in defs.iter().zip(refs.iter().zip(&targets)) {
        for (x, at) in r.iter().zip(t) {
            let drop = x.get(2..).and_then(|x| x.split('|').next()).unwrap_or("");
            if at.is_none() && drop != d.drop && !outside.contains_key(&**x) {
                outside.insert(x, hash(&[x, &versions.of(drop)]));
            }
        }
    }
    let mut done: Vec<String> = vec![String::new(); defs.len()];
    for group in components(&edges) {
        // Each member: its own hash and, sorted, what it names (one of the
        // group by its own hash, another definition by its definition
        // hash, a name elsewhere in the drop by its name, another drop's
        // by name and version), hashed.
        let mut entries: Vec<String> = Vec::with_capacity(group.len());
        for &m in &group {
            let mut parts: Vec<(u8, &str)> = Vec::with_capacity(refs[m].len());
            for (x, at) in refs[m].iter().zip(&targets[m]) {
                parts.push(match at {
                    Some(j) if group.binary_search(j).is_ok() => (0, own[*j].as_str()),
                    Some(j) => (1, done[*j].as_str()),
                    None => match outside.get(&**x) {
                        Some(v) => (3, v.as_str()),
                        None => (2, &**x),
                    },
                });
            }
            parts.sort_unstable();
            let mut h = Sha256::new();
            h.update(own[m].as_bytes());
            for (tag, a) in &parts {
                h.update([*tag]);
                h.update(a.as_bytes());
                h.update([0u8]);
            }
            entries.push(hex(&h.finalize()[..10]));
        }
        entries.sort_unstable();
        let parts: Vec<&str> = std::iter::once("group")
            .chain(entries.iter().map(String::as_str))
            .collect();
        let group_hash = hash(&parts);
        for &m in &group {
            done[m] = hash(&["definition", &group_hash, &own[m]]);
        }
    }
    for (d, h) in defs.iter_mut().zip(done) {
        d.definition_hash = h;
    }
}

/// Strongly connected components of a graph, each before any component
/// that reaches it (dependencies first), without recursion.
pub(crate) fn components(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = edges.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut stack = Vec::new();
    let mut next = 0;
    let mut out = Vec::new();
    for root in 0..n {
        if index[root] != usize::MAX {
            continue;
        }
        // (node, next edge to look at)
        let mut work: Vec<(usize, usize)> = vec![(root, 0)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut e)) = work.last_mut() {
            if *e < edges[v].len() {
                let w = edges[v][*e];
                *e += 1;
                if index[w] == usize::MAX {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    work.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                work.pop();
                if let Some(&(u, _)) = work.last() {
                    low[u] = low[u].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut group = Vec::new();
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        group.push(w);
                        if w == v {
                            break;
                        }
                    }
                    group.sort_unstable();
                    out.push(group);
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------
// The database.

/// Where the index of the project at `path` is: Rain's cache, under the
/// hash of the drop's folder (or a lone file's path), as `rain check`'s
/// cache is.
///
pub fn db_path(path: &Path) -> PathBuf {
    let root = crate::drop::project_root(path);
    let root = match crate::drop::find_manifest(&root) {
        Some(m) if root.is_dir() => m.parent().map_or(root, Path::to_path_buf),
        _ => root,
    };
    db_at(&root)
}

/// The index of a loaded project: its drop's folder, or its one file.
pub(crate) fn db_of(project: &Project) -> Option<PathBuf> {
    let main = project.drops.first()?;
    let at = match &main.root {
        Some(r) => r.clone(),
        None => main.files.first()?.path.clone(),
    };
    Some(db_at(&at))
}

fn db_at(root: &Path) -> PathBuf {
    let root = if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        root
    };
    let abs = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    crate::native::cache_dir()
        .join("index")
        .join(hash(&[&abs.to_string_lossy()]))
        .join("index.db")
}

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS files (
  path TEXT PRIMARY KEY,
  drop_name TEXT NOT NULL,
  text_hash TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS definitions (
  key TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  kind TEXT NOT NULL,
  drop_name TEXT NOT NULL,
  file TEXT NOT NULL REFERENCES files(path) ON DELETE CASCADE,
  line INTEGER NOT NULL,
  col INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  end_col INTEGER NOT NULL,
  start_byte INTEGER NOT NULL,
  end_byte INTEGER NOT NULL,
  doc_line INTEGER,
  doc_end_line INTEGER,
  text_hash TEXT NOT NULL,
  body_hash TEXT NOT NULL,
  signature_hash TEXT NOT NULL,
  contract_hash TEXT NOT NULL,
  definition_hash TEXT NOT NULL,
  content_hash TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS definitions_by_file ON definitions(file, start_byte);
CREATE INDEX IF NOT EXISTS definitions_by_name ON definitions(name);
CREATE TABLE IF NOT EXISTS dependencies (
  from_key TEXT NOT NULL REFERENCES definitions(key) ON DELETE CASCADE,
  to_drop TEXT NOT NULL,
  to_kind TEXT NOT NULL,
  to_name TEXT NOT NULL,
  PRIMARY KEY (from_key, to_drop, to_kind, to_name)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS dependencies_to ON dependencies(to_drop, to_kind, to_name);
CREATE TABLE IF NOT EXISTS test_inputs (
  test TEXT NOT NULL,
  flags TEXT NOT NULL,
  input TEXT NOT NULL,
  hash TEXT NOT NULL,
  PRIMARY KEY (test, flags, input)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS test_inputs_by_input ON test_inputs(input);
";

/// The versions definitions had before they changed, kept for `rain
/// ripple` (docs/ripple.md): the one row in the index that the source
/// can't give back. Made on every open, so an index written before it
/// existed gains it without being emptied.
const PREVIOUS_TABLE: &str = "
CREATE TABLE IF NOT EXISTS previous (
  key TEXT PRIMARY KEY,
  present INTEGER NOT NULL,
  name TEXT,
  kind TEXT,
  file TEXT,
  line INTEGER,
  col INTEGER,
  end_line INTEGER,
  end_col INTEGER,
  body_hash TEXT,
  signature_hash TEXT,
  contract_hash TEXT,
  definition_hash TEXT,
  deps TEXT
) WITHOUT ROWID;
";

/// What `rain ripple` keeps of the dependency drops (docs/index.md,
/// "Dependency drops"): each one's version (its source hash; a standard
/// drop's, the compiler build) and its definitions as [`collect`] gives
/// them without `full`, written again only when its version changes; and,
/// as `previous` does for the drop's own, a dependency's rows from before
/// it first changed. Made on every open, like `previous`.
const DEP_TABLES: &str = "
CREATE TABLE IF NOT EXISTS dep_drops (
  drop_name TEXT PRIMARY KEY,
  version TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS dep_definitions (
  key TEXT PRIMARY KEY,
  drop_name TEXT NOT NULL,
  name TEXT NOT NULL,
  kind TEXT NOT NULL,
  file TEXT NOT NULL,
  line INTEGER NOT NULL,
  col INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  end_col INTEGER NOT NULL,
  body_hash TEXT NOT NULL,
  signature_hash TEXT NOT NULL,
  contract_hash TEXT NOT NULL,
  deps TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS dep_definitions_by_drop ON dep_definitions(drop_name);
CREATE TABLE IF NOT EXISTS previous_dep_drops (
  drop_name TEXT PRIMARY KEY,
  version TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS previous_dep_definitions (
  key TEXT PRIMARY KEY,
  drop_name TEXT NOT NULL,
  name TEXT NOT NULL,
  kind TEXT NOT NULL,
  file TEXT NOT NULL,
  line INTEGER NOT NULL,
  col INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  end_col INTEGER NOT NULL,
  body_hash TEXT NOT NULL,
  signature_hash TEXT NOT NULL,
  contract_hash TEXT NOT NULL,
  deps TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS previous_dep_definitions_by_drop ON previous_dep_definitions(drop_name);
";

/// What each function touches ([`crate::touches`], docs/index.md,
/// "What functions touch"), as the last clean check worked it out: one row
/// per function that touches something, or whose answer depends on a file
/// of this drop besides its own (`files`, paths separated by newlines).
/// `caps` is the capabilities' names, comma-separated. Rewritten with the
/// rest of the index; made on every open, like `previous`.
const TOUCHES_TABLE: &str = "
CREATE TABLE IF NOT EXISTS touches (
  key TEXT PRIMARY KEY,
  caps TEXT NOT NULL,
  files TEXT NOT NULL
) WITHOUT ROWID;
";

/// The tables [`DEP_TABLES`] makes (with `prefix` `previous_`, the kept
/// ones), for a database of another kind that holds the same rows (`rain
/// ripple`'s, with `start_`).
pub fn dep_tables(prefix: &str) -> String {
    DEP_TABLES
        .split(";\n")
        .filter(|t| !t.contains("previous_"))
        .map(|t| t.replace("dep_", &format!("{prefix}dep_")))
        .collect::<Vec<_>>()
        .join(";\n")
}

/// The versions in table `{prefix}dep_drops` (none if it isn't there).
pub fn read_dep_versions(db: &Connection, prefix: &str) -> BTreeMap<String, String> {
    let sql = format!("SELECT drop_name, version FROM {prefix}dep_drops");
    let Ok(mut q) = db.prepare(&sql) else {
        return BTreeMap::new();
    };
    q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .and_then(|rows| rows.collect())
        .unwrap_or_default()
}

/// The definitions of `drops` in table `{prefix}dep_definitions`.
pub fn read_dep_defs(
    db: &Connection,
    prefix: &str,
    drops: &BTreeSet<String>,
) -> rusqlite::Result<Vec<Def>> {
    let mut q = db.prepare(&format!(
        "SELECT key, drop_name, name, kind, file, line, col, end_line, end_col, body_hash, signature_hash, deps, contract_hash FROM {prefix}dep_definitions WHERE drop_name = ?1 ORDER BY key"
    ))?;
    let mut out = Vec::new();
    for d in drops {
        let rows = q.query_map(params![d], |r| {
            Ok(Def {
                key: r.get(0)?,
                drop: r.get(1)?,
                name: r.get(2)?,
                kind: r.get(3)?,
                file: r.get(4)?,
                span: (r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?),
                bytes: (0, 0),
                doc: None,
                text_hash: String::new(),
                body_hash: r.get(9)?,
                signature_hash: r.get(10)?,
                contract_hash: r.get(12)?,
                definition_hash: String::new(),
                deps: deps_from_text(&r.get::<_, String>(11)?),
                refs: None,
            })
        })?;
        for r in rows {
            out.push(r?);
        }
    }
    Ok(out)
}

/// Writes drop `drop`'s version and definitions into the `{prefix}`
/// tables, replacing what they held of it.
pub fn write_dep_drop(
    db: &Connection,
    prefix: &str,
    drop: &str,
    version: &str,
    defs: &[Def],
) -> rusqlite::Result<()> {
    db.execute(
        &format!("DELETE FROM {prefix}dep_definitions WHERE drop_name = ?1"),
        params![drop],
    )?;
    let mut add = db.prepare(&format!(
        "INSERT OR REPLACE INTO {prefix}dep_definitions (key, drop_name, name, kind, file, line, col, end_line, end_col, body_hash, signature_hash, deps, contract_hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)"
    ))?;
    for d in defs {
        add.execute(params![
            d.key,
            drop,
            d.name,
            d.kind,
            d.file,
            d.span.0,
            d.span.1,
            d.span.2,
            d.span.3,
            d.body_hash,
            d.signature_hash,
            deps_to_text(&d.deps),
            d.contract_hash,
        ])?;
    }
    db.execute(
        &format!("INSERT OR REPLACE INTO {prefix}dep_drops (drop_name, version) VALUES (?1, ?2)"),
        params![drop, version],
    )?;
    Ok(())
}

/// Removes drop `drop` from the `{prefix}` tables.
pub fn remove_dep_drop(db: &Connection, prefix: &str, drop: &str) -> rusqlite::Result<()> {
    db.execute(
        &format!("DELETE FROM {prefix}dep_definitions WHERE drop_name = ?1"),
        params![drop],
    )?;
    db.execute(
        &format!("DELETE FROM {prefix}dep_drops WHERE drop_name = ?1"),
        params![drop],
    )?;
    Ok(())
}

/// Dependencies as one text: a line per dependency, its drop, kind and
/// name split by tabs (names have no tabs or newlines).
pub fn deps_to_text(deps: &[Dep]) -> String {
    deps.iter()
        .map(|d| format!("{}\t{}\t{}", d.drop, d.kind, d.name))
        .collect::<Vec<_>>()
        .join("\n")
}

/// [`deps_to_text`]'s text as dependencies, sorted.
pub fn deps_from_text(text: &str) -> Vec<Dep> {
    let mut out: Vec<Dep> = text
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, '\t');
            Some(Dep {
                drop: it.next()?.to_string(),
                kind: it.next()?.to_string(),
                name: it.next()?.to_string(),
            })
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// How long an update waits for another process's update before giving
/// up (the index is then updated by the next check).
const WRITE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Opens (making it if needed) the database at `file` for writing, with
/// today's schema: WAL, so readers keep working while one process
/// writes.
pub fn open_write(file: &Path) -> rusqlite::Result<Connection> {
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
        crate::cache::used(dir);
    }
    let db = Connection::open(file)?;
    db.busy_timeout(WRITE_WAIT)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "synchronous", "NORMAL")?;
    db.pragma_update(None, "foreign_keys", "ON")?;
    let schema: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
            r.get(0)
        })
        .optional()
        .unwrap_or(None);
    if schema.as_deref() != Some(&SCHEMA.to_string()) {
        // Another version's tables (or none): made again, empty.
        let tx = db.unchecked_transaction()?;
        for t in [
            "dependencies",
            "definitions",
            "files",
            "test_inputs",
            "test_results",
            "previous",
            "dep_drops",
            "dep_definitions",
            "previous_dep_drops",
            "previous_dep_definitions",
            "touches",
            "meta",
        ] {
            tx.execute(&format!("DROP TABLE IF EXISTS {t}"), [])?;
        }
        tx.execute_batch(TABLES)?;
        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema', ?1)",
            params![SCHEMA.to_string()],
        )?;
        tx.commit()?;
    }
    db.execute_batch(PREVIOUS_TABLE)?;
    db.execute_batch(DEP_TABLES)?;
    db.execute_batch(TOUCHES_TABLE)?;
    Ok(db)
}

/// Opens the database at `file` to read: `None` if there's none, or it has
/// another schema.
pub fn open_read(file: &Path) -> Option<Connection> {
    if !file.exists() {
        return None;
    }
    if let Some(dir) = file.parent() {
        crate::cache::used(dir);
    }
    let db = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = db.busy_timeout(WRITE_WAIT);
    if !plain_tables(&db) {
        return None;
    }
    let schema: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key = 'schema'", [], |r| {
            r.get(0)
        })
        .optional()
        .ok()?;
    (schema.as_deref() == Some(&SCHEMA.to_string())).then_some(db)
}

/// Readies a database that may not be one Rain wrote (a snapshot or
/// index shipped in a drop, given to `query changed` or `ripple --since`)
/// for reading, and says whether reading it runs only what Rain's own
/// tables would: no views, triggers, virtual tables or generated columns,
/// whose SQL runs on every read. A view over an endless recursive query
/// hung `rain query changed` while it took all the memory there was.
/// SQLite's defensive mode and an untrusted schema are on
/// too, and cells are checked for corruption as they're read.
fn plain_tables(db: &Connection) -> bool {
    use rusqlite::config::DbConfig;
    if db
        .set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .is_err()
        || db
            .set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)
            .is_err()
        || db.pragma_update(None, "cell_size_check", true).is_err()
    {
        return false;
    }
    let other: rusqlite::Result<i64> = db.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE type NOT IN ('table', 'index') \
         OR (type = 'table' AND (upper(sql) LIKE 'CREATE VIRTUAL%' \
             OR upper(sql) LIKE '%GENERATED%' OR upper(sql) LIKE '% AS (%' OR upper(sql) LIKE '% AS(%'))",
        [],
        |r| r.get(0),
    );
    other == Ok(0)
}

/// What the index holds now: each definition's content hash and place,
/// and each file's text hash.
pub struct Old {
    defs: BTreeMap<String, (String, Place)>,
    files: BTreeMap<String, String>,
    /// SQLite's `data_version` when read: another process's commit since
    /// changes it.
    version: i64,
}

/// Opens the database at `file` for writing and reads what it holds (one
/// read transaction; [`write`] then writes in its own).
pub fn read_old(file: &Path) -> Result<(Connection, Old), String> {
    let db = open_write(file).map_err(|e| e.to_string())?;
    let old = read_rows(&db).map_err(|e| e.to_string())?;
    Ok((db, old))
}

/// [`Old`] as `db` holds it, with its data version.
fn read_rows(db: &Connection) -> rusqlite::Result<Old> {
    let e = |e: rusqlite::Error| e;
    let mut defs: BTreeMap<String, (String, Place)> = BTreeMap::new();
    {
        let mut q = db
            .prepare(
                "SELECT key, content_hash, file, line, col, end_line, end_col, start_byte, end_byte, doc_line, doc_end_line FROM definitions",
            )
            .map_err(e)?;
        let rows = q
            .query_map([], |r| {
                let doc: (Option<u32>, Option<u32>) = (r.get(9)?, r.get(10)?);
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, String>(1)?,
                        (
                            r.get::<_, String>(2)?,
                            (r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?),
                            (r.get(7)?, r.get(8)?),
                            doc.0.zip(doc.1),
                        ),
                    ),
                ))
            })
            .map_err(e)?;
        for r in rows {
            let (k, v) = r.map_err(e)?;
            defs.insert(k, v);
        }
    }
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    {
        let mut q = db.prepare("SELECT path, text_hash FROM files").map_err(e)?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(e)?;
        for r in rows {
            let (p, h) = r.map_err(e)?;
            files.insert(p, h);
        }
    }
    let version: i64 = db.pragma_query_value(None, "data_version", |r| r.get(0))?;
    Ok(Old {
        defs,
        files,
        version,
    })
}

/// Writes `index` into the database `db` holds, as [`read_old`] found it,
/// in one transaction, changing only what differs: a definition whose
/// content is the same but moved gets its place updated; one whose
/// content changed is written again with its dependencies. `inputs` is
/// what the index was worked out from ([`inputs_of`]), kept so an
/// unchanged program skips the work. Returns how many definitions were
/// written and how many moved, or why it couldn't (another process held
/// the lock longer than [`WRITE_WAIT`], or the file couldn't be written).
/// Rows another process wrote in between are compared as if they were
/// [`read_old`]'s: the transaction checks nothing changed first.
/// The dependency drops' rows to write ([`DEP_TABLES`]).
pub struct DepUpdate {
    /// Every dependency drop's name now (a drop not among them is gone).
    pub current: BTreeSet<String>,
    /// Those worked out again: name, version, definitions.
    pub fresh: Vec<(String, String, Vec<Def>)>,
}

#[allow(clippy::too_many_arguments)]
pub fn write(
    mut db: Connection,
    old: Old,
    index: &Index,
    print: &str,
    inputs: &str,
    drops: &str,
    deps: &DepUpdate,
    touches: &(BTreeMap<String, crate::touches::Row>, String),
) -> Result<(usize, usize), String> {
    let (touches, touched_drops) = touches;
    let e = |e: rusqlite::Error| e.to_string();
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(e)?;
    // Another process may have written since: then compare with what's
    // there now.
    let now: i64 = tx
        .pragma_query_value(None, "data_version", |r| r.get(0))
        .map_err(e)?;
    let old = if now == old.version {
        old
    } else {
        read_rows(&tx).map_err(e)?
    };
    let Old {
        defs: old,
        files: old_files,
        ..
    } = old;
    let (mut written, mut moved_n) = (0, 0);
    // A fresh index has no history: only changes to rows it already held
    // are kept in `previous`, and only the first since `rain ripple`
    // last took them (INSERT OR IGNORE).
    let history = !old.is_empty();
    let mut keep_old = tx
        .prepare(
            "INSERT OR IGNORE INTO previous (key, present, name, kind, file, line, col, end_line, end_col, body_hash, signature_hash, contract_hash, definition_hash, deps) SELECT key, 1, name, kind, file, line, col, end_line, end_col, body_hash, signature_hash, contract_hash, definition_hash, (SELECT group_concat(to_drop || char(9) || to_kind || char(9) || to_name, char(10)) FROM dependencies WHERE from_key = ?1) FROM definitions WHERE key = ?1",
        )
        .map_err(e)?;
    let mut keep_new = tx
        .prepare("INSERT OR IGNORE INTO previous (key, present) VALUES (?1, 0)")
        .map_err(e)?;
    // Files: gone ones take their rows with them.
    for p in old_files.keys() {
        if !index.files.iter().any(|f| &f.0 == p) {
            tx.execute("DELETE FROM files WHERE path = ?1", params![p])
                .map_err(e)?;
        }
    }
    for (p, h) in &index.files {
        if old_files.get(p) != Some(h) {
            tx.execute(
                "INSERT INTO files (path, drop_name, text_hash) VALUES (?1, ?2, ?3) ON CONFLICT(path) DO UPDATE SET text_hash = excluded.text_hash, drop_name = excluded.drop_name",
                params![p, index.drop, h],
            )
            .map_err(e)?;
        }
    }
    let new_keys: BTreeSet<&str> = index.defs.iter().map(|d| d.key.as_str()).collect();
    {
        let mut del = tx
            .prepare("DELETE FROM definitions WHERE key = ?1")
            .map_err(e)?;
        for k in old.keys() {
            if !new_keys.contains(k.as_str()) {
                if history {
                    keep_old.execute(params![k]).map_err(e)?;
                }
                del.execute(params![k]).map_err(e)?;
                written += 1;
            }
        }
        let mut add_def = tx
            .prepare(
                "INSERT INTO definitions (key, name, kind, drop_name, file, line, col, end_line, end_col, start_byte, end_byte, doc_line, doc_end_line, text_hash, body_hash, signature_hash, definition_hash, content_hash, contract_hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
            )
            .map_err(e)?;
        let mut add_dep = tx
            .prepare(
                "INSERT OR IGNORE INTO dependencies (from_key, to_drop, to_kind, to_name) VALUES (?1, ?2, ?3, ?4)",
            )
            .map_err(e)?;
        let mut moved = tx
            .prepare(
                "UPDATE definitions SET file = ?2, line = ?3, col = ?4, end_line = ?5, end_col = ?6, start_byte = ?7, end_byte = ?8, doc_line = ?9, doc_end_line = ?10 WHERE key = ?1",
            )
            .map_err(e)?;
        for d in &index.defs {
            let content = content_hash(d);
            let place = place_of(d);
            match old.get(&d.key) {
                Some((c, p)) if *c == content => {
                    if *p != place {
                        moved
                            .execute(params![
                                d.key,
                                d.file,
                                d.span.0,
                                d.span.1,
                                d.span.2,
                                d.span.3,
                                d.bytes.0,
                                d.bytes.1,
                                d.doc.map(|x| x.0),
                                d.doc.map(|x| x.1),
                            ])
                            .map_err(e)?;
                        moved_n += 1;
                    }
                    continue;
                }
                Some(_) => {
                    if history {
                        keep_old.execute(params![d.key]).map_err(e)?;
                    }
                    del.execute(params![d.key]).map_err(e)?;
                }
                None => {
                    if history {
                        keep_new.execute(params![d.key]).map_err(e)?;
                    }
                }
            }
            written += 1;
            add_def
                .execute(params![
                    d.key,
                    d.name,
                    d.kind,
                    d.drop,
                    d.file,
                    d.span.0,
                    d.span.1,
                    d.span.2,
                    d.span.3,
                    d.bytes.0,
                    d.bytes.1,
                    d.doc.map(|x| x.0),
                    d.doc.map(|x| x.1),
                    d.text_hash,
                    d.body_hash,
                    d.signature_hash,
                    d.definition_hash,
                    content,
                    d.contract_hash,
                ])
                .map_err(e)?;
            for x in &deps_of(d) {
                add_dep
                    .execute(params![d.key, x.drop, x.kind, x.name])
                    .map_err(e)?;
            }
        }
    }
    // The dependency drops' source hashes, and (for `rain ripple`) the
    // ones from before they first changed.
    if history
        && let Some(was) = tx
            .query_row("SELECT value FROM meta WHERE key = 'drops'", [], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(e)?
        && was != drops
    {
        tx.execute(
            "INSERT OR IGNORE INTO meta (key, value) VALUES ('previous_drops', ?1)",
            params![was],
        )
        .map_err(e)?;
    }
    drop(keep_old);
    drop(keep_new);
    // The dependency drops: a changed one's rows from before its first
    // change since `rain ripple` last took them are kept.
    let was = read_dep_versions(&tx, "");
    let keep = |name: &str, version: &str| -> rusqlite::Result<()> {
        if tx.execute(
            "INSERT OR IGNORE INTO previous_dep_drops (drop_name, version) VALUES (?1, ?2)",
            params![name, version],
        )? == 1
        {
            tx.execute(
                "INSERT OR REPLACE INTO previous_dep_definitions SELECT * FROM dep_definitions WHERE drop_name = ?1",
                params![name],
            )?;
        }
        Ok(())
    };
    for (name, version, defs) in &deps.fresh {
        if let Some(v) = was.get(name)
            && v != version
        {
            keep(name, v).map_err(e)?;
        }
        write_dep_drop(&tx, "", name, version, defs).map_err(e)?;
    }
    for (name, v) in &was {
        if !deps.current.contains(name) {
            keep(name, v).map_err(e)?;
            remove_dep_drop(&tx, "", name).map_err(e)?;
        }
    }
    // What functions touch: the rows that changed.
    let old_touches = read_touches(&tx).map_err(e)?;
    for k in old_touches.keys() {
        if !touches.contains_key(k) {
            tx.execute("DELETE FROM touches WHERE key = ?1", params![k])
                .map_err(e)?;
        }
    }
    for (k, row) in touches {
        if old_touches.get(k) != Some(row) {
            tx.execute(
                "INSERT OR REPLACE INTO touches (key, caps, files) VALUES (?1, ?2, ?3)",
                params![
                    k,
                    crate::touches::caps_of(row.caps)
                        .iter()
                        .map(|c| c.name())
                        .collect::<Vec<_>>()
                        .join(","),
                    row.files
                ],
            )
            .map_err(e)?;
        }
    }
    let compiler = check_cache::compiler_id();
    for (k, v) in [
        ("inputs", inputs),
        ("drop", &index.drop),
        ("fingerprint", print),
        ("drops", drops),
        ("touches", &compiler),
        ("touches_drops", touched_drops),
    ] {
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![k, v],
        )
        .map_err(e)?;
    }
    tx.commit().map_err(e)?;
    Ok((written, moved_n))
}

/// The hash of everything the index of `project` is worked out from: the
/// declarations' fingerprint (which the check cache's records are made
/// under), the drop's files (paths and text), and every other drop's
/// source hash (the standard library's by the compiler build when it
/// isn't from an interface file). The same inputs give the same rows.
/// Also the dependency drops' (not the standard library's) names and
/// source hashes, one per line, which `rain ripple` compares.
fn inputs_of(project: &Project, print: &str) -> Option<(String, String)> {
    let main = project.drops.first()?;
    let root = main.root.as_deref();
    let mut parts: Vec<String> = vec![
        format!("schema {SCHEMA}"),
        format!("print {print}"),
        format!("drop {}", main.name),
    ];
    for f in &main.files {
        parts.push(format!(
            "file {} {}",
            rel(&f.path, root),
            hash(&[&project.map.file(f.id).text])
        ));
    }
    let mut drops: Vec<String> = Vec::new();
    for d in project.drops.iter().skip(1).chain(project.core.iter()) {
        let v = match (&d.interface, d.from_interface) {
            (Some(i), true) => i.header().source_hash.clone(),
            _ if d.std => check_cache::compiler_id(),
            _ => crate::iface::source_hash(&project.map, d),
        };
        if !d.std {
            drops.push(format!("{} {v}", d.name));
        }
        parts.push(format!("dep {} {v}", d.name));
    }
    drops.sort();
    if project.core.is_none() {
        parts.push(format!("core {}", check_cache::compiler_id()));
    }
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    Some((hash(&refs), drops.join("\n")))
}

/// Every dependency drop's (the standard ones' and the core library's
/// too, not the `test/` folder's) name and version for `dep_drops`: its
/// source hash, from its interface file's header when it was read from
/// one, else worked out from its text (so the same text gives the same
/// version however it was loaded). Only called when the index is
/// updated.
fn dep_versions(project: &Project) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = project
        .drops
        .iter()
        .skip(1)
        .chain(project.core.iter())
        .filter(|d| !d.tests)
        .map(|d| {
            let v = match (&d.interface, d.from_interface) {
                (Some(i), true) => i.header().source_hash.clone(),
                _ => crate::iface::source_hash(&project.map, d),
            };
            (d.name.clone(), v)
        })
        .collect();
    out.sort();
    out.dedup_by(|a, b| a.0 == b.0);
    out
}

/// After a clean check: works the index out and writes it (unless
/// `RAIN_INDEX=0`). Errors are noted with `RAIN_TIMINGS=1` only: the index
/// is a cache of the source, and the next check tries again.
pub fn update(project: &Project, program: &Program, saved: &check_cache::Saved, print: &str) {
    if !enabled() {
        return;
    }
    let Some(file) = db_of(project) else {
        return;
    };
    let Some((inputs, drops)) = inputs_of(project, print) else {
        return;
    };
    // Worked out from the same inputs last time: the same rows.
    // (An index written before it recorded the dependency drops is
    // written again once, so `rain ripple` can compare them.)
    let prior = open_read(&file);
    if prior.as_ref().is_some_and(|db| {
        meta(db, "inputs").as_deref() == Some(&inputs)
            && meta(db, "drops").is_some()
            && meta(db, "touches").is_some()
    }) {
        crate::timing_note("index: unchanged");
        return;
    }
    let known = prior
        .as_ref()
        .map(|db| read_dep_versions(db, ""))
        .unwrap_or_default();
    drop(prior);
    let lookup = |key: &str, text_hash: &str| -> Option<check_cache::Refs> {
        match saved.records.get(key) {
            Some(r) if r.hash == text_hash => Some(r.refs.clone()),
            _ => saved
                .refs_only
                .get(key)
                .filter(|(h, _)| h == text_hash)
                .map(|(_, r)| r.clone()),
        }
    };
    // What the index holds is read while the rows are worked out.
    let reader = {
        let file = file.clone();
        std::thread::spawn(move || read_old(&file))
    };
    let Some(index) = crate::timed("index", || build(project, program, &lookup)) else {
        let _ = reader.join();
        return;
    };
    // The dependency drops whose rows are out of date (a new version, or
    // none kept yet): worked out again from what the check has.
    let deps = crate::timed("index dependencies", || {
        let versions = dep_versions(project);
        let mut fresh: Vec<(String, String, Vec<Def>)> = Vec::new();
        for (name, v) in &versions {
            if known.get(name) == Some(v) {
                continue;
            }
            let d = project
                .drops
                .iter()
                .skip(1)
                .chain(project.core.iter())
                .find(|d| &d.name == name);
            if let Some(defs) = d.and_then(|d| collect(project, program, d, &lookup, false)) {
                fresh.push((name.clone(), v.clone(), defs));
            }
        }
        DepUpdate {
            current: versions.iter().map(|(n, _)| n.clone()).collect(),
            fresh,
        }
    });
    let touches = crate::timed("touches", || {
        let g = crate::touches::compute(project, program, saved);
        let main = project
            .drops
            .first()
            .and_then(|m| program.drops.iter().position(|n| *n == m.name));
        let mut drops: Vec<&str> = program.drops.iter().map(String::as_str).collect();
        drops.sort();
        drops.dedup();
        (g.rows(program, main), drops.join("\n"))
    });
    match crate::timed("index write", || {
        let (db, old) = reader
            .join()
            .unwrap_or_else(|_| Err("the reader stopped".into()))?;
        write(db, old, &index, print, &inputs, &drops, &deps, &touches)
    }) {
        Ok((n, m)) => crate::timing_note(&format!("index: {n} definitions written, {m} moved")),
        Err(why) => crate::timing_note(&format!("index not updated: {why}")),
    }
}

/// The `touches` table's rows (none if it isn't there).
pub fn read_touches(db: &Connection) -> rusqlite::Result<BTreeMap<String, crate::touches::Row>> {
    let mut out = BTreeMap::new();
    let Ok(mut q) = db.prepare("SELECT key, caps, files FROM touches") else {
        return Ok(out);
    };
    let rows = q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    for row in rows {
        let (k, caps, files) = row?;
        out.insert(
            k,
            crate::touches::Row {
                caps: crate::touches::from_names(&caps),
                files,
            },
        );
    }
    Ok(out)
}

/// Whether the index is kept (`RAIN_INDEX=0` turns it off).
pub fn enabled() -> bool {
    std::env::var("RAIN_INDEX").map_or(true, |v| v != "0")
}

/// Every file the database's rows were worked out from: its path in the
/// drop and its text's hash, sorted by path. For an index written by an
/// older check than the files on disk, these are the old texts' hashes.
pub fn read_files(db: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut q = db.prepare("SELECT path, text_hash FROM files ORDER BY path")?;
    let rows = q.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    rows.collect()
}

/// Every definition in the database, sorted by file and position.
pub fn read_defs(db: &Connection) -> rusqlite::Result<Vec<Def>> {
    let mut deps: BTreeMap<String, Vec<Dep>> = BTreeMap::new();
    {
        let mut q = db.prepare(
            "SELECT from_key, to_drop, to_kind, to_name FROM dependencies ORDER BY from_key, to_drop, to_kind, to_name",
        )?;
        let rows = q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                Dep {
                    drop: r.get(1)?,
                    kind: r.get(2)?,
                    name: r.get(3)?,
                },
            ))
        })?;
        for r in rows {
            let (k, d) = r?;
            deps.entry(k).or_default().push(d);
        }
    }
    let mut q = db.prepare(
        "SELECT key, name, kind, drop_name, file, line, col, end_line, end_col, start_byte, end_byte, doc_line, doc_end_line, text_hash, body_hash, signature_hash, definition_hash, contract_hash FROM definitions ORDER BY file, start_byte, key",
    )?;
    let rows = q.query_map([], |r| {
        let doc_line: Option<u32> = r.get(11)?;
        let doc_end: Option<u32> = r.get(12)?;
        Ok(Def {
            key: r.get(0)?,
            name: r.get(1)?,
            kind: r.get(2)?,
            drop: r.get(3)?,
            file: r.get(4)?,
            span: (r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?),
            bytes: (r.get(9)?, r.get(10)?),
            doc: doc_line.zip(doc_end),
            text_hash: r.get(13)?,
            body_hash: r.get(14)?,
            signature_hash: r.get(15)?,
            contract_hash: r.get(17)?,
            definition_hash: r.get(16)?,
            deps: Vec::new(),
            refs: None,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        let mut d = r?;
        d.deps = deps.remove(&d.key).unwrap_or_default();
        out.push(d);
    }
    Ok(out)
}

/// A value of `meta`.
pub fn meta(db: &Connection, key: &str) -> Option<String> {
    db.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
        r.get(0)
    })
    .optional()
    .ok()
    .flatten()
}

/// A definition as the JSON listing has it (docs/index.md).
pub fn def_json(d: &Def) -> Value {
    json!({
        "key": d.key,
        "name": d.name,
        "kind": d.kind,
        "drop": d.drop,
        "file": d.file,
        "span": {"line": d.span.0, "col": d.span.1, "end_line": d.span.2, "end_col": d.span.3},
        "doc": d.doc.map(|(a, b)| json!({"line": a, "end_line": b})),
        "text_hash": d.text_hash,
        "body_hash": d.body_hash,
        "signature_hash": d.signature_hash,
        "contract_hash": d.contract_hash,
        "definition_hash": d.definition_hash,
        "dependencies": d.deps.iter().map(|x| json!({"drop": x.drop, "kind": x.kind, "name": x.name})).collect::<Vec<_>>(),
    })
}

/// A definition from the JSON listing.
pub fn def_from_json(v: &Value) -> Option<Def> {
    let s = |k: &str| v[k].as_str().map(String::from);
    let n = |x: &Value, k: &str| x[k].as_u64().map(|n| n as u32);
    let span = &v["span"];
    Some(Def {
        key: s("key")?,
        name: s("name")?,
        kind: s("kind")?,
        drop: s("drop")?,
        file: s("file")?,
        span: (
            n(span, "line")?,
            n(span, "col")?,
            n(span, "end_line")?,
            n(span, "end_col")?,
        ),
        bytes: (0, 0),
        doc: match &v["doc"] {
            Value::Null => None,
            d => Some((n(d, "line")?, n(d, "end_line")?)),
        },
        text_hash: s("text_hash")?,
        body_hash: s("body_hash")?,
        signature_hash: s("signature_hash")?,
        // Listings from before contracts have none.
        contract_hash: s("contract_hash").unwrap_or_default(),
        definition_hash: s("definition_hash")?,
        deps: v["dependencies"]
            .as_array()?
            .iter()
            .map(|x| {
                Some(Dep {
                    drop: x["drop"].as_str()?.to_string(),
                    kind: x["kind"].as_str()?.to_string(),
                    name: x["name"].as_str()?.to_string(),
                })
            })
            .collect::<Option<Vec<Dep>>>()?,
        refs: None,
    })
}

/// The JSON listing of `defs` (docs/index.md, "The listing"), made from
/// `files` (path and text hash, as [`read_files`] gives them).
pub fn listing_json(drop: &str, files: &[(String, String)], defs: &[&Def]) -> Value {
    json!({
        "version": LISTING_VERSION,
        "format": "rain-definitions",
        "drop": drop,
        "files": files
            .iter()
            .map(|(path, h)| json!({"path": path, "text_hash": h}))
            .collect::<Vec<_>>(),
        "definitions": defs.iter().map(|d| def_json(d)).collect::<Vec<_>>(),
    })
}

/// Whether `file` is a SQLite database, from its first bytes; an error
/// for anything but a plain file (a FIFO or device would block or never
/// end), so the whole file is read only once it's known to be
/// a listing.
pub fn is_sqlite(file: &Path) -> Result<bool, String> {
    use std::io::Read;
    let e = |e: std::io::Error| format!("{}: {e}", crate::display(file));
    if !std::fs::metadata(file).map_err(e)?.is_file() {
        return Err(format!("{}: not a file", crate::display(file)));
    }
    let mut head = Vec::new();
    std::fs::File::open(file)
        .and_then(|f| f.take(16).read_to_end(&mut head))
        .map_err(e)?;
    Ok(head == b"SQLite format 3\0")
}

/// Reads a listing (`rain query definitions --format=json`'s output) or an
/// index database (`rain query snapshot`'s copy, or the index itself).
pub fn read_listing(file: &Path) -> Result<(String, Vec<Def>), String> {
    if is_sqlite(file)? {
        let db = open_read(file).ok_or_else(|| {
            format!(
                "{} is a SQLite file, but not a definition index of schema {SCHEMA}",
                crate::display(file)
            )
        })?;
        let defs = read_defs(&db).map_err(|e| e.to_string())?;
        return Ok((meta(&db, "drop").unwrap_or_default(), defs));
    }
    let bytes = std::fs::read(file).map_err(|e| format!("{}: {e}", crate::display(file)))?;
    let v: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("{}: not JSON ({e})", crate::display(file)))?;
    if v["format"] != "rain-definitions" {
        return Err(format!(
            "{} isn't a definition listing (`rain query definitions --format=json`)",
            crate::display(file)
        ));
    }
    if v["version"].as_u64() != Some(LISTING_VERSION as u64) {
        return Err(format!(
            "{} is a listing of version {}; this compiler reads version {LISTING_VERSION}",
            crate::display(file),
            v["version"]
        ));
    }
    let defs = v["definitions"]
        .as_array()
        .ok_or("a listing without definitions")?
        .iter()
        .map(def_from_json)
        .collect::<Option<Vec<Def>>>()
        .ok_or_else(|| {
            format!(
                "{}: a definition the listing can't hold",
                crate::display(file)
            )
        })?;
    Ok((v["drop"].as_str().unwrap_or("").to_string(), defs))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Comments are found by the lexer, so a `#` inside a
    /// string, an interpolation, a heredoc, a char or a regex literal
    /// stays.
    #[test]
    fn comments_are_left_out_by_the_lexer() {
        assert_eq!(
            without_comments("# doc\nx = 1 # one\n  # alone\ny"),
            "\nx = 1 \n  \ny"
        );
        for kept in [
            "s = \"a # b\"",
            "s = \"#{x} and # not\"",
            "c = '#'",
            "r = /a#b/",
            "t = <<-EOS\n  # in a heredoc\n  EOS",
            "u = \"#{\"#\"}\"",
        ] {
            assert_eq!(without_comments(kept), kept, "{kept}");
        }
        assert_eq!(without_comments("s = \"a # b\" # note"), "s = \"a # b\" ");
        assert_eq!(comments_of("x # a\n  # b\ns = \"# c\""), ["# a", "# b"]);
        // Body hashes: comments don't count, strings do.
        let body = |t: &str| trimmed_hash("body", &without_comments(t));
        assert_eq!(body("x + 1\n"), body("# why\nx + 1 # because\n\n"));
        assert_ne!(body("\"a # b\"\n"), body("\"a # c\"\n"));
    }

    #[test]
    fn headers_split_at_a_one_line_body() {
        assert_eq!(
            split_header("def f(x : Int64 = 1) : Int64 = x + 1"),
            ("def f(x : Int64 = 1) : Int64 ", " x + 1")
        );
        assert_eq!(
            split_header("def ==(o : P) : Bool = true"),
            ("def ==(o : P) : Bool ", " true")
        );
        let (h, b) = split_header("def f(a,\n  b = 2)\n  a\nend");
        assert_eq!(h, "def f(a,\n  b = 2)");
        assert_eq!(b, "\n  a\nend");
    }

    #[test]
    fn names_are_left_out_of_headers() {
        assert_eq!(without_name("def total(x)", "total"), "def (x)");
        assert_eq!(without_name("def self.load(x)", "load"), "def self.(x)");
        assert_eq!(
            without_name("struct Geo::Point(T)", "Geo::Point"),
            "struct (T)"
        );
        assert_eq!(without_test_name("test \"adds\" do"), "test  do");
    }

    #[test]
    fn components_come_dependencies_first() {
        // 0 -> 1 -> 2 -> 1, 3 alone.
        let edges = vec![vec![1], vec![2], vec![1], vec![]];
        let c = components(&edges);
        assert_eq!(c, vec![vec![1, 2], vec![0], vec![3]]);
    }
}
