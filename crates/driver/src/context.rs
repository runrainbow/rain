//! `rain context FILE`: the surface one file relies on, for coding agents
//! (docs/context.md).
//! For each of the file's direct requires, in the order written: where it
//! comes from, the capabilities involved, and every declaration the file
//! can use from it as Rain source without bodies, with the first paragraph
//! of its doc comment. Works while the file, or another file of its drop,
//! doesn't compile: the file is loaded as its drop's only entry, so files it
//! doesn't reach aren't read, only signatures are checked, and errors are
//! counted per section instead of stopping the output.
//!
//! `--budget TOKENS` (tokens estimated as bytes / 4) cuts in a fixed
//! order: doc comments from the last require backwards, then whole sections
//! collapsed to their header line, from the last backwards. Every require
//! is always named.

use crate::drop::{self, ContextLoad, ContextRequire, DropFile, RequireTarget};
use crate::{doc, doc_comments::Comments};
use rain_diagnostics::{Diagnostic, FileId, Severity, SourceMap, Span};
use rain_hir::{FuncBody, FuncId, Owner, Program, Ty, TypeId, TypeKind};
use rain_syntax::ast::{self, ExprKind as AK};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// What the command was asked for.
pub struct Options {
    /// `--budget TOKENS`; `None` prints everything.
    pub budget: Option<usize>,
    /// `--format=json`.
    pub json: bool,
    /// `--prelude`: also list the core library every file sees.
    pub prelude: bool,
}

/// Types are named as the file's own drop (drop 0) writes them.
const ME: Option<usize> = Some(0);

/// A constant's name as drop 0 writes it (`Lib::LIMIT`).
fn const_name(p: &Program, c: &rain_hir::ConstDef) -> String {
    match p.namespaces.get(c.drop) {
        Some(ns)
            if c.drop != 0
                && Some(c.drop) != p.core_drop
                && !c.name.starts_with(&format!("{ns}::")) =>
        {
            format!("{ns}::{}", c.name)
        }
        _ => c.name.clone(),
    }
}

/// Tokens as estimated here: bytes / 4, rounded up.
fn tokens(bytes: usize) -> usize {
    bytes.div_ceil(4)
}

/// One declaration, or one member of a type.
struct Decl {
    kind: &'static str,
    name: String,
    signature: String,
    /// The parameter a block given to it becomes the proc for, if it
    /// keeps one (SPEC §8): shown as `# keeps a block: handler`.
    keeps_block: Option<String>,
    /// Its contract clauses (SPEC §3, "Contracts"), shown on the lines
    /// below it; a type's invariants.
    contracts: Vec<String>,
    /// What it touches, for a function ([`crate::touches`]).
    touches: Touch,
    /// The first paragraph of its doc comment, without `#`.
    doc: Vec<String>,
    file: String,
    line: u32,
    members: Vec<Decl>,
    /// (file's place in its drop, byte offset): source order.
    order: (usize, u32),
}

/// What a declaration touches, as `rain context` knows it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Touch {
    /// Not a function (a type, constant or alias).
    NotFunction,
    /// Nothing is known about any function (no clean check recorded it,
    /// or a dependency changed since): the header says why.
    Unrecorded,
    /// What it touches, as the last clean check found it.
    Known(crate::touches::Bits),
    /// Its code, or code it reaches, changed since the last clean check.
    Changed,
    /// Its drop wasn't part of the program the last clean check checked
    /// (a require added since): the section says so.
    NotChecked,
}

/// The header's line about what functions touch: where it's from, and
/// what a missing line means; or why nothing is known.
fn touches_header(stored: &crate::touches::Stored) -> String {
    if let Some(why) = &stored.unknown {
        return format!(
            "# what functions touch (fs.read, fs.write, net, env, exec, ffi) isn't shown: {why}\n"
        );
    }
    let mut s = "# `# touches:` lines are from the last clean `rain check`; a function without one touches no capability (fs.read, fs.write, net, env, exec, ffi)\n".to_string();
    if !stored.changed.is_empty() {
        let mut list: Vec<&str> = stored.changed.iter().take(5).map(String::as_str).collect();
        let more = stored.changed.len().saturating_sub(5);
        let more_text = format!("and {more} more");
        if more > 0 {
            list.push(&more_text);
        }
        s.push_str(&format!(
            "# changed since: {}; functions whose code is there, or reaches it, say unknown\n",
            list.join(", ")
        ));
    }
    s
}

/// A section's first error.
struct FirstError {
    code: &'static str,
    file: String,
    line: u32,
    col: u32,
    message: String,
}

/// One require of the file.
struct Section {
    require: String,
    kind: &'static str,
    name: String,
    /// Where it comes from, for people.
    source_text: String,
    source: Value,
    /// For people; `None` prints no line.
    caps_text: Option<String>,
    caps: Value,
    error_count: usize,
    first_error: Option<FirstError>,
    /// Types from requires the file doesn't make directly that appear in
    /// this section's signatures: (type, where it's from).
    indirect: Vec<(String, String)>,
    decls: Vec<Decl>,
    docs_cut: bool,
    collapsed: bool,
}

