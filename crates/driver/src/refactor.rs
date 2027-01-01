//! References found by the checker, for `rain edit`'s refactoring ops
//! (docs/edit.md): `rename`; signature changes and moves use the same
//! call sites. A reference is a call of a function by its id, a use of a
//! constant, or a type's name as the checker resolved it
//! ([`rain_hir::Names`]), never a text search; the lexer then finds the
//! name's token inside the call.

use crate::drop;
use rain_diagnostics::{FileId, SourceMap, Span};
use rain_hir::{
    Declared, DeclaredKind, ExprKind, FuncBody, FuncId, NameUse, Names, Owner, Program, TypeId,
};
use rain_syntax::lexer::{LexPart, Tok, Token};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The drop at `root` with its tests, checked without the cache.
pub(crate) struct Checked {
    pub project: drop::Project,
    pub program: Program,
    /// What each type name in the source means.
    pub names: Names,
    /// The drop's folder, symlinks resolved.
    pub base: PathBuf,
}

/// Checks the drop at `root` and its `test/` files; an error when it
/// doesn't check (references can't be trusted then).
pub(crate) fn check(root: &Path, what: &str) -> Result<Checked, String> {
    let mut project = drop::load_tests(root);
    let program = crate::type_check_names(&mut project);
    let errors =
        rain_diagnostics::render::count(&project.diagnostics, rain_diagnostics::Severity::Error);
    match program {
        Some((program, names)) if errors == 0 => Ok(Checked {
            project,
            program,
            names,
            base: std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()),
        }),
        _ => {
            // Named here: `rain check` doesn't read `test/`, so it may not
            // show them.
            let shown: Vec<String> = project
                .diagnostics
                .iter()
                .filter(|d| d.severity() == rain_diagnostics::Severity::Error)
                .take(3)
                .map(|d| match d.span {
                    Some(s) => {
                        let f = project.map.file(s.file);
                        let line = f.line_col(s.start).line;
                        format!("{} {}:{line}: {}", d.code.id, f.name, d.message)
                    }
                    None => format!("{} {}", d.code.id, d.message),
                })
                .collect();
            Err(format!(
                "{what} needs the drop and its tests to check without errors first (the checker finds its references); {errors} error{} now: {}{}",
                if errors == 1 { "" } else { "s" },
                shown.join("; "),
                if errors > shown.len() { "; ..." } else { "" }
            ))
        }
    }
}

impl Checked {
    /// A file of the source map as a path, if it's in the drop's folder
    /// (not the standard library, not another drop outside it).
    pub fn own_file(&self, id: FileId) -> Option<PathBuf> {
        let name = &self.project.map.file(id).name;
        if name.starts_with("std/") {
            return None;
        }
        let real = std::fs::canonicalize(name).ok()?;
        real.starts_with(&self.base).then_some(real)
    }

    /// The drop's own `.rn` files that were checked.
    fn own_sources(&self) -> BTreeSet<FileId> {
        self.project
            .drops
            .iter()
            .filter(|d| !d.std)
            .flat_map(|d| d.files.iter().map(|f| f.id))
            .filter(|id| {
                self.own_file(*id).is_some() && self.project.map.file(*id).name.ends_with(".rn")
            })
            .collect()
    }

    /// Where a span is, for answers: `{file, line, col}`, the file
    /// relative to the drop's folder.
    pub fn place(&self, s: Span) -> Value {
        let f = self.project.map.file(s.file);
        let lc = f.line_col(s.start);
        let file = std::fs::canonicalize(&f.name)
            .ok()
            .and_then(|r| {
                r.strip_prefix(&self.base)
                    .ok()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
            })
            // Empty for a file that's a program of its own (it's the base).
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| f.name.clone());
        json!({"file": file, "line": lc.line, "col": lc.col})
    }

    /// The function a key names (`Cart#total/0`, `shop|tax_for/1`) in a
    /// drop of the program that isn't the standard library.
    pub fn func(&self, key: &str) -> Option<FuncId> {
        let local = crate::edit::local_key(key);
        let keys = self.program.func_keys();
        keys.iter().enumerate().find_map(|(i, k)| {
            let f = self.program.func(FuncId(i as u32));
            let ours = !self.project.drops.get(f.drop).is_some_and(|d| d.std);
            (ours && crate::edit::local_key(k) == local).then_some(FuncId(i as u32))
        })
    }

    /// The constant a key names (`LIMIT`, `Geo::LIMIT`).
    pub fn constant(&self, key: &str) -> Option<usize> {
        let local = crate::edit::local_key(key);
        self.program.consts.iter().position(|c| {
            !c.hidden && c.name == local && !self.project.drops.get(c.drop).is_some_and(|d| d.std)
        })
    }

    /// Types `t` inherits from or includes, `t` itself first.
    fn ancestors(&self, t: TypeId) -> Vec<TypeId> {
        let p = &self.program;
        let mut out = vec![t];
        let mut i = 0;
        while i < out.len() {
            let td = p.ty(out[i]);
            let mut next: Vec<TypeId> = td.parent.into_iter().collect();
            next.extend(
                td.includes
                    .iter()
                    .filter_map(|ty| p.head(*ty).map(|(h, _)| h)),
            );
            for n in next {
                if !out.contains(&n) {
                    out.push(n);
                }
            }
            i += 1;
        }
        out
    }

    /// A method and every method it overrides or that overrides it
    /// (through parent classes and included modules), with its name and
    /// arity: what dispatch treats as one method, renamed together.
    pub fn family(&self, f: FuncId) -> BTreeSet<FuncId> {
        let p = &self.program;
        let fd = p.func(f);
        let mut out = BTreeSet::from([f]);
        let Owner::Instance(_) = fd.owner else {
            return out;
        };
        let same = |g: FuncId| {
            let gd = p.func(g);
            gd.name == fd.name
                && gd.params.len() == fd.params.len()
                && matches!(gd.owner, Owner::Instance(_))
        };
        loop {
            let mut grew = false;
            let owners: Vec<TypeId> = out
                .iter()
                .filter_map(|g| match p.func(*g).owner {
                    Owner::Instance(t) => Some(t),
                    _ => None,
                })
                .collect();
            for i in 0..p.funcs.len() {
                let g = FuncId(i as u32);
                if out.contains(&g) || !same(g) {
                    continue;
                }
                let Owner::Instance(gt) = p.func(g).owner else {
                    continue;
                };
                let related = owners
                    .iter()
                    .any(|&t| self.ancestors(t).contains(&gt) || self.ancestors(gt).contains(&t));
                if related {
                    out.insert(g);
                    grew = true;
                }
            }
            if !grew {
                return out;
            }
        }
    }

    /// Every call of one of `funcs` in the program's own code (not the
    /// standard library's), in source order.
    pub fn calls(&self, funcs: &BTreeSet<FuncId>) -> Vec<Call> {
        let mut out = Vec::new();
        self.walk(&mut |caller, e| {
            if let ExprKind::Call {
                func, recv, args, ..
            } = &e.kind
                && funcs.contains(func)
            {
                out.push(Call {
                    caller,
                    span: e.span,
                    recv: recv.as_ref().map(|r| r.span),
                    args: args.iter().map(|a| a.as_ref().map(|a| a.span)).collect(),
                });
            }
        });
        out.sort_by_key(|c| (c.span.file, c.span.start));
        out.dedup_by_key(|c| (c.span.file, c.span.start, c.span.end));
        out
    }

    /// Every use of constant `k` in the program's own code.
    pub fn const_uses(&self, k: usize) -> Vec<Span> {
        let mut out = Vec::new();
        self.walk(&mut |_, e| {
            if let ExprKind::Const(c) = &e.kind
                && c.0 as usize == k
            {
                out.push(e.span);
            }
        });
        out.sort_by_key(|s| (s.file, s.start));
        out.dedup();
        out
    }

    /// Visits every expression of the own drops' function bodies and
    /// constant values.
    fn walk(&self, visit: &mut dyn FnMut(Option<FuncId>, &rain_hir::Expr)) {
        fn go(
            f: Option<FuncId>,
            e: &rain_hir::Expr,
            visit: &mut dyn FnMut(Option<FuncId>, &rain_hir::Expr),
        ) {
            visit(f, e);
            for c in e.children() {
                go(f, c, visit);
            }
        }
        let p = &self.program;
        let ours = |d: usize| !self.project.drops.get(d).is_some_and(|d| d.std);
        for (i, f) in p.funcs.iter().enumerate() {
            if !ours(f.drop) {
                continue;
            }
            if let FuncBody::Code(body) = &f.body {
                go(Some(FuncId(i as u32)), &body.expr, visit);
            }
        }
        for c in &p.consts {
            if ours(c.drop)
                && let Some(v) = &c.value
            {
                go(None, v, visit);
            }
        }
    }
}

/// One call the checker resolved.
pub(crate) struct Call {
    /// The function it's in (`None` in a constant's value).
    pub caller: Option<FuncId>,
    /// The whole call.
    pub span: Span,
    /// Its receiver, when written.
    pub recv: Option<Span>,
    /// Its arguments in parameter order (`None`: the default).
    pub args: Vec<Option<Span>>,
}

/// A file's tokens, lexed once.
pub(crate) struct Tokens {
    by_file: BTreeMap<FileId, Vec<Token>>,
}

impl Tokens {
    pub fn new() -> Tokens {
        Tokens {
            by_file: BTreeMap::new(),
        }
    }

    /// A file's tokens, with those inside strings' `#{...}` in place, in
    /// source order.
    pub fn of(&mut self, map: &SourceMap, file: FileId) -> &[Token] {
        self.by_file.entry(file).or_insert_with(|| {
            let mut out = Vec::new();
            flatten(
                rain_syntax::lexer::lex(file, &map.file(file).text).tokens,
                &mut out,
            );
            out.sort_by_key(|t| t.span.start);
            out
        })
    }
}

/// Tokens with the ones inside interpolations added after their string.
fn flatten(tokens: Vec<Token>, out: &mut Vec<Token>) {
    for t in tokens {
        let parts = match &t.tok {
            Tok::Str(parts) | Tok::Heredoc { parts, .. } => parts.clone(),
            _ => Vec::new(),
        };
        out.push(t);
        for p in parts {
            if let LexPart::Interp(inner) = p {
                flatten(inner, out);
            }
        }
    }
}

/// Where a string's `#{...}` parts are (code, not text).
fn interpolations(t: &Token) -> Vec<(u32, u32)> {
    let parts = match &t.tok {
        Tok::Str(parts) | Tok::Heredoc { parts, .. } => parts,
        _ => return Vec::new(),
    };
    parts
        .iter()
        .filter_map(|p| match p {
            LexPart::Interp(inner) => {
                let start = inner.first()?.span.start;
                let end = inner.iter().map(|t| t.span.end).max()?;
                Some((start, end))
            }
            LexPart::Text(_) => None,
        })
        .collect()
}

/// Whether a token is the identifier or constant `name`.
pub(crate) fn is_name(t: &Token, name: &str) -> bool {
    matches!(&t.tok, Tok::Ident(n) | Tok::Const(n) if n == name)
}

/// The name's token in a call as written: right after the receiver and
/// its `.` (`cart.total`), at the call's start (`total(x)`), or after a
/// type's path and `.` (`Cart.new`). `None` when the call isn't written
/// with its name there (an operator, a `for` loop, a block shorthand).
pub(crate) fn name_in_call(
    map: &SourceMap,
    tokens: &mut Tokens,
    c: &Call,
    name: &str,
) -> Option<Span> {
    let text = &map.file(c.span.file).text;
    let toks = tokens.of(map, c.span.file);
    let inside = |s: &Span| s.start >= c.span.start && s.end <= c.span.end;
    let from = c
        .recv
        .filter(|r| inside(r) && r.end > c.span.start)
        .map_or(c.span.start, |r| r.end);
    let t = toks
        .iter()
        .find(|t| t.span.start >= from && t.span.end <= c.span.end && is_name(t, name))?;
    // Nothing but a path and `.` between where it may start and the name.
    let between = text.get(from as usize..t.span.start as usize)?;
    let ok = if c.recv.is_some_and(|r| inside(&r)) {
        let b = between.trim();
        b == "." || b == "&."
    } else {
        let b: String = between.chars().filter(|ch| !ch.is_whitespace()).collect();
        b.is_empty()
            || (b.ends_with('.')
                && b[..b.len() - 1].split("::").all(|seg| {
                    seg == "self"
                        || seg.chars().next().is_some_and(|ch| ch.is_ascii_uppercase())
                            && seg
                                .chars()
                                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                }))
    };
    // Not inside one of its arguments.
    let in_arg = c
        .args
        .iter()
        .flatten()
        .any(|a| t.span.start >= a.start && t.span.end <= a.end);
    (ok && !in_arg).then_some(t.span)
}