impl Section {
    /// The lines after the header, with or without docs.
    fn body(&self, docs: bool) -> String {
        let mut out = String::new();
        if let Some(c) = &self.caps_text {
            out.push_str(&format!("# capabilities: {c}\n"));
        }
        let unchecked = |d: &Decl| d.touches == Touch::NotChecked;
        if self
            .decls
            .iter()
            .any(|d| unchecked(d) || d.members.iter().any(unchecked))
        {
            out.push_str("# touches: unknown, this drop wasn't part of the program at the last clean `rain check`\n");
        }
        if let Some(e) = &self.first_error {
            out.push_str(&format!(
                "# errors: {} (first: {} at {}:{}:{}: {})\n",
                self.error_count, e.code, e.file, e.line, e.col, e.message
            ));
        }
        if !self.indirect.is_empty() {
            let list: Vec<String> = self
                .indirect
                .iter()
                .map(|(t, from)| format!("{t} ({from})"))
                .collect();
            out.push_str(&format!(
                "# types from requires this file doesn't make: {}\n",
                list.join(", ")
            ));
        }
        for d in &self.decls {
            render(d, "", docs, &mut out);
        }
        out
    }

    fn full_tokens(&self) -> usize {
        tokens(self.body(true).len())
    }

    fn header(&self) -> String {
        let n = self.decls.len();
        let plural = if n == 1 { "" } else { "s" };
        let mut h = format!(
            "# == require {}: {}; {n} declaration{plural}, ~{} tokens",
            quote(&self.require),
            self.source_text,
            self.full_tokens()
        );
        if self.error_count > 0 && self.collapsed {
            h.push_str(&format!("; {} errors", self.error_count));
        }
        if self.collapsed {
            h.push_str("; collapsed");
        } else if self.docs_cut {
            h.push_str("; docs cut");
        }
        h.push_str(" ==\n");
        h
    }

    /// The section as printed now.
    fn text(&self) -> String {
        let mut s = self.header();
        if !self.collapsed {
            s.push_str(&self.body(!self.docs_cut));
        }
        s
    }
}

fn quote(s: &str) -> String {
    format!("\"{s}\"")
}

fn render(d: &Decl, indent: &str, docs: bool, out: &mut String) {
    if docs {
        for l in &d.doc {
            if l.is_empty() {
                out.push_str(&format!("{indent}#\n"));
            } else {
                out.push_str(&format!("{indent}# {l}\n"));
            }
        }
    }
    match &d.keeps_block {
        Some(param) => out.push_str(&format!(
            "{indent}{}  # keeps a block: {param}\n",
            d.signature
        )),
        None => out.push_str(&format!("{indent}{}\n", d.signature)),
    }
    match d.touches {
        Touch::Known(b) => {
            if let Some(l) = doc::touches_line(b) {
                out.push_str(&format!("{indent}  {l}\n"));
            }
        }
        Touch::Changed => out.push_str(&format!(
            "{indent}  # touches: unknown, changed since the last clean `rain check`\n"
        )),
        Touch::NotFunction | Touch::Unrecorded | Touch::NotChecked => {}
    }
    for c in &d.contracts {
        out.push_str(&format!("{indent}  {c}\n"));
    }
    if matches!(d.kind, "struct" | "class" | "enum" | "interface" | "module") {
        let inner = format!("{indent}  ");
        for m in &d.members {
            render(m, &inner, docs, out);
        }
        out.push_str(&format!("{indent}end\n"));
    }
}

fn decl_json(d: &Decl, docs: bool) -> Value {
    let mut v = json!({
        "kind": d.kind,
        "name": d.name,
        "signature": d.signature,
        "doc": if docs && !d.doc.is_empty() { Value::from(d.doc.join("\n")) } else { Value::Null },
        "file": d.file,
        "line": d.line,
    });
    if let Some(param) = &d.keeps_block {
        v["keeps_block"] = Value::from(param.as_str());
    }
    match d.touches {
        Touch::NotFunction => {}
        Touch::Known(b) => {
            v["touches"] = crate::touches::caps_of(b)
                .iter()
                .map(|c| Value::from(c.name()))
                .collect();
        }
        Touch::Unrecorded | Touch::Changed | Touch::NotChecked => v["touches"] = Value::Null,
    }
    if !d.contracts.is_empty() {
        v["contracts"] = d
            .contracts
            .iter()
            .map(|c| Value::from(c.as_str()))
            .collect();
    }
    if matches!(d.kind, "struct" | "class" | "enum" | "interface" | "module") {
        v["members"] = d.members.iter().map(|m| decl_json(m, docs)).collect();
    }
    v
}

/// Accepts every body as clean: only signatures are checked (and bodies a
/// signature needs: private methods' inferred return types, constants).
struct SignaturesOnly;

impl rain_hir::BodyCache for SignaturesOnly {
    fn start(&mut self, _: &Program, _: &SourceMap) {}
    fn skip(&self, _: &str, _: Span, _: &SourceMap) -> bool {
        true
    }
}

/// What the AST says that the checked program doesn't keep: which types
/// are drop-private, and aliases.
#[derive(Default)]
struct AstFacts {
    /// (file, start of the name) of each `private` type.
    private_types: BTreeSet<(FileId, u32)>,
    /// Aliases: full name, the aliased type as written, private, name span.
    aliases: Vec<(String, String, bool, Span)>,
}

fn ast_facts(map: &SourceMap, f: &DropFile, prefix: &str, out: &mut AstFacts) {
    fn walk(map: &SourceMap, items: &[ast::Expr], prefix: &str, out: &mut AstFacts) {
        for item in items {
            match &item.kind {
                AK::TypeDecl(t) => {
                    if t.private {
                        out.private_types
                            .insert((t.name.span.file, t.name.span.start));
                    }
                    let inner = format!("{prefix}{}::", t.name.text);
                    walk(map, &t.body, &inner, out);
                }
                AK::Enum(e) => {
                    if e.private {
                        out.private_types
                            .insert((e.name.span.file, e.name.span.start));
                    }
                    let inner = format!("{prefix}{}::", e.name.text);
                    walk(map, &e.body, &inner, out);
                }
                AK::Alias { name, ty, private } => {
                    let text = &map.file(ty.span.file).text;
                    let written = text
                        .get(ty.span.start as usize..ty.span.end as usize)
                        .unwrap_or("")
                        .to_string();
                    out.aliases.push((
                        format!("{prefix}{}", name.text),
                        written,
                        *private,
                        name.span,
                    ));
                }
                _ => {}
            }
        }
    }
    walk(map, &f.ast.items, prefix, out);
}