/// Mentions of `name` the checker doesn't see: in comments and string
/// literals of the drop's own files, as `{file, line, col, in}`.
pub(crate) fn mentions(c: &Checked, name: &str, skip: &BTreeSet<(FileId, u32)>) -> Vec<Value> {
    let word = |hay: &str,
                at: u32,
                file: FileId,
                out: &mut Vec<Value>,
                kind: &str,
                code: &[(u32, u32)]| {
        let bytes = hay.as_bytes();
        let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        let mut from = 0;
        while let Some(i) = hay[from..].find(name) {
            let s = from + i;
            let e = s + name.len();
            let before = s == 0 || !ident(bytes[s - 1]);
            let after =
                e >= bytes.len() || !(ident(bytes[e]) || bytes[e] == b'?' || bytes[e] == b'!');
            let pos = at + s as u32;
            let in_code = code.iter().any(|&(a, b)| pos >= a && pos < b);
            if before && after && !in_code && !skip.contains(&(file, pos)) {
                let mut v = c.place(Span::new(file, at as usize + s, at as usize + e));
                v["in"] = json!(kind);
                out.push(v);
            }
            from = e;
        }
    };
    let mut out = Vec::new();
    for id in c.own_sources() {
        let text = &c.project.map.file(id).text;
        let lexed = rain_syntax::lexer::lex(id, text);
        // A doc comment's ```rain example is code `rain test` runs, so one
        // that says the old name breaks: said apart from other comments.
        let (mut example, mut line) = (false, 0);
        for cm in &lexed.comments {
            let s = &text[cm.span.start as usize..cm.span.end as usize];
            let at = c.project.map.file(id).line_col(cm.span.start).line;
            example &= at == line + 1;
            line = at;
            let said = s.trim_start_matches('#').trim();
            if said.starts_with("```") {
                example = !example && said == "```rain";
            }
            let kind = if example {
                "doc example, which `rain test` runs"
            } else {
                "comment"
            };
            word(s, cm.span.start, id, &mut out, kind, &[]);
        }
        for t in &lexed.tokens {
            if matches!(t.tok, Tok::Str(_) | Tok::Heredoc { .. } | Tok::Symbol(_)) {
                let s = &text[t.span.start as usize..t.span.end as usize];
                word(s, t.span.start, id, &mut out, "string", &interpolations(t));
            }
        }
    }
    out
}

/// Uses of the name `name` in those of `files` the checker didn't read
/// (nothing the drop starts from requires them).
fn unread_mentions(c: &Checked, name: &str, files: &[PathBuf]) -> Vec<Value> {
    let read: BTreeSet<PathBuf> = c
        .own_sources()
        .into_iter()
        .filter_map(|id| c.own_file(id))
        .collect();
    let mut out = Vec::new();
    for f in files {
        let Ok(real) = std::fs::canonicalize(f) else {
            continue;
        };
        if read.contains(&real) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&real) else {
            continue;
        };
        let mut map = SourceMap::default();
        let id = map.add(real.to_string_lossy(), text);
        let shown = real
            .strip_prefix(&c.base)
            .unwrap_or(&real)
            .to_string_lossy()
            .replace('\\', "/");
        for t in Tokens::new().of(&map, id) {
            if is_name(t, name) {
                let lc = map.file(id).line_col(t.span.start);
                out.push(json!({"file": shown, "line": lc.line, "col": lc.col, "in": "file the checker doesn't read"}));
            }
        }
    }
    out
}

/// What a refactoring op changes: byte ranges of files to replace, the
/// files' texts as the checker read them (compared again under the lock),
/// and what it couldn't update.
pub(crate) struct Plan {
    /// (file, start, end, new text), the file's path with symlinks resolved.
    pub edits: Vec<(PathBuf, usize, usize, String)>,
    pub texts: BTreeMap<PathBuf, String>,
    /// References it couldn't update: `{file, line, col, in}`.
    pub left: Vec<Value>,
    /// Other definitions renamed with it (overriding methods).
    pub also: Vec<String>,
    /// How many references it updated (not counting definitions).
    pub references: usize,
    /// The definition's key afterwards.
    pub new_key: String,
    /// Parameters a signature change removed.
    pub removed: Vec<String>,
}

impl Plan {
    fn new() -> Plan {
        Plan {
            edits: Vec::new(),
            texts: BTreeMap::new(),
            left: Vec::new(),
            also: Vec::new(),
            references: 0,
            new_key: String::new(),
            removed: Vec::new(),
        }
    }

    /// Replaces `s` with `with`, or lists it as not updated when it isn't
    /// in the drop's own files.
    fn put(&mut self, c: &Checked, s: Span, with: &str) -> bool {
        match c.own_file(s.file) {
            Some(path) => {
                self.texts
                    .entry(path.clone())
                    .or_insert_with(|| c.project.map.file(s.file).text.clone());
                let e = (path, s.start as usize, s.end as usize, with.to_string());
                if !self.edits.contains(&e) {
                    self.edits.push(e);
                }
                true
            }
            None => {
                let mut v = c.place(s);
                v["in"] = json!("another drop");
                self.left.push(v);
                false
            }
        }
    }
}

/// Whether `name` is a function's name `rename` handles: a plain
/// identifier, maybe ending in `?` or `!` (not an operator or a setter).
fn func_name(name: &str) -> bool {
    let core = name.strip_suffix(['?', '!']).unwrap_or(name);
    core.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && core.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `name` is a constant's name.
fn const_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// A key with its last name changed: `Cart#total/0` to `Cart#sum/0`,
/// `Geo::LIMIT` to `Geo::MAX`.
fn renamed_key(key: &str, old: &str, to: &str) -> String {
    let key = crate::edit::local_key(key);
    let (head, tail) = match key.rfind('/') {
        Some(i) => (&key[..i], &key[i..]),
        None => (key, ""),
    };
    let prefix = head.strip_suffix(old).unwrap_or(head);
    format!("{prefix}{to}{tail}")
}

/// `rename`: the edits that rename the definition `key` to `to`, and
/// every reference the checker finds.
/// `files` are the drop's source files: what ones the checker didn't read
/// say is listed as not updated.
pub(crate) fn rename(c: &Checked, key: &str, to: &str, files: &[PathBuf]) -> Result<Plan, String> {
    let p = &c.program;
    let map = &c.project.map;
    let mut tokens = Tokens::new();
    let mut plan = Plan::new();
    let old: String;
    if let Some(f) = c.func(key) {
        let fd = p.func(f);
        old = fd.name.clone();
        if !func_name(&old) {
            return Err(format!(
                "`{key}` can't be renamed: only functions and methods with a plain name can (not operators or setters)"
            ));
        }
        if !func_name(to) {
            return Err(format!(
                "`{to}` isn't a function name: lowercase letters, digits and `_`, maybe ending in `?` or `!`"
            ));
        }
        if !matches!(fd.body, FuncBody::Code(_) | FuncBody::Abstract) {
            return Err(format!(
                "`{key}` is generated (a constructor, getter or setter): rename what declares it"
            ));
        }
        let family = c.family(f);
        let keys = p.func_keys();
        for g in &family {
            let gd = p.func(*g);
            if c.own_file(gd.file).is_none() {
                return Err(format!(
                    "`{key}` overrides or implements `{}`, which isn't in this drop, so it can't be renamed alone",
                    keys[g.0 as usize]
                ));
            }
            // Nothing there by the new name already.
            let clash = (0..p.funcs.len()).map(|i| FuncId(i as u32)).find(|h| {
                let hd = p.func(*h);
                hd.name == to && hd.owner == gd.owner && hd.params.len() == gd.params.len()
            });
            if let Some(h) = clash {
                return Err(format!(
                    "`{}` is defined already",
                    crate::edit::local_key(&keys[h.0 as usize])
                ));
            }
        }
        for g in &family {
            let gd = p.func(*g);
            let toks = tokens.of(map, gd.file);
            let Some(t) = toks
                .iter()
                .find(|t| t.span.start >= gd.span.start && is_name(t, &old))
                .filter(|t| t.span.end <= gd.span.end.max(t.span.end))
            else {
                return Err(format!(
                    "can't find `{old}` in `{}`'s definition",
                    crate::edit::local_key(&keys[g.0 as usize])
                ));
            };
            let span = t.span;
            plan.put(c, span, to);
            if *g != f {
                plan.also
                    .push(crate::edit::local_key(&keys[g.0 as usize]).to_string());
            }
        }
        for call in c.calls(&family) {
            match name_in_call(map, &mut tokens, &call, &old) {
                Some(s) => {
                    if plan.put(c, s, to) {
                        plan.references += 1;
                    }
                }
                None => {
                    let mut v = c.place(call.span);
                    v["in"] = json!(
                        "call not written with its name (an operator, a loop, a block shorthand)"
                    );
                    plan.left.push(v);
                }
            }
        }
    } else if let Some(k) = c.constant(key) {
        let cd = &p.consts[k];
        old = cd.name.rsplit("::").next().unwrap_or(&cd.name).to_string();
        if !const_name(to) {
            return Err(format!(
                "`{to}` isn't a constant's name: it starts with a capital letter"
            ));
        }
        let new_full = renamed_key(&cd.name, &old, to);
        if p.consts
            .iter()
            .any(|o| o.name == new_full && o.drop == cd.drop)
        {
            return Err(format!("`{new_full}` is defined already"));
        }
        let toks = tokens.of(map, cd.span.file);
        let Some(t) = toks
            .iter()
            .find(|t| t.span.start >= cd.span.start && is_name(t, &old))
        else {
            return Err(format!("can't find `{old}` in its definition"));
        };
        let span = t.span;
        plan.put(c, span, to);
        for u in c.const_uses(k) {
            let toks = tokens.of(map, u.file);
            let last = toks
                .iter()
                .rfind(|t| t.span.start >= u.start && t.span.end <= u.end && is_name(t, &old))
                .map(|t| t.span);
            match last {
                Some(s) => {
                    if plan.put(c, s, to) {
                        plan.references += 1;
                    }
                }
                None => {
                    let mut v = c.place(u);
                    v["in"] = json!("use not written with its name");
                    plan.left.push(v);
                }
            }
        }
    } else if let Some(d) = c.type_named(key)? {
        old = d.name.clone();
        rename_type(c, d, to, &mut tokens, &mut plan)?;
    } else {
        return Err(format!(
            "the checker has no function, method, constant or type `{key}` in this drop"
        ));
    }
    let skip: BTreeSet<(FileId, u32)> = BTreeSet::new();
    plan.left.extend(mentions(c, &old, &skip));
    plan.left.extend(unread_mentions(c, &old, files));
    plan.new_key = renamed_key(key, &old, to);
    Ok(plan)
}

// ---------------------------------------------------------------------------
// Types.

impl Checked {
    /// The type or alias a key names (`Cart`, `Geo::Point`) in a drop of the
    /// program that isn't the standard library.
    fn type_named(&self, key: &str) -> Result<Option<&Declared>, String> {
        let local = crate::edit::local_key(key);
        let hits: Vec<&Declared> = self
            .names
            .declared
            .iter()
            .filter(|d| {
                d.kind != DeclaredKind::Const
                    && !self.project.drops.get(d.drop).is_some_and(|p| p.std)
                    && self.own_file(d.at.file).is_some()
                    && format!("{}{}", self.local_scope(d.drop, &d.scope), d.name) == local
            })
            .collect();
        match hits.as_slice() {
            [] => Ok(None),
            [one] => Ok(Some(one)),
            [one, two, ..] => Err(format!(
                "`{key}` is declared in two drops here (at {} and {})",
                self.shown_place(one.at),
                self.shown_place(two.at)
            )),
        }
    }

    /// A namespace's prefix as its own drop writes it: another drop's names
    /// start with the drop's namespace (`Shop::Geo::`).
    fn local_scope<'a>(&self, drop: usize, scope: &'a str) -> &'a str {
        let p = &self.program;
        if p.main_drop == Some(drop) {
            return scope;
        }
        p.namespaces
            .get(drop)
            .and_then(|n| scope.strip_prefix(n.as_str()))
            .and_then(|s| s.strip_prefix("::"))
            .unwrap_or(scope)
    }

    /// `src/shop.rn:12`, for messages.
    fn shown_place(&self, s: Span) -> String {
        let v = self.place(s);
        format!("{}:{}", v["file"].as_str().unwrap_or(""), v["line"])
    }

    /// Whether the text at `s` is `name`.
    fn reads(&self, s: Span, name: &str) -> bool {
        self.project
            .map
            .file(s.file)
            .text
            .get(s.start as usize..s.end as usize)
            == Some(name)
    }
}