/// Where each file is: its drop, its place in it, and its path relative to
/// the drop's folder.
struct Files<'a> {
    map: &'a SourceMap,
    by_id: BTreeMap<FileId, (usize, usize, String, &'a DropFile)>,
    comments: std::cell::RefCell<BTreeMap<FileId, Comments<'a>>>,
    /// What the last clean check recorded about what functions touch.
    stored: crate::touches::Stored,
    /// The program's function keys, to look them up.
    keys: Vec<String>,
}

impl<'a> Files<'a> {
    fn new(
        map: &'a SourceMap,
        drops: &[&'a drop::Drop],
        roots: &[(String, PathBuf)],
        single_root: &Path,
    ) -> Files<'a> {
        let mut by_id = BTreeMap::new();
        for (di, d) in drops.iter().enumerate() {
            let root = if d.std {
                None
            } else {
                Some(
                    roots
                        .iter()
                        .find(|(n, _)| *n == d.name)
                        .map_or_else(|| single_root.to_path_buf(), |(_, r)| r.clone()),
                )
            };
            for (fi, f) in d.files.iter().enumerate() {
                by_id.insert(f.id, (di, fi, relative(&f.path, root.as_deref()), f));
            }
        }
        Files {
            map,
            by_id,
            comments: Default::default(),
            stored: crate::touches::Stored::nothing(),
            keys: Vec::new(),
        }
    }

    /// What function `f` touches, as far as it's known.
    fn touch(&self, p: &Program, f: FuncId) -> Touch {
        if self.stored.unknown.is_some() {
            return Touch::Unrecorded;
        }
        let Some(key) = self.keys.get(f.0 as usize) else {
            return Touch::Unrecorded;
        };
        let fd = p.func(f);
        let own = (fd.drop == 0).then(|| self.rel(fd.file));
        if !self.stored.checked(&p.drops[fd.drop]) {
            return Touch::NotChecked;
        }
        match self.stored.of(key, own.as_deref()) {
            Some(b) => Touch::Known(b),
            None => Touch::Changed,
        }
    }

    fn rel(&self, id: FileId) -> String {
        self.by_id
            .get(&id)
            .map_or_else(|| self.map.file(id).name.clone(), |f| f.2.clone())
    }

    fn order(&self, span: Span) -> (usize, u32) {
        (self.by_id.get(&span.file).map_or(0, |f| f.1), span.start)
    }

    fn line(&self, span: Span) -> u32 {
        self.map.file(span.file).line_col(span.start).line
    }

    /// The first paragraph of the doc comment above `span`'s line.
    fn doc(&self, span: Span) -> Vec<String> {
        let Some((.., f)) = self.by_id.get(&span.file) else {
            return Vec::new();
        };
        let mut cache = self.comments.borrow_mut();
        let c = cache
            .entry(span.file)
            .or_insert_with(|| Comments::new(&self.map.file(span.file).text, &f.ast));
        first_paragraph(&c.above(c.line_of(span.start)))
    }

    /// [`Files::doc`] for a function whose name is at `span`; none for one
    /// a derive wrote, whose span is the annotation's.
    fn doc_named(&self, span: Span, name: &str) -> Vec<String> {
        let text = &self.map.file(span.file).text;
        if text.get(span.start as usize..span.end as usize) == Some(name) {
            self.doc(span)
        } else {
            Vec::new()
        }
    }
}

/// `path` relative to `root` (both as loaded), with `/`.
fn relative(path: &Path, root: Option<&Path>) -> String {
    let p = drop::normalize(path);
    let rel = match root {
        Some(r) => {
            let r = drop::normalize(r);
            if r == Path::new(".") {
                p.clone()
            } else {
                p.strip_prefix(&r)
                    .map(Path::to_path_buf)
                    .unwrap_or(p.clone())
            }
        }
        None => p.clone(),
    };
    rel.to_string_lossy().replace('\\', "/")
}

/// The first paragraph of a doc comment's lines (each starting with `#`):
/// up to the first empty comment line or code fence.
fn first_paragraph(lines: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for l in lines {
        let t = l.strip_prefix('#').unwrap_or(l);
        let t = t.strip_prefix(' ').unwrap_or(t).trim_end();
        if t.trim().is_empty() {
            if out.is_empty() {
                continue;
            }
            break;
        }
        if t.trim_start().starts_with("```") {
            break;
        }
        out.push(t.to_string());
    }
    out
}

/// Every named type in `ty`.
fn types_in(p: &Program, ty: Ty, out: &mut BTreeSet<TypeId>) {
    types_in_seen(p, ty, out, &mut BTreeSet::new());
}