/// Renames type or alias `d`: its declarations and every name the checker
/// resolved to it. Refused when the new name would mean something else
/// somewhere, or take another name's place, since the check afterwards
/// might not notice.
fn rename_type(
    c: &Checked,
    d: &Declared,
    to: &str,
    tokens: &mut Tokens,
    plan: &mut Plan,
) -> Result<(), String> {
    let p = &c.program;
    let old = &d.name;
    let full = format!("{}{old}", d.scope);
    if d.kind == DeclaredKind::Variant {
        return Err(format!(
            "`{full}` is a member of an enum: those can't be renamed yet (only the enum itself), since its symbols and the text it's read from and written as would change too"
        ));
    }
    if !const_name(to) {
        return Err(format!(
            "`{to}` isn't a type's name: it starts with a capital letter"
        ));
    }
    let new_full = format!("{}{to}", c.local_scope(d.drop, &d.scope));
    if to == old {
        return Err(format!("it's called `{new_full}` already"));
    }
    // Nothing there by the new name already.
    let same_drop = |x: &&Declared| x.drop == d.drop && x.name == to;
    if let Some(x) = c
        .names
        .declared
        .iter()
        .filter(same_drop)
        .find(|x| x.scope == d.scope)
    {
        return Err(format!(
            "`{new_full}` is defined already, at {}",
            c.shown_place(x.at)
        ));
    }
    let top = c.local_scope(d.drop, &d.scope).is_empty();
    if top
        && c.names
            .declared
            .iter()
            .any(|x| Some(x.drop) == p.core_drop && x.scope.is_empty() && x.name == to)
    {
        return Err(format!(
            "`{to}` is a core type's name; pick another, such as `{}{to}`",
            p.namespaces.get(d.drop).map_or("My", String::as_str)
        ));
    }
    if let Some(x) = p
        .params
        .iter()
        .find(|x| x.name == to && c.own_file(x.span.file).is_some())
    {
        return Err(format!(
            "`{to}` is a type parameter's name at {}, which would hide the type there; pick another name",
            c.shown_place(x.span)
        ));
    }
    let uses: Vec<&NameUse> = c
        .names
        .uses
        .iter()
        .filter(|u| u.to == Some(d.at) && c.reads(u.at, old))
        .collect();
    // A name looked up from inside the type's namespace that finds
    // something further out by the new name now would find the type.
    if let Some(u) = c.names.uses.iter().find(|u| {
        u.first
            && !u.declares
            && u.drop == d.drop
            && c.reads(u.at, to)
            && u.scope.starts_with(&d.scope)
            && !c
                .names
                .declared
                .iter()
                .filter(same_drop)
                .any(|x| Some(x.at) == u.to && x.scope.len() > d.scope.len())
    }) {
        return Err(format!(
            "`{to}` at {} means something else, and would mean this type after the rename; pick another name",
            c.shown_place(u.at)
        ));
    }
    // And one of the type's uses, from inside a namespace with a name of
    // its own like the new one, would find that instead.
    for u in uses.iter().filter(|u| u.first && u.drop == d.drop) {
        if let Some(x) = c
            .names
            .declared
            .iter()
            .filter(same_drop)
            .find(|x| x.scope.len() > d.scope.len() && u.scope.starts_with(&x.scope))
        {
            return Err(format!(
                "`{old}` at {} would mean `{}{to}` after the rename; pick another name",
                c.shown_place(u.at),
                c.local_scope(x.drop, &x.scope)
            ));
        }
    }
    let mut declared = false;
    for u in &uses {
        // Another drop's code calls a drop's main type by the drop's
        // namespace; under another name it's a type in it.
        let with = if u.first && u.drop != d.drop {
            let ns = p.namespaces.get(d.drop).map_or("", String::as_str);
            format!("{ns}::{to}")
        } else {
            to.to_string()
        };
        let put = plan.put(c, u.at, &with);
        if u.declares {
            declared |= put;
        } else if put {
            plan.references += 1;
        }
    }
    if !declared {
        return Err(format!("can't find `{old}` in its definition"));
    }
    // Names written like it that the checker didn't resolve to anything:
    // nothing should be left, but say so rather than miss one.
    let known: BTreeSet<(FileId, u32)> = c
        .names
        .uses
        .iter()
        .map(|u| u.at)
        .chain(c.names.declared.iter().map(|x| x.at))
        .chain(p.params.iter().map(|x| x.span))
        .map(|s| (s.file, s.start))
        .collect();
    for id in c.own_sources() {
        for t in tokens.of(&c.project.map, id) {
            if matches!(&t.tok, Tok::Const(n) if n == old) && !known.contains(&(id, t.span.start)) {
                let mut v = c.place(t.span);
                v["in"] = json!("name the checker doesn't resolve");
                plan.left.push(v);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Signature changes.

/// One parameter of a new signature (`signature` op).
#[derive(Clone, Debug)]
pub(crate) struct ParamSpec {
    /// Its name in the new signature.
    pub name: String,
    /// The old parameter it is, when renamed (else one named `name`, or new).
    pub from: Option<String>,
    /// A new parameter's type.
    pub ty: Option<String>,
    /// A new parameter's default value, as written.
    pub default: Option<String>,
    /// A new parameter's value at every call site...
    pub value: Option<String>,
    /// ...or per caller, by the caller's key.
    pub values: BTreeMap<String, String>,
}

impl ParamSpec {
    pub fn from_json(v: &Value) -> Result<ParamSpec, String> {
        let o = v.as_object().ok_or("each parameter is an object")?;
        let known = ["name", "from", "type", "default", "value", "values"];
        if let Some(k) = o.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(format!(
                "unknown parameter field `{k}` (name, from, type, default, value, values)"
            ));
        }
        let s = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_string);
        let values = match o.get("values") {
            None => BTreeMap::new(),
            Some(Value::Object(m)) => m
                .iter()
                .map(|(k, v)| {
                    v.as_str()
                        .map(|t| (crate::edit::local_key(k).to_string(), t.to_string()))
                        .ok_or_else(|| format!("`values.{k}` is a string (an expression)"))
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err("`values` is an object: caller key to expression".into()),
        };
        Ok(ParamSpec {
            name: s("name").ok_or("each parameter has a `name`")?,
            from: s("from"),
            ty: s("type"),
            default: s("default"),
            value: s("value"),
            values,
        })
    }
}

/// Where each of a new signature's parameters comes from.
enum NewParam<'a> {
    /// Old parameter `i`.
    Kept(usize, &'a ParamSpec),
    /// A new one.
    Added(&'a ParamSpec),
}

/// `text[a..b]` of file `file` with the edits inside it applied.
fn folded(
    edits: &[(FileId, usize, usize, String)],
    text: &str,
    file: FileId,
    a: usize,
    b: usize,
) -> String {
    let mut inner: Vec<&(FileId, usize, usize, String)> = edits
        .iter()
        .filter(|(f, x, y, _)| *f == file && a <= *x && *y <= b && (*x, *y) != (a, b))
        .collect();
    // Outermost of nested ones only: the inner ones are in their text.
    let all = inner.clone();
    inner.retain(|(_, x, y, _)| {
        !all.iter()
            .any(|(_, p, q, _)| p <= x && y <= q && (p, q) != (x, y))
    });
    inner.sort_by_key(|(_, x, _, _)| std::cmp::Reverse(*x));
    let mut out = text[a..b].to_string();
    for (_, x, y, with) in inner {
        out.replace_range(x - a..y - a, with);
    }
    out
}

/// The token after `i` that closes the bracket opened at `i`.
fn matching(toks: &[Token], i: usize) -> Option<usize> {
    let mut depth = 0i32;
    for (j, t) in toks.iter().enumerate().skip(i) {
        match &t.tok {
            Tok::Op("(" | "[" | "{") => depth += 1,
            Tok::Op(")" | "]" | "}") => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
    }
    None
}

/// The pieces of a bracketed list between tokens `open` and `close`,
/// split at its top-level commas: byte ranges.
fn pieces(toks: &[Token], open: usize, close: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    let mut end = 0;
    for t in &toks[open + 1..close] {
        match &t.tok {
            Tok::Op("(" | "[" | "{") => depth += 1,
            Tok::Op(")" | "]" | "}") => depth -= 1,
            Tok::Op(",") if depth == 0 => {
                if let Some(s) = start.take() {
                    out.push((s, end));
                }
                continue;
            }
            Tok::Newline => continue,
            _ => {}
        }
        start.get_or_insert(t.span.start as usize);
        end = t.span.end as usize;
    }
    if let Some(s) = start {
        out.push((s, end));
    }
    out
}

/// `signature`: the edits that change function `key`'s parameters to
/// `params` (in their new order; an old one left out is removed) and every
/// call of it to match.
pub(crate) fn signature(c: &Checked, key: &str, params: &[ParamSpec]) -> Result<Plan, String> {
    let p = &c.program;
    let map = &c.project.map;
    let mut tokens = Tokens::new();
    let mut plan = Plan::new();
    let f = c
        .func(key)
        .ok_or_else(|| format!("the checker has no function or method `{key}` in this drop"))?;
    let fd = p.func(f);
    let FuncBody::Code(body) = &fd.body else {
        return Err(format!(
            "`{key}` has no body of its own (abstract, generated or built in)"
        ));
    };
    if c.family(f).len() > 1 {
        return Err(format!(
            "`{key}` overrides or is overridden by another method: change each one with a replace, and their callers with this op one at a time is not supported yet"
        ));
    }
    if p.splats.contains_key(&f) {
        return Err(format!(
            "`{key}` has a splat parameter, which signature changes don't handle yet"
        ));
    }
    let old: Vec<&str> = fd.params.iter().map(|q| q.name.as_str()).collect();
    // What each new parameter is.
    let mut news: Vec<NewParam> = Vec::new();
    let mut used = BTreeSet::new();
    let mut names = BTreeSet::new();
    for s in params {
        if !func_name(&s.name) || s.name.ends_with(['?', '!']) {
            return Err(format!("`{}` isn't a parameter name", s.name));
        }
        if !names.insert(s.name.as_str()) {
            return Err(format!("`{}` is in the new parameters twice", s.name));
        }
        let was = s.from.as_deref().unwrap_or(&s.name);
        match old.iter().position(|o| *o == was) {
            Some(i) => {
                if s.ty.is_some()
                    || s.default.is_some()
                    || s.value.is_some()
                    || !s.values.is_empty()
                {
                    return Err(format!(
                        "`{}` is an existing parameter: change its type or default with a replace (type, default and values are for new ones)",
                        s.name
                    ));
                }
                if !used.insert(i) {
                    return Err(format!("`{was}` is used twice"));
                }
                news.push(NewParam::Kept(i, s));
            }
            None if s.from.is_some() => {
                return Err(format!("`{key}` has no parameter `{was}`"));
            }
            None => {
                if s.ty.is_none() {
                    return Err(format!("`{}` is new: give its `type`", s.name));
                }
                if s.default.is_none() && s.value.is_none() && s.values.is_empty() {
                    return Err(format!(
                        "`{}` is new: give it a `default`, or a `value` (or `values` per caller) for the call sites",
                        s.name
                    ));
                }
                news.push(NewParam::Added(s));
            }
        }
    }
    let removed: Vec<&str> = (0..old.len())
        .filter(|i| !used.contains(i))
        .map(|i| old[i])
        .collect();
    // The header's parameter list.
    let toks = tokens.of(map, fd.file).to_vec();
    let text = &map.file(fd.file).text;
    let ni = toks
        .iter()
        .position(|t| t.span.start >= fd.span.start && is_name(t, &fd.name))
        .ok_or_else(|| format!("can't find `{}` in its definition", fd.name))?;
    let name_end = toks[ni].span.end as usize;
    let parens = toks
        .get(ni + 1)
        .filter(|t| t.is_op("(") && !t.space_before)
        .map(|_| ni + 1);
    let (old_pieces, region) = match parens {
        Some(open) => {
            let close = matching(&toks, open).ok_or("its parameter list doesn't close")?;
            (
                pieces(&toks, open, close),
                (name_end, toks[close].span.end as usize),
            )
        }
        None => (Vec::new(), (name_end, name_end)),
    };
    let block_piece = old_pieces
        .iter()
        .find(|(a, _)| text[*a..].starts_with('&'))
        .map(|(a, b)| text[*a..*b].to_string());
    let param_pieces: Vec<&(usize, usize)> = old_pieces
        .iter()
        .filter(|(a, _)| !text[*a..].starts_with('&'))
        .collect();
    if param_pieces.len() != old.len() {
        return Err(format!(
            "can't read `{key}`'s parameter list ({} parameters, {} pieces)",
            old.len(),
            param_pieces.len()
        ));
    }
    let mut header: Vec<String> = Vec::new();
    for n in &news {
        header.push(match n {
            NewParam::Kept(i, s) => {
                let (a, b) = *param_pieces[*i];
                let piece = &text[a..b];
                if s.name == old[*i] {
                    piece.to_string()
                } else {
                    // The name is the piece's first identifier after `mut`/`own`.
                    let pt = toks
                        .iter()
                        .find(|t| t.span.start as usize >= a && is_name(t, old[*i]))
                        .ok_or("can't find a parameter's name")?;
                    let at = pt.span.start as usize - a;
                    format!("{}{}{}", &piece[..at], s.name, &piece[at + old[*i].len()..])
                }
            }
            NewParam::Added(s) => {
                let mut t = format!("{} : {}", s.name, s.ty.as_deref().unwrap_or(""));
                if let Some(d) = &s.default {
                    t.push_str(&format!(" = {d}"));
                }
                t
            }
        });
    }
    header.extend(block_piece);
    let list = if header.is_empty() {
        String::new()
    } else {
        format!("({})", header.join(", "))
    };
    // Edits by file and byte range; folded into each other at the end
    // (a call inside another's arguments, a renamed parameter in one).
    let mut pending: Vec<(FileId, usize, usize, String)> =
        vec![(fd.file, region.0, region.1, list)];
    // Renamed parameters inside the body and its clauses.
    for n in &news {
        let NewParam::Kept(i, s) = n else { continue };
        if s.name == old[*i] {
            continue;
        }
        let local = rain_hir::LocalId(*i as u32);
        let mut spans = Vec::new();
        let mut visit = |e: &rain_hir::Expr| match &e.kind {
            ExprKind::Local(l) | ExprKind::Assign(l, _) if *l == local => spans.push(e.span),
            _ => {}
        };
        fn go(e: &rain_hir::Expr, visit: &mut dyn FnMut(&rain_hir::Expr)) {
            visit(e);
            for c in e.children() {
                go(c, visit);
            }
        }
        go(&body.expr, &mut visit);
        if let Some(k) = &body.contracts {
            for cl in k.expects.iter().flatten().chain(&k.ensures) {
                go(&cl.cond, &mut visit);
            }
            for (_, e) in &k.olds {
                go(e, &mut visit);
            }
        }
        for s0 in spans {
            let t = tokens
                .of(map, s0.file)
                .iter()
                .find(|t| t.span.start >= s0.start && t.span.end <= s0.end && is_name(t, old[*i]))
                .map(|t| t.span);
            if let Some(t) = t {
                pending.push((t.file, t.start as usize, t.end as usize, s.name.clone()));
            }
        }
    }
    // Every call.
    let keys = p.func_keys();
    let kept_order: Vec<usize> = news
        .iter()
        .filter_map(|n| match n {
            NewParam::Kept(i, _) => Some(*i),
            NewParam::Added(_) => None,
        })
        .collect();
    let reordered = kept_order.windows(2).any(|w| w[0] > w[1]);
    let mut calls = c.calls(&BTreeSet::from([f]));
    // Inner calls first, so an outer one's arguments carry their changes.
    calls.sort_by_key(|k| (k.span.end - k.span.start, k.span.file, k.span.start));
    let mut updated = 0;
    for call in calls {
        let caller = call
            .caller
            .map(|g| crate::edit::local_key(&keys[g.0 as usize]).to_string());
        let Some(name) = name_in_call(map, &mut tokens, &call, &fd.name) else {
            let mut v = c.place(call.span);
            v["in"] =
                json!("call not written with its name (an operator, a loop, a block shorthand)");
            plan.left.push(v);
            continue;
        };
        let toks = tokens.of(map, call.span.file).to_vec();
        let text = &map.file(call.span.file).text;
        let ni = toks.iter().position(|t| t.span == name).unwrap_or(0);
        // The arguments as written: text, and whether it had a label.
        let label_of = |s: Span| -> bool {
            toks.iter()
                .rev()
                .find(|t| t.span.end <= s.start)
                .is_some_and(|t| matches!(t.tok, Tok::Label(_)))
        };
        let arg = |i: usize| -> Option<(String, bool)> {
            call.args.get(i).copied().flatten().map(|s| {
                (
                    folded(&pending, text, s.file, s.start as usize, s.end as usize),
                    label_of(s),
                )
            })
        };
        let value_of = |s: &ParamSpec| -> Option<String> {
            caller
                .as_ref()
                .and_then(|k| s.values.get(k).cloned())
                .or_else(|| s.value.clone())
        };
        let mut out: Vec<String> = Vec::new();
        let mut named = false;
        let mut missing_value = None;
        if reordered {
            // Named, in the order they were written, so they're still
            // evaluated in that order.
            let mut kept: Vec<(u32, String)> = Vec::new();
            for n in &news {
                if let NewParam::Kept(i, s) = n
                    && let Some((t, _)) = arg(*i)
                {
                    let at = call.args[*i].map_or(0, |a| a.start);
                    kept.push((at, format!("{}: {t}", s.name)));
                }
            }
            kept.sort();
            out.extend(kept.into_iter().map(|(_, t)| t));
            for n in &news {
                if let NewParam::Added(s) = n {
                    match value_of(s) {
                        Some(v) => out.push(format!("{}: {v}", s.name)),
                        None if s.default.is_some() => {}
                        None => missing_value = Some(s.name.clone()),
                    }
                }
            }
        } else {
            for n in &news {
                let (spec, got) = match n {
                    NewParam::Kept(i, s) => (*s, arg(*i)),
                    // A `true` or `false` is named, as L0002 asks.
                    NewParam::Added(s) => (
                        *s,
                        value_of(s).map(|v| {
                            let lit = matches!(v.trim(), "true" | "false");
                            (v, lit)
                        }),
                    ),
                };
                match got {
                    Some((t, labeled)) => {
                        named |= labeled;
                        out.push(if named {
                            format!("{}: {t}", spec.name)
                        } else {
                            t
                        });
                    }
                    None => {
                        if let NewParam::Added(s) = n
                            && s.default.is_none()
                        {
                            missing_value = Some(s.name.clone());
                        }
                        // Left to its default: what follows is named.
                        named = true;
                    }
                }
            }
        }
        if let Some(m) = missing_value {
            return Err(format!(
                "`{m}` has no default and no value for the call in `{}` ({}:{}); give `value` or `values`",
                caller.unwrap_or_default(),
                c.place(call.span)["file"].as_str().unwrap_or(""),
                c.place(call.span)["line"]
            ));
        }
        // Where the arguments are written.
        let after = name.end as usize;
        let open = toks
            .get(ni + 1)
            .filter(|t| t.is_op("(") && !t.space_before)
            .map(|_| ni + 1);
        let (a, b, with) = match open {
            Some(o) => {
                let close = matching(&toks, o).ok_or("a call's arguments don't close")?;
                let inner = out.join(", ");
                if out.is_empty() {
                    (after, toks[close].span.end as usize, String::new())
                } else {
                    (
                        toks[o].span.end as usize,
                        toks[close].span.start as usize,
                        inner,
                    )
                }
            }
            None => {
                let last = call.args.iter().flatten().map(|s| s.end as usize).max();
                match last {
                    Some(end) if end > after => (
                        after,
                        end,
                        if out.is_empty() {
                            String::new()
                        } else {
                            format!(" {}", out.join(", "))
                        },
                    ),
                    _ => (
                        after,
                        after,
                        if out.is_empty() {
                            String::new()
                        } else {
                            format!("({})", out.join(", "))
                        },
                    ),
                }
            }
        };
        pending.push((call.span.file, a, b, with));
        updated += 1;
    }
    // Edits inside another one are in its text already.
    let outer: Vec<&(FileId, usize, usize, String)> = pending
        .iter()
        .filter(|(f, a, b, _)| {
            !pending
                .iter()
                .any(|(g, x, y, _)| g == f && x <= a && b <= y && (x, y) != (a, b))
        })
        .collect();
    for (f, a, b, with) in outer {
        if !plan.put(c, Span::new(*f, *a, *b), with) {
            updated -= usize::from(updated > 0);
        }
    }
    plan.references = updated;
    plan.removed = removed.iter().map(|s| s.to_string()).collect();
    plan.new_key = {
        let local = crate::edit::local_key(key);
        let head = local.rsplit_once('/').map_or(local, |(h, _)| h);
        let amp = if local.ends_with('&') { "&" } else { "" };
        format!("{head}/{}{amp}", news.len())
    };
    Ok(plan)
}

// ---------------------------------------------------------------------------
// Moves.

/// A free function moved into type `ty` becomes its class method: every
/// call of it is qualified with the type (`tax_for(x)` to
/// `Tax.tax_for(x)`, `Shop.tax_for(x)` to `Shop::Tax.tax_for(x)`).
pub(crate) fn qualify(c: &Checked, key: &str, ty: &str) -> Result<Plan, String> {
    let p = &c.program;
    let map = &c.project.map;
    let mut tokens = Tokens::new();
    let mut plan = Plan::new();
    let f = c
        .func(key)
        .ok_or_else(|| format!("the checker has no function `{key}` in this drop"))?;
    let fd = p.func(f);
    if fd.owner != Owner::Free {
        return Err(format!(
            "`{key}` is a method: it can only move into its own type (declared again elsewhere)"
        ));
    }
    let t = (0..p.types.len())
        .map(|i| TypeId(i as u32))
        .find(|t| p.ty(*t).name == ty && !c.project.drops.get(p.ty(*t).drop).is_some_and(|d| d.std))
        .ok_or_else(|| format!("the checker has no type `{ty}` in this drop"))?;
    let clash = p
        .ty(t)
        .class_methods
        .get(&fd.name)
        .into_iter()
        .flatten()
        .any(|g| p.func(*g).params.len() == fd.params.len());
    if clash {
        return Err(format!("`{ty}.{}` is defined already", fd.name));
    }
    for call in c.calls(&BTreeSet::from([f])) {
        let Some(name) = name_in_call(map, &mut tokens, &call, &fd.name) else {
            let mut v = c.place(call.span);
            v["in"] =
                json!("call not written with its name (an operator, a loop, a block shorthand)");
            plan.left.push(v);
            continue;
        };
        let written = call.recv.filter(|r| {
            r.start >= call.span.start && r.end <= call.span.end && r.end <= name.start
        });
        let (at, end, with) = match written {
            // Through a namespace: `Shop.tax_for` to `Shop::Tax.tax_for`.
            Some(r) => (r.end as usize, name.start as usize, format!("::{ty}.")),
            None => (name.start as usize, name.start as usize, format!("{ty}.")),
        };
        if plan.put(c, Span::new(call.span.file, at, end), &with) {
            plan.references += 1;
        }
    }
    plan.new_key = format!("{ty}.{}/{}", fd.name, fd.params.len());
    Ok(plan)
}

/// A require as written in `from` (a file relative to the drop's folder),
/// as a file relative to the drop's folder: `./cart` in `src/report.rn` is
/// `src/cart.rn`. `None` for a drop's require (`json`).
pub(crate) fn required_file(from: &str, req: &str) -> Option<String> {
    if !req.starts_with("./") && !req.starts_with("../") {
        return None;
    }
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for seg in req.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    let mut out = parts.join("/");
    if !out.ends_with(".rn") {
        out.push_str(".rn");
    }
    Some(out)
}

/// The `require` lines of a file's text: (byte range of the line with its
/// line break, what it requires).
pub(crate) fn require_lines(text: &str) -> Vec<(usize, usize, String)> {
    let mut out = Vec::new();
    let mut at = 0;
    for l in text.split_inclusive('\n') {
        let t = l.trim_end();
        if let Some(r) = t
            .strip_prefix("require \"")
            .and_then(|r| r.strip_suffix('"'))
            && !r.contains('"')
        {
            out.push((at, at + l.len(), r.to_string()));
        }
        at += l.len();
    }
    out
}