/// [`types_in`], following each generic parameter's constraints once: a
/// constraint may name its own parameter (`forall T : Comparable(T)`).
fn types_in_seen(p: &Program, ty: Ty, out: &mut BTreeSet<TypeId>, seen: &mut BTreeSet<u32>) {
    match ty {
        Ty::Named(t) => {
            out.insert(p.ty(t).variant_of.map_or(t, |(e, _)| e));
        }
        Ty::App(a) => {
            let (t, args) = &p.apps[a.0 as usize];
            out.insert(*t);
            for x in args {
                types_in_seen(p, *x, out, seen);
            }
        }
        Ty::Union(u) => {
            for x in &p.unions[u.0 as usize] {
                types_in_seen(p, *x, out, seen);
            }
        }
        Ty::Proc(x) => {
            for t in p.procs[x.0 as usize].types() {
                types_in_seen(p, *t, out, seen);
            }
        }
        Ty::Param(x) => {
            if seen.insert(x.0) {
                for c in &p.params[x.0 as usize].constraints {
                    types_in_seen(p, *c, out, seen);
                }
            }
        }
        Ty::Error | Ty::Never | Ty::Int(_) => {}
    }
}

fn func_types(p: &Program, f: FuncId, out: &mut BTreeSet<TypeId>) {
    let f = p.func(f);
    for a in &f.params {
        types_in(p, a.ty, out);
    }
    types_in(p, f.ret, out);
    if let Some(b) = &f.block {
        for t in &b.params {
            types_in(p, *t, out);
        }
        types_in(p, b.ret, out);
    }
    for t in &f.type_params {
        for c in &p.params[t.0 as usize].constraints {
            types_in(p, *c, out);
        }
    }
}

/// Whether a module is an interface: it has an abstract method.
fn is_interface(p: &Program, t: TypeId) -> bool {
    let td = p.ty(t);
    td.kind == TypeKind::Module
        && td
            .methods
            .values()
            .chain(td.class_methods.values())
            .flatten()
            .any(|f| matches!(p.func(*f).body, FuncBody::Abstract))
}

/// The declarations of drop `d` (only those in `file`, if given) a file
/// can use: public ones, and with `private`, drop-private top-level ones.
fn declarations(
    p: &Program,
    files: &Files,
    facts: &AstFacts,
    d: usize,
    file: Option<FileId>,
    private: bool,
    used: &mut BTreeSet<TypeId>,
) -> Vec<Decl> {
    let mut out = Vec::new();
    let at = |span: Span| (files.rel(span.file), files.line(span), files.order(span));
    for c in doc::constant_ids(p, d, file, private) {
        let c = &p.consts[c.0 as usize];
        types_in(p, c.ty, used);
        let (f, line, order) = at(c.span);
        let vis = if c.private { "private " } else { "" };
        out.push(Decl {
            kind: "constant",
            name: const_name(p, c),
            signature: format!("{vis}{} : {}", const_name(p, c), p.ty_name_from(c.ty, ME)),
            keeps_block: None,
            contracts: Vec::new(),
            touches: Touch::NotFunction,
            doc: files.doc(c.span),
            file: f,
            line,
            members: Vec::new(),
            order,
        });
    }
    for (name, ty, is_private, span) in &facts.aliases {
        if file.is_some_and(|f| span.file != f)
            || files.by_id.get(&span.file).is_none_or(|x| x.0 != d)
            || (*is_private && !private)
        {
            continue;
        }
        let (f, line, order) = at(*span);
        let kw = if *is_private {
            "private alias"
        } else {
            "alias"
        };
        out.push(Decl {
            kind: "alias",
            name: name.clone(),
            signature: format!("{kw} {name} = {ty}"),
            keeps_block: None,
            contracts: Vec::new(),
            touches: Touch::NotFunction,
            doc: files.doc(*span),
            file: f,
            line,
            members: Vec::new(),
            order,
        });
    }
    for t in doc::types_in(p, d, file, private) {
        let td = p.ty(t);
        let is_private = td.private || facts.private_types.contains(&(td.span.file, td.span.start));
        if is_private && !private {
            continue;
        }
        let mut header = doc::type_header(p, t, ME);
        let kind = match td.kind {
            TypeKind::Enum => "enum",
            TypeKind::Module if is_interface(p, t) => "interface",
            TypeKind::Module => "module",
            _ if td.class => {
                let rest = header.strip_prefix("struct ").unwrap_or(&header);
                let kw = if td.is_abstract {
                    "abstract class"
                } else {
                    "class"
                };
                header = format!("{kw} {rest}");
                if let Some(parent) = td.parent {
                    header.push_str(&format!(" < {}", doc::type_name(p, parent, ME)));
                    used.insert(parent);
                }
                "class"
            }
            _ => "struct",
        };
        if is_private {
            header = format!("private {header}");
        }
        for x in &td.params {
            for c in &p.params[x.0 as usize].constraints {
                types_in(p, *c, used);
            }
        }
        let mut members = Vec::new();
        let member = |kind: &'static str, name: &str, signature: String, span: Span| {
            let (f, line, order) = at(span);
            let doc = if matches!(kind, "include" | "new") {
                Vec::new()
            } else {
                files.doc(span)
            };
            Decl {
                kind,
                name: name.to_string(),
                signature,
                keeps_block: None,
                contracts: Vec::new(),
                touches: match kind {
                    "getter" | "setter" | "property" | "new" => Touch::Known(0),
                    _ => Touch::NotFunction,
                },
                doc,
                file: f,
                line,
                members: Vec::new(),
                order,
            }
        };
        for i in &td.includes {
            types_in(p, *i, used);
            let name = p.ty_name_from(*i, ME);
            members.push(member("include", &name, format!("include {name}"), td.span));
        }
        for v in &td.variants {
            let vd = p.ty(*v);
            for f in &vd.fields {
                types_in(p, f.ty, used);
            }
            let short = vd.name.rsplit("::").next().unwrap_or(&vd.name).to_string();
            members.push(member("variant", &short, doc::variant(p, *v, ME), vd.span));
        }
        for f in &td.fields {
            if let Some(a) = f.accessor {
                if f.accessor_drop && !private {
                    continue;
                }
                types_in(p, f.ty, used);
                let kw = doc::accessor(a);
                let vis = if f.accessor_drop {
                    "private(drop) "
                } else {
                    ""
                };
                members.push(member(
                    kw,
                    &f.name,
                    format!("{vis}{kw} {} : {}", f.name, p.ty_name_from(f.ty, ME)),
                    f.span,
                ));
            }
        }
        if let Some(c) = doc::constructor_in(p, t, ME, private) {
            for f in &td.fields {
                types_in(p, f.ty, used);
            }
            let mut d = member("new", "new", c, td.span);
            d.keeps_block = doc::constructor_id(p, t).and_then(|f| doc::keeps_block(p, f));
            if let Some(f) = doc::constructor_id(p, t) {
                d.touches = files.touch(p, f);
            }
            members.push(d);
        }
        for m in doc::method_ids_in(p, t, private) {
            func_types(p, m, used);
            let f = p.func(m);
            let kind = match (&f.body, f.owner) {
                (FuncBody::Abstract, _) => "abstract_method",
                (_, Owner::Class(_)) => "class_method",
                _ => "method",
            };
            let mut sig = doc::signature(p, f, ME);
            if f.private_drop {
                sig = format!("private(drop) {sig}");
            }
            let mut d = member(kind, &f.name, sig, f.span);
            d.doc = files.doc_named(f.span, &f.name);
            d.keeps_block = doc::keeps_block(p, m);
            d.contracts = doc::clauses(p, m);
            d.touches = files.touch(p, m);
            members.push(d);
        }
        let (f, line, order) = at(td.span);
        out.push(Decl {
            kind,
            name: doc::type_name(p, t, ME),
            signature: header,
            keeps_block: None,
            contracts: doc::invariants(p, t),
            touches: Touch::NotFunction,
            doc: files.doc(td.span),
            file: f,
            line,
            members,
            order,
        });
    }
    for id in doc::free_function_ids(p, d, file, private) {
        func_types(p, id, used);
        let f = p.func(id);
        let mut sig = doc::signature(p, f, ME);
        if f.drop != 0 && Some(f.drop) != p.core_drop {
            // Called as `Lib.make(...)` from another drop.
            let ns = &p.namespaces[f.drop];
            sig = sig.replacen("def ", &format!("def {ns}."), 1);
        }
        if f.private {
            sig = format!("private {sig}");
        }
        let (file, line, order) = at(f.span);
        out.push(Decl {
            kind: "function",
            name: f.name.clone(),
            signature: sig,
            keeps_block: doc::keeps_block(p, id),
            contracts: doc::clauses(p, id),
            touches: files.touch(p, id),
            doc: files.doc_named(f.span, &f.name),
            file,
            line,
            members: Vec::new(),
            order,
        });
    }
    out.sort_by_key(|d| d.order);
    out
}

/// The errors among `diags` in `in_files`: how many, and the first.
fn errors(
    diags: &[Diagnostic],
    files: &Files,
    in_files: &BTreeSet<FileId>,
) -> (usize, Option<FirstError>) {
    let mine: Vec<&Diagnostic> = diags
        .iter()
        .filter(|d| {
            d.severity() == Severity::Error && d.span.is_some_and(|s| in_files.contains(&s.file))
        })
        .collect();
    let first = mine
        .iter()
        .min_by_key(|d| {
            let s = d.span.expect("filtered");
            (files.order(s), s.end)
        })
        .map(|d| first_error(d, files));
    (mine.len(), first)
}

fn first_error(d: &Diagnostic, files: &Files) -> FirstError {
    let (file, line, col) = match d.span {
        Some(s) => {
            let lc = files.map.file(s.file).line_col(s.start);
            (files.rel(s.file), lc.line, lc.col)
        }
        None => (String::new(), 0, 0),
    };
    FirstError {
        code: d.code.id,
        file,
        line,
        col,
        message: d.message.clone(),
    }
}

/// The drop folder and entry file for `rain context` without a file, or
/// with a folder.
fn entry_of(dir: &Path) -> Result<PathBuf, String> {
    let manifest = drop::find_manifest(dir)
        .ok_or_else(|| "no rain.yml here or above; pass a .rn file".to_string())?;
    let root = manifest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let text = std::fs::read_to_string(&manifest).map_err(|e| {
        format!(
            "can't read `{}`: {}",
            manifest.display(),
            drop::io_reason(&e)
        )
    })?;
    let mut map = SourceMap::new();
    let id = map.add("rain.yml", text);
    let name = crate::manifest::parse(&map, id)
        .map(|m| m.name)
        .map_err(|_| "rain.yml has errors; `rain check` shows them".to_string())?;
    for candidate in [
        root.join("src/main.rn"),
        root.join(format!("src/{name}.rn")),
    ] {
        if candidate.is_file() {
            return Ok(drop::normalize(&candidate));
        }
    }
    Err(format!("drop `{name}` has no entry file; pass a .rn file"))
}

/// Runs the checker for signatures only. If it fails (a compiler bug,
/// perhaps on a tree the parser gave up on), runs it again with the files
/// that don't parse reduced to their requires.
fn check(project: &mut drop::Project) -> (Option<Program>, drop::Drop) {
    let (core, core_diags) = crate::timed("core", || crate::core::load(&mut project.map));
    project.diagnostics.extend(core_diags);
    let program = check_with(project, &core);
    (program, core)
}

fn check_with(project: &mut drop::Project, core: &drop::Drop) -> Option<Program> {
    for attempt in 0..2 {
        if attempt == 1 {
            let broken: BTreeSet<FileId> = project
                .diagnostics
                .iter()
                .filter(|d| d.code.id.starts_with("E01"))
                .filter_map(|d| d.span.map(|s| s.file))
                .collect();
            if broken.is_empty() {
                return None;
            }
            eprintln!("note: the checker failed; trying again without the files that don't parse");
            for d in &mut project.drops {
                for f in &mut d.files {
                    if broken.contains(&f.id) {
                        let items = f
                            .ast
                            .items
                            .iter()
                            .filter(|i| matches!(i.kind, AK::Require { .. }))
                            .cloned()
                            .collect();
                        f.ast = std::rc::Rc::new(ast::File {
                            items,
                            comments: f.ast.comments.clone(),
                        });
                    }
                }
            }
        }
        let input = crate::hir_input(project, core);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rain_hir::check_timed(&input, Some(&mut SignaturesOnly))
        }));
        if let Ok((program, diags, times)) = result {
            for (name, d) in times {
                crate::timing(name, d);
            }
            project.diagnostics.extend(diags);
            return Some(program);
        }
    }
    None
}

/// The context of `path` (a .rn file, a drop folder, or the current drop):
/// the text to print, and whether anything could be collected. `Err` when
/// the file can't be read.
pub fn context(path: Option<&Path>, o: &Options) -> Result<(String, bool), String> {
    let file = match path {
        Some(p) if p.extension().is_some_and(|e| e == "rn") => p.to_path_buf(),
        Some(p) => entry_of(p)?,
        None => entry_of(Path::new("."))?,
    };
    if let Err(e) = std::fs::read_to_string(&file) {
        return Err(format!(
            "can't read `{}`: {}",
            file.display(),
            drop::io_reason(&e)
        ));
    }
    let ContextLoad {
        mut project,
        entry,
        requires,
        roots,
    } = crate::timed("load", || drop::load_context(&file));
    let Some(entry) = entry else {
        // The file was readable, so its drop's rain.yml stopped the load.
        return Err(rain_diagnostics::render::human(
            &project.map,
            &project.diagnostics,
        ));
    };
    let (program, core) = crate::timed("signatures", || check(&mut project));
    let single_root = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut all: Vec<&drop::Drop> = project.drops.iter().collect();
    all.push(&core);
    let mut files = Files::new(&project.map, &all, &roots, &single_root);
    files.stored = crate::timed("touches", || crate::touches::Stored::load(&project));
    let mut sections = Vec::new();
    let mut collected = false;
    if let Some(p) = &program {
        files.keys = p.func_keys();
        sections = build_sections(p, &project, &files, &requires, &roots, o.prelude);
        collected = sections.iter().any(|s| s.kind != "unresolved");
    } else {
        for r in &requires {
            sections.push(unresolved(
                r,
                &project,
                &files,
                "not collected: the checker failed",
            ));
        }
    }
    if requires.is_empty() && program.is_some() {
        collected = true;
    }
    let main = &project.drops[0];
    let file_rel = files.rel(entry);
    let (file_errors, file_first) = errors(&project.diagnostics, &files, &BTreeSet::from([entry]));
    let mut pre = format!("# rain context: {file_rel} in drop {}\n", main.name);
    if let Some(m) = &main.manifest {
        let caps: Vec<&str> = m.capabilities.iter().map(|c| c.name()).collect();
        pre.push_str(&format!(
            "# {}'s rain.yml lists capabilities: {}\n",
            main.name,
            if caps.is_empty() {
                "none".to_string()
            } else {
                caps.join(", ")
            }
        ));
    }
    if let Some(e) = &file_first {
        pre.push_str(&format!(
            "# this file has {file_errors} error{} (first: {} at {}:{}:{}); its requires were read anyway\n",
            if file_errors == 1 { "" } else { "s" },
            e.code,
            e.file,
            e.line,
            e.col
        ));
    }
    if requires.is_empty() {
        pre.push_str("# it requires nothing\n");
    }
    if !o.prelude {
        pre.push_str("# the core prelude (String, Array, Hash, Int64, ...) isn't listed; --prelude adds it\n");
    }
    pre.push_str(&touches_header(&files.stored));
    // The budget: docs from the last section back, then whole sections.
    let total = |sections: &[Section]| -> usize {
        tokens(pre.len() + sections.iter().map(|s| s.text().len() + 1).sum::<usize>())
    };
    let mut over = false;
    if let Some(b) = o.budget {
        for i in (0..sections.len()).rev() {
            if total(&sections) <= b {
                break;
            }
            if !sections[i].decls.is_empty() && sections[i].decls.iter().any(has_doc) {
                sections[i].docs_cut = true;
            }
        }
        for i in (0..sections.len()).rev() {
            if total(&sections) <= b {
                break;
            }
            if sections[i].kind != "unresolved" {
                sections[i].collapsed = true;
            }
        }
        over = total(&sections) > b;
    }
    let used = total(&sections);
    let docs_cut: Vec<&str> = sections
        .iter()
        .filter(|s| s.docs_cut)
        .map(|s| s.require.as_str())
        .collect();
    let collapsed: Vec<&str> = sections
        .iter()
        .filter(|s| s.collapsed)
        .map(|s| s.require.as_str())
        .collect();
    if o.json {
        let v = json!({
            "version": 1,
            "file": file_rel,
            "drop": main.name,
            "capabilities": main.manifest.as_ref().map(|m| m.capabilities.iter().map(|c| c.name()).collect::<Vec<_>>()),
            "file_errors": {
                "count": file_errors,
                "first": file_first.as_ref().map(error_json),
            },
            "prelude": o.prelude,
            "touches": {
                "from": "the last clean rain check",
                "known": files.stored.unknown.is_none(),
                "why_not": files.stored.unknown,
                "changed": files.stored.changed,
            },
            "tokens": {
                "estimate": "bytes / 4 of the human output",
                "total": used,
                "budget": o.budget,
                "over_budget": over,
            },
            "cut": {
                "docs": docs_cut,
                "collapsed": collapsed,
            },
            "sections": sections.iter().map(section_json).collect::<Vec<_>>(),
        });
        return Ok((format!("{v}\n"), collected));
    }
    let mut out = pre;
    for s in &sections {
        out.push('\n');
        out.push_str(&s.text());
    }
    out.push('\n');
    if over {
        out.push_str(&format!(
            "# note: naming every require takes ~{used} tokens, over the budget of {}\n",
            o.budget.unwrap_or(0)
        ));
    }
    let cut = if docs_cut.is_empty() && collapsed.is_empty() {
        "nothing".to_string()
    } else {
        let mut parts = Vec::new();
        if !docs_cut.is_empty() {
            parts.push(format!(
                "docs of {}",
                docs_cut
                    .iter()
                    .map(|r| quote(r))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !collapsed.is_empty() {
            parts.push(format!(
                "collapsed {}",
                collapsed
                    .iter()
                    .map(|r| quote(r))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        parts.join("; ")
    };
    out.push_str(&format!(
        "# ~{used} tokens (bytes / 4); budget {}; cut: {cut}\n",
        o.budget.map_or("none".to_string(), |b| b.to_string())
    ));
    Ok((out, collected))
}

fn has_doc(d: &Decl) -> bool {
    !d.doc.is_empty() || d.members.iter().any(has_doc)
}

fn error_json(e: &FirstError) -> Value {
    json!({ "code": e.code, "file": e.file, "line": e.line, "col": e.col, "message": e.message })
}

fn section_json(s: &Section) -> Value {
    json!({
        "require": s.require,
        "kind": s.kind,
        "name": s.name,
        "source": s.source,
        "capabilities": s.caps,
        "errors": {
            "count": s.error_count,
            "first": s.first_error.as_ref().map(error_json),
        },
        "indirect_types": s.indirect.iter().map(|(t, f)| json!({ "type": t, "from": f })).collect::<Vec<_>>(),
        "declaration_count": s.decls.len(),
        "tokens": s.full_tokens(),
        "docs_cut": s.docs_cut,
        "collapsed": s.collapsed,
        "declarations": if s.collapsed {
            Vec::new()
        } else {
            s.decls.iter().map(|d| decl_json(d, !s.docs_cut)).collect::<Vec<_>>()
        },
    })
}

fn unresolved(r: &ContextRequire, project: &drop::Project, files: &Files, why: &str) -> Section {
    let d = project
        .diagnostics
        .iter()
        .find(|d| d.severity() == Severity::Error && d.span == Some(r.span));
    Section {
        require: r.text.clone(),
        kind: "unresolved",
        name: r.text.clone(),
        source_text: why.to_string(),
        source: Value::Null,
        caps_text: None,
        caps: Value::Null,
        error_count: usize::from(d.is_some()),
        first_error: d.map(|d| first_error(d, files)),
        indirect: Vec::new(),
        decls: Vec::new(),
        docs_cut: false,
        collapsed: false,
    }
}

fn build_sections(
    p: &Program,
    project: &drop::Project,
    files: &Files,
    requires: &[ContextRequire],
    roots: &[(String, PathBuf)],
    prelude: bool,
) -> Vec<Section> {
    let main = &project.drops[0];
    let drop_index = |name: &str| p.drops.iter().position(|d| d == name);
    // What the file requires directly, to tell indirect types apart.
    let mut direct_drops: BTreeSet<usize> = BTreeSet::new();
    let mut direct_files: BTreeSet<FileId> = BTreeSet::new();
    let file_id = |path: &Path| main.files.iter().find(|f| f.path == *path).map(|f| f.id);
    for r in requires {
        match &r.target {
            Some(RequireTarget::Drop(n) | RequireTarget::Std(n)) => {
                direct_drops.extend(drop_index(n));
            }
            Some(RequireTarget::File(path)) => direct_files.extend(file_id(path)),
            None => {}
        }
    }
    let lock = roots
        .iter()
        .find(|(n, _)| *n == main.name)
        .and_then(|(_, r)| crate::lock::Lock::read(r).ok());
    let mut facts = AstFacts::default();
    for (di, d) in project.drops.iter().enumerate() {
        let prefix = if di == 0 {
            String::new()
        } else {
            format!("{}::", d.namespace)
        };
        for f in &d.files {
            ast_facts(&project.map, f, &prefix, &mut facts);
        }
    }
    let from = |t: TypeId| -> String {
        let td = p.ty(t);
        if td.drop == 0 {
            files.rel(td.span.file)
        } else if project.drops.get(td.drop).is_some_and(|d| d.std) {
            format!("std/{}", p.drops[td.drop])
        } else {
            format!("drop {}", p.drops[td.drop])
        }
    };
    let indirect =
        |used: BTreeSet<TypeId>, own: &dyn Fn(TypeId) -> bool| -> Vec<(String, String)> {
            let mut out: Vec<(String, String)> = used
                .into_iter()
                .filter(|&t| {
                    let td = p.ty(t);
                    Some(td.drop) != p.core_drop
                        && !own(t)
                        && !matches!(td.kind, TypeKind::Primitive(_))
                        && if td.drop == 0 {
                            !direct_files.contains(&td.span.file)
                        } else {
                            !direct_drops.contains(&td.drop)
                        }
                })
                .map(|t| (doc::type_name(p, t, ME), from(t)))
                .collect();
            out.sort();
            out.dedup();
            out
        };
    let mut sections = Vec::new();
    for r in requires {
        let Some(target) = &r.target else {
            sections.push(unresolved(r, project, files, "not loaded"));
            continue;
        };
        let mut used = BTreeSet::new();
        match target {
            RequireTarget::File(path) => {
                let Some(fid) = file_id(path) else {
                    sections.push(unresolved(r, project, files, "not loaded"));
                    continue;
                };
                let decls = declarations(p, files, &facts, 0, Some(fid), true, &mut used);
                let (n, first) = errors(&project.diagnostics, files, &BTreeSet::from([fid]));
                let rel = files.rel(fid);
                sections.push(Section {
                    require: r.text.clone(),
                    kind: "file",
                    name: rel.clone(),
                    source_text: format!("{rel} in this drop"),
                    source: json!({ "file": rel }),
                    caps_text: None,
                    caps: Value::Null,
                    error_count: n,
                    first_error: first,
                    indirect: indirect(used, &|t| p.ty(t).span.file == fid),
                    decls,
                    docs_cut: false,
                    collapsed: false,
                });
            }
            RequireTarget::Drop(name) | RequireTarget::Std(name) => {
                let Some(d) = drop_index(name) else {
                    sections.push(unresolved(r, project, files, "not loaded"));
                    continue;
                };
                let pd = &project.drops[d];
                let decls = declarations(p, files, &facts, d, None, false, &mut used);
                let in_files: BTreeSet<FileId> = pd.files.iter().map(|f| f.id).collect();
                let (n, first) = errors(&project.diagnostics, files, &in_files);
                let std = matches!(target, RequireTarget::Std(_));
                let (source_text, source, caps_text, caps) = if std {
                    let c_calls = crate::caps::STD_C_DROPS
                        .iter()
                        .find(|(n, _)| n == name)
                        .map(|(_, c)| c.map_or("nothing", |c| c.name()));
                    let note = match c_calls {
                        Some(c) => format!(
                            "none to grant (a standard drop: what it uses counts as this drop's use; its C calls count as {c}; `rain audit` lists uses)"
                        ),
                        None => "none to grant (a standard drop: what it uses counts as this drop's use; `rain audit` lists uses)".to_string(),
                    };
                    (
                        format!("std/{name}, a standard drop"),
                        json!({ "std": name }),
                        Some(note),
                        json!({ "listed": [], "granted": Value::Null, "standard": true }),
                    )
                } else {
                    let dep = main
                        .manifest
                        .as_ref()
                        .and_then(|m| m.dependencies.iter().find(|x| x.name == *name));
                    let (text, source) = match dep.map(|x| &x.source) {
                        Some(crate::manifest::Source::Path(path)) => (
                            format!("drop {name}, path {path}"),
                            json!({ "drop": name, "path": path }),
                        ),
                        Some(crate::manifest::Source::Git { url, pin }) => {
                            let pin = crate::lock::pin_text(pin);
                            let commit = lock
                                .as_ref()
                                .and_then(|l| l.entries.get(name.as_str()))
                                .and_then(|e| e.commit.clone());
                            let mut t = format!("drop {name}, git {url}");
                            if let Some(pn) = &pin {
                                t.push_str(&format!(" {pn}"));
                            }
                            if let Some(c) = &commit {
                                t.push_str(&format!(", commit {}", &c[..c.len().min(12)]));
                            }
                            (
                                t,
                                json!({ "drop": name, "git": url, "pin": pin, "commit": commit }),
                            )
                        }
                        None => (format!("drop {name}"), json!({ "drop": name })),
                    };
                    let listed: Vec<&str> = pd
                        .manifest
                        .as_ref()
                        .map(|m| m.capabilities.iter().map(|c| c.name()).collect())
                        .unwrap_or_default();
                    let granted: Option<Vec<&str>> =
                        dep.map(|x| x.capabilities.iter().map(|c| c.name()).collect());
                    let list = |v: &[&str]| {
                        if v.is_empty() {
                            "none".to_string()
                        } else {
                            v.join(", ")
                        }
                    };
                    let mut ct = format!("{name}'s rain.yml lists {}", list(&listed));
                    if let Some(g) = &granted {
                        ct.push_str(&format!("; {} grants it {}", main.name, list(g)));
                    }
                    (
                        text,
                        source,
                        Some(ct),
                        json!({ "listed": listed, "granted": granted, "standard": false }),
                    )
                };
                sections.push(Section {
                    require: r.text.clone(),
                    kind: if std { "std" } else { "drop" },
                    name: if std {
                        format!("std/{name}")
                    } else {
                        name.clone()
                    },
                    source_text,
                    source,
                    caps_text,
                    caps,
                    error_count: n,
                    first_error: first,
                    indirect: indirect(used, &|t| p.ty(t).drop == d),
                    decls,
                    docs_cut: false,
                    collapsed: false,
                });
            }
        }
    }
    if let (true, Some(c)) = (prelude, p.core_drop) {
        let mut used = BTreeSet::new();
        let decls = declarations(p, files, &facts, c, None, false, &mut used);
        sections.push(Section {
            require: "core".to_string(),
            kind: "prelude",
            name: "core".to_string(),
            source_text: "the core prelude, which every file sees without a require".to_string(),
            source: json!({ "core": true }),
            caps_text: None,
            caps: Value::Null,
            error_count: 0,
            first_error: None,
            indirect: Vec::new(),
            decls,
            docs_cut: false,
            collapsed: false,
        });
    }
    sections
}
