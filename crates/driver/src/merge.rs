//! `rain merge BASE OURS THEIRS`: a three-way merge of one `.rn` file by
//! definition, usable as a Git merge driver (docs/merge.md).
//!
//! Each version is split into definitions (functions, methods, types,
//! constants, tests, aliases, `lib`s; the ones in a type inside it) and
//! each type's and the file's own text around them. Definitions are matched
//! by key (`Cart#total/0`, as `rain query definitions` keys them, without
//! the drop); a key gone on one side with one new key of the same kind and
//! body hash in its place is a rename. Then:
//!
//! - a definition only one side changed takes that side's text; both
//!   changing it is a conflict, with markers around that definition only;
//! - a type's or the file's own text (where its definitions sit, blank
//!   lines, fields, headers) is merged by [`merge3`], ported from the code
//!   store trial (`store/merge.rs` on branch `store-concurrent`): tokens are
//!   lines of own text and placed definitions, definitions weigh far more
//!   than lines, two definitions added at one place both stay (ours first);
//! - where that merge can't decide (one line changed by both, fields added
//!   at one place, a definition changed on one side and deleted on the
//!   other), that type or file is merged line by line instead, with every
//!   definition that merged already written as merged, so the conflict
//!   covers only the lines in question.
//!
//! A version that doesn't parse (half-typed code) can't be split by its
//! syntax tree. Then the merge is a plain line merge (`git merge-file`),
//! unless `--layout` asks to split by indentation first (definitions end at
//! an `end` at their own indentation, as formatted code has them).

use crate::index::{
    collapsed, comments_of, hash, split_header, trimmed_hash, without_comments, without_name,
};
use rain_diagnostics::FileId;
use rain_syntax::ast::{self, ExprKind as AK};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

// ---------------------------------------------------------------------------
// One version, split into definitions.

/// A piece of a type's or the file's own text, or a definition placed
/// there (an index into [`Tree::nodes`], or, in a merge, an identity).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    Lit(String),
    Child(usize),
}

/// A definition in one version.
#[derive(Clone, Debug)]
struct Node {
    /// `Cart#total/0`, `Cart.new/1`, `tax_for/1`, `Geo::Point`, `LIMIT`,
    /// `test "adds"`; a second one with the same key gets `~2`.
    key: String,
    /// `def`, `method`, `class_method`, `struct`, `class`, `module`,
    /// `enum`, `lib`, `constant`, `alias`, `test`, `property`, `fuzz`.
    kind: &'static str,
    /// Its name as written in its header (for renames).
    name: String,
    /// The space before its first line.
    indent: String,
    /// Its text from its doc comment (or annotations, or first keyword) to
    /// its `end`; the first line without its indentation.
    text: String,
    body_hash: String,
    sig_hash: String,
    /// A type's own text and the definitions in it.
    parts: Option<Vec<Part>>,
    /// Split by layout and not parsed whole (a half-typed definition).
    draft: bool,
    /// Byte offsets in the file: where [`Node::text`] starts (its doc
    /// comment), where its keyword starts, and where it ends.
    start: usize,
    def_start: usize,
    end: usize,
}

/// One version of the file.
#[derive(Debug)]
struct Tree {
    nodes: Vec<Node>,
    top: Vec<Part>,
}

const DEF_KINDS: [&str; 3] = ["def", "method", "class_method"];

/// What a declaration is: key, kind and name, or `None` for anything that
/// stays in the own text around it (statements, fields, `include`s).
fn def_info(e: &ast::Expr, path: &[String]) -> Option<(String, &'static str, String)> {
    let p = |n: &str| {
        if path.is_empty() {
            n.to_string()
        } else {
            format!("{}::{n}", path.join("::"))
        }
    };
    Some(match &e.kind {
        AK::Def(d) => {
            let name = d.name.text.clone();
            let n = d.params.len();
            let amp = if d.block_param.is_some() { "&" } else { "" };
            if path.is_empty() {
                let pre = if d.class_method { "self." } else { "" };
                (format!("{pre}{name}/{n}{amp}"), "def", name)
            } else if d.class_method {
                (
                    format!("{}.{name}/{n}{amp}", path.join("::")),
                    "class_method",
                    name,
                )
            } else {
                (
                    format!("{}#{name}/{n}{amp}", path.join("::")),
                    "method",
                    name,
                )
            }
        }
        AK::TypeDecl(t) => {
            let kind = match t.keyword {
                ast::TypeKeyword::Struct => "struct",
                ast::TypeKeyword::Class => "class",
                ast::TypeKeyword::Module => "module",
                #[allow(unreachable_patterns)]
                _ => "struct",
            };
            (p(&t.name.text), kind, t.name.text.clone())
        }
        AK::Enum(en) => (p(&en.name.text), "enum", en.name.text.clone()),
        AK::Lib { name, .. } => (p(&name.text), "lib", name.text.clone()),
        AK::Alias { name, .. } => (p(&name.text), "alias", name.text.clone()),
        AK::Test { kind, name, .. } => {
            let k = match kind {
                ast::TestKind::Test => "test",
                ast::TestKind::Property => "property",
                ast::TestKind::Fuzz => "fuzz",
            };
            (p(&format!("{k} {name:?}")), k, name.clone())
        }
        AK::Assign { target, .. } => match &target.kind {
            AK::Path(pa) => {
                let n: Vec<&str> = pa.names.iter().map(|n| n.text.as_str()).collect();
                (p(&n.join("::")), "constant", n.join("::"))
            }
            _ => return None,
        },
        AK::PrivateConst(inner) => return def_info(inner, path),
        _ => return None,
    })
}

/// The start of a definition's text: past the doc comment and annotation
/// lines right above it (no blank line between), but not before `lower`.
/// A definition that doesn't start its line keeps its own start.
fn extend_up(text: &str, lower: usize, s: usize) -> usize {
    let ls = text[..s].rfind('\n').map_or(0, |i| i + 1);
    if !text[ls..s].trim().is_empty() {
        return s;
    }
    let mut first = s;
    let mut cur = ls;
    while cur > 0 {
        let pe = cur - 1;
        let ps = text[..pe].rfind('\n').map_or(0, |i| i + 1);
        if ps < lower {
            break;
        }
        let line = &text[ps..pe];
        let tl = line.trim_start();
        if tl.starts_with('#') || tl.starts_with("@[") {
            first = ps + (line.len() - tl.len());
            cur = ps;
        } else {
            break;
        }
    }
    first
}

fn indent_before(text: &str, s: usize) -> String {
    let ls = text[..s].rfind('\n').map_or(0, |i| i + 1);
    text[ls..s].to_string()
}

/// Body and signature hashes, as the index's (docs/index.md), of a
/// definition's text from its keyword (without doc comment).
fn hashes(kind: &str, name: &str, own: &str) -> (String, String) {
    // Comments don't count, so a rename that also edits a
    // comment is still found as a rename.
    let own = &*without_comments(own);
    if DEF_KINDS.contains(&kind) {
        let (head, rest) = split_header(own);
        (
            trimmed_hash("body", rest),
            hash(&[kind, &collapsed(&without_name(head, name))]),
        )
    } else {
        let h = trimmed_hash("body", &without_name(own, name));
        (h.clone(), h)
    }
}

/// How deep types are split into their definitions; one nested deeper is
/// merged whole, as a definition is. Each level kept its whole text and a
/// key naming every level above it, so 1,000 nested modules (2 MB) took
/// 12 s and 4,000 ran for minutes.
const MAX_NESTING: usize = 32;

/// Keys given so far, for `~2`.
#[derive(Default)]
struct Keys(BTreeMap<String, usize>);

impl Keys {
    fn unique(&mut self, key: String) -> String {
        let n = self.0.entry(key.clone()).or_default();
        *n += 1;
        if *n > 1 { format!("{key}~{n}") } else { key }
    }
}

/// Splits a file that parses by its syntax tree; `Err` with the first
/// syntax error otherwise.
fn split(text: &str) -> Result<Tree, String> {
    let parsed = rain_syntax::parse(FileId(0), text);
    if !parsed.complete {
        return Err(parsed
            .errors
            .first()
            .map_or_else(|| "a syntax error".to_string(), |d| d.message.clone()));
    }
    let mut t = Tree {
        nodes: Vec::new(),
        top: Vec::new(),
    };
    let mut keys = Keys::default();
    t.top = ast_parts(
        text,
        0,
        text.len(),
        &parsed.file.items,
        &[],
        &mut t.nodes,
        &mut keys,
    );
    Ok(t)
}

fn ast_parts(
    text: &str,
    from: usize,
    to: usize,
    items: &[ast::Expr],
    path: &[String],
    nodes: &mut Vec<Node>,
    keys: &mut Keys,
) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut at = from;
    for e in items {
        let Some((key, kind, name)) = def_info(e, path) else {
            continue;
        };
        let (s0, end) = (e.span.start as usize, e.span.end as usize);
        if s0 < at || end > to || end < s0 {
            continue;
        }
        let s = extend_up(text, at, s0);
        if s > at {
            parts.push(Part::Lit(text[at..s].to_string()));
        }
        let key = keys.unique(key);
        let (body_hash, sig_hash) = hashes(kind, &name, &text[s0..end]);
        let id = nodes.len();
        nodes.push(Node {
            key,
            kind,
            name: name.clone(),
            indent: indent_before(text, s),
            text: text[s..end].to_string(),
            body_hash,
            sig_hash,
            parts: None,
            draft: false,
            start: s,
            def_start: s0,
            end,
        });
        let inner = match &e.kind {
            AK::TypeDecl(t) => Some(&t.body),
            AK::Enum(en) => Some(&en.body),
            AK::PrivateConst(_) => None,
            _ => None,
        };
        if let Some(body) = inner
            && path.len() < MAX_NESTING
        {
            let mut sub = path.to_vec();
            sub.push(name);
            let p = ast_parts(text, s, end, body, &sub, nodes, keys);
            nodes[id].parts = Some(p);
        }
        parts.push(Part::Child(id));
        at = end;
    }
    if at < to {
        parts.push(Part::Lit(text[at..to].to_string()));
    }
    // Pieces of own text next to each other as one.
    let mut out: Vec<Part> = Vec::new();
    for p in parts {
        match (out.last_mut(), p) {
            (Some(Part::Lit(a)), Part::Lit(b)) => a.push_str(&b),
            (_, p) => out.push(p),
        }
    }
    out
}

/// A definition found in a file, with where it is: for `rain query show`
/// and `rain edit` (edit.rs).
#[derive(Clone, Debug)]
pub(crate) struct Found {
    /// As [`Node::key`]: `Cart#total/0`, `test "adds"`, without the drop.
    pub key: String,
    pub kind: &'static str,
    pub name: String,
    /// The space before its first line.
    pub indent: String,
    /// Byte offsets: its doc comment (or first line), its keyword, its end.
    pub start: usize,
    pub def_start: usize,
    pub end: usize,
    pub sig_hash: String,
    pub body_hash: String,
    /// Split by layout and not parsed whole (a half-typed definition).
    pub draft: bool,
    /// The type it's in (an index into the same list).
    pub parent: Option<usize>,
}

/// Every definition in a file, in order, with `true` when the file didn't
/// parse and was split by layout instead (definitions end at an `end` at
/// their own indentation).
pub(crate) fn definitions(text: &str) -> Result<(Vec<Found>, bool), String> {
    let (tree, layout) = match split(text) {
        Ok(t) => (t, false),
        Err(e) => match split_layout(text) {
            Ok(t) => (t, true),
            Err(l) => return Err(format!("{e}, and splitting by layout failed: {l}")),
        },
    };
    let mut parent = vec![None; tree.nodes.len()];
    for (i, n) in tree.nodes.iter().enumerate() {
        for p in n.parts.iter().flatten() {
            if let Part::Child(c) = p {
                parent[*c] = Some(i);
            }
        }
    }
    let found = tree
        .nodes
        .iter()
        .enumerate()
        .map(|(i, n)| Found {
            key: n.key.clone(),
            kind: n.kind,
            name: n.name.clone(),
            indent: n.indent.clone(),
            start: n.start,
            def_start: n.def_start,
            end: n.end,
            sig_hash: n.sig_hash.clone(),
            body_hash: n.body_hash.clone(),
            draft: n.draft,
            parent: parent[i],
        })
        .collect();
    Ok((found, layout))
}

// ---------------------------------------------------------------------------
// Splitting by layout, for a version that doesn't parse.

/// A line that starts a definition: its indentation and keyword.
fn head_of(line: &str) -> Option<(usize, &'static str)> {
    let ind = line.len() - line.trim_start_matches(' ').len();
    let mut rest = &line[ind..];
    loop {
        let mut more = false;
        for m in ["private(drop) ", "private ", "abstract ", "override "] {
            if let Some(r) = rest.strip_prefix(m) {
                rest = r;
                more = true;
            }
        }
        if !more {
            break;
        }
    }
    for kw in [
        "def", "struct", "class", "module", "enum", "lib", "test", "property", "fuzz", "alias",
    ] {
        if let Some(r) = rest.strip_prefix(kw)
            && r.starts_with([' ', '('])
            && (!matches!(kw, "test" | "property" | "fuzz") || r.starts_with(" \""))
        {
            return Some((ind, kw));
        }
    }
    // A constant: `NAME = value` (upper case).
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
        .collect();
    if name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && rest[name.len()..].starts_with(" = ")
    {
        return Some((ind, "const"));
    }
    None
}

/// Splits by indentation: a definition starts at a line [`head_of`]
/// recognizes and ends at the next `end` at its own indentation, before
/// which every line is deeper (formatted code). Its key comes from parsing
/// it alone (a whole type: its header with `end`); one that doesn't parse
/// alone keys by its header (then `draft`).
fn split_layout(text: &str) -> Result<Tree, String> {
    // Line starts.
    let mut starts = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' && i + 1 < text.len() {
            starts.push(i + 1);
        }
    }
    let line = |i: usize| -> &str {
        let s = starts[i];
        let e = starts.get(i + 1).map_or(text.len(), |n| n - 1);
        &text[s..e]
    };
    let mut t = Tree {
        nodes: Vec::new(),
        top: Vec::new(),
    };
    let mut keys = Keys::default();
    let n = starts.len();
    t.top = layout_parts(
        text,
        &starts,
        &line,
        (0, n),
        (0, text.len()),
        &[],
        &mut t.nodes,
        &mut keys,
    )?;
    Ok(t)
}

#[allow(clippy::too_many_arguments)]
fn layout_parts<'a>(
    text: &'a str,
    starts: &[usize],
    line: &dyn Fn(usize) -> &'a str,
    (lo, hi): (usize, usize),
    (from, to): (usize, usize),
    path: &[String],
    nodes: &mut Vec<Node>,
    keys: &mut Keys,
) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut at = from;
    let mut i = lo;
    let mut child_ind: Option<usize> = None;
    while i < hi {
        let l = line(i);
        let Some((ind, kw)) = head_of(l) else {
            i += 1;
            continue;
        };
        // Only the holder's own level: a deeper head belongs to something
        // the layout didn't recognize (a macro's body, say).
        if child_ind.is_some_and(|c| ind != c) {
            i += 1;
            continue;
        }
        child_ind = Some(ind);
        let s0 = starts[i] + ind;
        // Where it ends: one line (`def f = x`, a constant, an alias), or
        // the `end` at its indentation.
        let one = kw == "const" || kw == "alias" || single_line(l.trim_start());
        let mut last = i;
        let mut closed = one;
        if kw == "const" {
            // A value over several lines: deeper lines, then a closing
            // bracket at its indentation.
            let mut j = i + 1;
            while j < hi {
                let s = line(j);
                let li = s.len() - s.trim_start_matches(' ').len();
                if s.trim().is_empty() {
                    break;
                }
                if li > ind {
                    j += 1;
                    continue;
                }
                if li == ind && s.trim_start().starts_with(['}', ']', ')']) {
                    last = j;
                }
                break;
            }
            if last == i && j > i + 1 {
                last = j - 1;
            }
        }
        if !one {
            let mut j = i + 1;
            while j < hi {
                let s = line(j);
                if s.trim().is_empty() {
                    j += 1;
                    continue;
                }
                let li = s.len() - s.trim_start_matches(' ').len();
                if li < ind {
                    break;
                }
                if li == ind {
                    let tr = s.trim();
                    if tr == "end" || tr.starts_with("end ") || tr.starts_with("end#") {
                        last = j;
                        closed = true;
                    }
                    break;
                }
                last = j;
                j += 1;
            }
        }
        // Its text ends at `end` (or at the last line it holds).
        let end_line = line(last);
        let end = if closed && !one {
            starts[last] + ind + 3
        } else {
            starts[last] + end_line.trim_end().len()
        };
        let s = extend_up(text, at, s0);
        if s < at || end > to {
            return Err("definitions overlap".into());
        }
        let own = &text[s0..end];
        // Its key: parse it alone (a type as its header and `end`).
        let holder = matches!(kw, "struct" | "class" | "module" | "enum");
        let whole = !holder && closed && rain_syntax::parse(FileId(0), own).complete;
        let closed = closed || whole;
        let probe = if holder {
            format!("{}\nend\n", l.trim_start())
        } else if whole {
            own.to_string()
        } else if kw == "const" {
            let head = l.trim_start();
            format!("{} = 0\n", head.split(" = ").next().unwrap_or(head))
        } else {
            format!("{}\nend\n", crate::check_cache::header(own, 0))
        };
        let parsed = rain_syntax::parse(FileId(0), &probe);
        let info = parsed.file.items.first().and_then(|e| def_info(e, path));
        let Some((key, kind, name)) = info else {
            return Err(format!("can't read the definition on line {}", i + 1));
        };
        let draft = !closed || (!holder && !whole);
        if s > at {
            parts.push(Part::Lit(text[at..s].to_string()));
        }
        let key = keys.unique(key);
        let (body_hash, sig_hash) = hashes(kind, &name, own);
        let id = nodes.len();
        nodes.push(Node {
            key,
            kind,
            name: name.clone(),
            indent: indent_before(text, s),
            text: text[s..end].to_string(),
            body_hash,
            sig_hash,
            parts: None,
            draft,
            start: s,
            def_start: s0,
            end,
        });
        if holder && closed && path.len() < MAX_NESTING {
            let mut sub = path.to_vec();
            sub.push(name);
            let p = layout_parts(
                text,
                starts,
                line,
                (i + 1, last),
                (s, end),
                &sub,
                nodes,
                keys,
            )?;
            nodes[id].parts = Some(p);
        }
        parts.push(Part::Child(id));
        at = end;
        i = last + 1;
    }
    if at < to {
        parts.push(Part::Lit(text[at..to].to_string()));
    }
    Ok(parts)
}

/// `def f(x) = x + 1` and the like: a definition whole on one line.
fn single_line(l: &str) -> bool {
    l.starts_with("def ") && rain_syntax::parse(FileId(0), l).complete && !l.contains('\n')
}

// ---------------------------------------------------------------------------
// The merge of a type's or file's own text (ported from the code store
// trial's store/merge.rs, with definitions as identities).

/// A line of own text, or one placed definition.
#[derive(Clone, Debug)]
struct Token {
    parts: Vec<Part>,
    key: String,
}

impl Token {
    fn child(&self) -> Option<usize> {
        match &self.parts[..] {
            [Part::Child(id)] => Some(*id),
            _ => None,
        }
    }

    fn blank(&self) -> bool {
        self.parts
            .iter()
            .all(|p| matches!(p, Part::Lit(s) if s.trim().is_empty()))
    }
}

fn new_token() -> Token {
    Token {
        parts: Vec::new(),
        key: String::new(),
    }
}

/// Cuts parts into tokens: lines of own text, and each placed definition
/// alone.
fn tokens(parts: &[Part]) -> Vec<Token> {
    let mut out = Vec::new();
    let mut cur = new_token();
    for p in parts {
        match p {
            Part::Lit(s) => {
                let mut rest = s.as_str();
                while !rest.is_empty() {
                    let (line, more) = match rest.find('\n') {
                        Some(i) => rest.split_at(i + 1),
                        None => (rest, ""),
                    };
                    cur.parts.push(Part::Lit(line.to_string()));
                    cur.key.push_str(line);
                    if line.ends_with('\n') {
                        out.push(std::mem::replace(&mut cur, new_token()));
                    }
                    rest = more;
                }
            }
            Part::Child(id) => {
                if !cur.parts.is_empty() {
                    out.push(std::mem::replace(&mut cur, new_token()));
                }
                out.push(Token {
                    parts: vec![p.clone()],
                    key: format!("\u{0}{id}\u{0}"),
                });
            }
        }
    }
    if !cur.parts.is_empty() {
        out.push(cur);
    }
    out
}

/// How much matching a token is worth: a placed definition far more than
/// a line of text, and a line of text more than a blank one.
fn weight(t: &Token) -> u32 {
    if t.child().is_some() {
        1000
    } else if t.blank() {
        1
    } else {
        10
    }
}

/// The most cells [`matching`]'s table may have (64 MiB of `u32`): about
/// 4,000 by 4,000 tokens that differ between the common start and end.
/// Past it the holder is merged line by line (`git merge-file`, which
/// doesn't need the table): a hostile file of 100,000 changed lines asked
/// for 40 GB and minutes of work from whoever merged it.
const MAX_CELLS: usize = 1 << 24;

/// For each token of `a`, the token of `b` it's matched to by a heaviest
/// common subsequence of their texts ([`weight`]); `None` when that's
/// more work than [`MAX_CELLS`] allows.
fn matching(a: &[Token], b: &[Token]) -> Option<Vec<Option<usize>>> {
    let mut m = vec![None; a.len()];
    let mut pre = 0;
    while pre < a.len() && pre < b.len() && a[pre].key == b[pre].key {
        m[pre] = Some(pre);
        pre += 1;
    }
    let mut suf = 0;
    while suf < a.len() - pre
        && suf < b.len() - pre
        && a[a.len() - 1 - suf].key == b[b.len() - 1 - suf].key
    {
        m[a.len() - 1 - suf] = Some(b.len() - 1 - suf);
        suf += 1;
    }
    let (x, y) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let (n, k) = (x.len(), y.len());
    let cells = (n + 1).checked_mul(k + 1).filter(|c| *c <= MAX_CELLS)?;
    let mut lcs = vec![0u32; cells];
    let at = |i: usize, j: usize| i * (k + 1) + j;
    for i in (0..n).rev() {
        for j in (0..k).rev() {
            let skip = lcs[at(i + 1, j)].max(lcs[at(i, j + 1)]);
            lcs[at(i, j)] = if x[i].key == y[j].key {
                skip.max(lcs[at(i + 1, j + 1)] + weight(&x[i]))
            } else {
                skip
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n && j < k {
        if x[i].key == y[j].key && lcs[at(i, j)] == lcs[at(i + 1, j + 1)] + weight(&x[i]) {
            m[pre + i] = Some(pre + j);
            i += 1;
            j += 1;
        } else if lcs[at(i + 1, j)] >= lcs[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    Some(m)
}

fn same(a: &[Token], b: &[Token]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.key == y.key)
}

/// Only definitions and blank lines: safe to place next to another side's.
fn insertable(t: &[Token]) -> bool {
    t.iter().all(|t| t.child().is_some() || t.blank())
}

/// What one side did to the base: tokens `s..e` replaced by `repl`.
struct Edit {
    s: usize,
    e: usize,
    repl: Vec<Token>,
}

fn edits(side: &[Token], m: &[Option<usize>], base_len: usize) -> Vec<Edit> {
    let mut out = Vec::new();
    let (mut bi, mut sj) = (0, 0);
    for (i, mi) in m.iter().enumerate() {
        if let Some(j) = *mi {
            if bi < i || sj < j {
                out.push(Edit {
                    s: bi,
                    e: i,
                    repl: side[sj..j].to_vec(),
                });
            }
            bi = i + 1;
            sj = j + 1;
        }
    }
    if bi < base_len || sj < side.len() {
        out.push(Edit {
            s: bi,
            e: base_len,
            repl: side[sj..].to_vec(),
        });
    }
    out
}

/// Moves insertion `e` to `to` across blank base tokens it could equally
/// sit on either side of. Whether it got there.
fn slide(e: &mut Edit, b: &[Token], to: usize) -> bool {
    let (mut at, mut repl) = (e.s, e.repl.clone());
    while at < to {
        let Some(first) = repl.first() else {
            return false;
        };
        if !(b[at].blank() && first.key == b[at].key) {
            return false;
        }
        let first = repl.remove(0);
        repl.push(first);
        at += 1;
    }
    while at > to {
        let Some(last) = repl.last() else {
            return false;
        };
        if !(b[at - 1].blank() && last.key == b[at - 1].key) {
            return false;
        }
        let last = repl.pop().unwrap();
        repl.insert(0, last);
        at -= 1;
    }
    e.s = at;
    e.e = at;
    e.repl = repl;
    true
}

/// The three-way merge of a holder's own text; `None` is a conflict (or
/// too large to match token by token), which the caller merges line by
/// line. Each
/// side's changes are edits to base tokens; edits to tokens apart (or
/// touching only at an end) both apply, the same edit on both sides once,
/// and two insertions at one place both (`first`'s first, with the base's
/// blank lines between two definitions) when each holds only definitions
/// and blank lines. A result that would put two definitions, or other
/// text, on one definition's lines, or place one twice, is a conflict.
pub(crate) fn merge3(base: &[Part], first: &[Part], second: &[Part]) -> Option<Vec<Part>> {
    // As the trial's `merge3(base, ours, theirs)`, whose `theirs` went
    // first: here `first` plays its `theirs`.
    let (b, o, t) = (tokens(base), tokens(second), tokens(first));
    let mut mine = edits(&o, &matching(&b, &o)?, b.len());
    let mut all = edits(&t, &matching(&b, &t)?, b.len());
    for y in &mut all {
        let mut k = 0;
        while k < mine.len() {
            if y.s == y.e && mine[k].s < y.s && y.s < mine[k].e {
                let (xs, xe) = (mine[k].s, mine[k].e);
                let _ = slide(y, &b, xe) || slide(y, &b, xs);
            }
            if mine[k].s == mine[k].e && y.s < mine[k].s && mine[k].s < y.e {
                let (ys, ye) = (y.s, y.e);
                let _ = slide(&mut mine[k], &b, ye) || slide(&mut mine[k], &b, ys);
            }
            let x = &mine[k];
            if x.s == y.s && x.e == y.e && same(&x.repl, &y.repl) {
                mine.remove(k);
                continue;
            }
            if x.s == x.e && y.s == y.e && x.s == y.s {
                if !(insertable(&x.repl) && insertable(&y.repl)) {
                    return None;
                }
                let x = mine.remove(k);
                if y.repl.last().is_some_and(|t| t.child().is_some())
                    && x.repl.first().is_some_and(|t| t.child().is_some())
                {
                    let run = b[..y.s].iter().rev().take_while(|t| t.blank()).count();
                    y.repl.extend_from_slice(&b[y.s - run..y.s]);
                }
                y.repl.extend(x.repl);
                continue;
            }
            // Two deletions (nothing but blank lines left in their place)
            // that share only blank lines, such as two neighbouring
            // definitions each deleted with the blank line between them:
            // one deletion of both.
            if x.s < y.e
                && y.s < x.e
                && x.repl.iter().all(Token::blank)
                && y.repl.iter().all(Token::blank)
                && b[x.s.max(y.s)..x.e.min(y.e)].iter().all(Token::blank)
            {
                // The blank lines both deleted were each side's own: as
                // many more go from right before the two (or after).
                let mut shared = x.e.min(y.e) - x.s.max(y.s);
                let x = mine.remove(k);
                y.s = y.s.min(x.s);
                y.e = y.e.max(x.e);
                if x.repl.len() < y.repl.len() {
                    y.repl = x.repl;
                }
                while shared > 0 && y.s > 0 && b[y.s - 1].blank() {
                    y.s -= 1;
                    shared -= 1;
                }
                while shared > 0 && y.e < b.len() && b[y.e].blank() {
                    y.e += 1;
                    shared -= 1;
                }
                k = 0;
                continue;
            }
            if x.s < y.e && y.s < x.e
                || x.s == x.e && y.s < x.s && x.s < y.e
                || y.s == y.e && x.s < y.s && y.s < x.e
            {
                return None;
            }
            k += 1;
        }
    }
    all.extend(mine);
    all.sort_by_key(|x| (x.s, x.e));
    let mut out: Vec<Token> = Vec::new();
    let mut at = 0;
    for x in all {
        // Edits that still overlap are a conflict. Joining two deletions
        // above can grow one side's edit over another edit of that same
        // side, which the loop only checks against the other side's.
        if x.s < at {
            return None;
        }
        out.extend_from_slice(&b[at..x.s]);
        out.extend(x.repl);
        at = x.e;
    }
    out.extend_from_slice(&b[at..]);
    let text: String = out
        .iter()
        .map(|t| {
            if t.child().is_some() {
                "\u{1}"
            } else {
                t.key.as_str()
            }
        })
        .collect();
    for (i, _) in text.match_indices('\u{1}') {
        let before = text[..i].rsplit('\n').next().unwrap_or("");
        let after = text[i + 1..].split('\n').next().unwrap_or("");
        let after = after.trim_start();
        if !before.trim().is_empty() || !(after.is_empty() || after.starts_with('#')) {
            return None;
        }
    }
    let parts: Vec<Part> = out.into_iter().flat_map(|t| t.parts).collect();
    // One definition placed twice (both sides added it, one in place of a
    // definition it deleted and the other next to that one): placed once,
    // where it comes first. Its text is merged once either way.
    let mut seen = std::collections::BTreeSet::new();
    let mut again = std::collections::BTreeSet::new();
    for (i, p) in parts.iter().enumerate() {
        if let Part::Child(k) = p
            && !seen.insert(*k)
        {
            again.insert(i);
        }
    }
    if again.is_empty() {
        return Some(parts);
    }
    Some(without(&parts, &again))
}

/// `parts` without the definitions at indexes `drop`, each with its own
/// line (its indentation and line end) and one blank line next to it, so
/// the definitions around it keep one blank line between them.
pub(crate) fn without(parts: &[Part], drop: &std::collections::BTreeSet<usize>) -> Vec<Part> {
    let mut out: Vec<Part> = Vec::new();
    let mut pending = false;
    // The own text so far ends in a blank line.
    let ends_blank = |out: &[Part]| match out.last() {
        Some(Part::Lit(s)) => s.ends_with("\n\n") || s == "\n",
        _ => false,
    };
    let pop_newline = |out: &mut Vec<Part>| {
        if let Some(Part::Lit(s)) = out.last_mut() {
            s.pop();
        }
    };
    for (i, p) in parts.iter().enumerate() {
        match p {
            Part::Child(_) if drop.contains(&i) => {
                if let Some(Part::Lit(s)) = out.last_mut() {
                    while s.ends_with(' ') || s.ends_with('\t') {
                        s.pop();
                    }
                }
                pending = true;
            }
            Part::Child(_) => out.push(p.clone()),
            Part::Lit(s) => {
                let mut s = s.as_str();
                if pending {
                    pending = false;
                    // Its line end, then one blank line.
                    let t = s.trim_start_matches([' ', '\t']);
                    if let Some(r) = t.strip_prefix('\n') {
                        s = r;
                    }
                    let before = ends_blank(&out) || out.is_empty();
                    let after = s.starts_with('\n');
                    if after && (before || !out.is_empty()) {
                        s = &s[1..];
                    } else if before && !out.is_empty() {
                        pop_newline(&mut out);
                    }
                }
                match out.last_mut() {
                    Some(Part::Lit(a)) => a.push_str(s),
                    _ => out.push(Part::Lit(s.to_string())),
                }
            }
        }
    }
    if pending && ends_blank(&out) {
        pop_newline(&mut out);
    }
    out.retain(|p| !matches!(p, Part::Lit(s) if s.is_empty()));
    out
}

// ---------------------------------------------------------------------------
// The merge of three versions.

/// How each of the three versions was split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// By the syntax tree: all three parse.
    Syntax,
    /// By layout (`--layout`): one or more didn't parse.
    Layout,
    /// Not split: a line merge.
    Lines,
}

/// The result of a merge.
#[derive(Debug)]
pub struct Merged {
    /// The merged text, with conflict markers where it has conflicts.
    pub text: String,
    /// One line per conflict: `Cart#total/0: both changed it`.
    pub conflicts: Vec<String>,
    /// How it was split.
    pub split: Split,
    /// Why it wasn't split by its syntax tree (which version didn't parse
    /// and the first error).
    pub unparsed: Vec<String>,
    /// Types (or the file) whose own text was merged line by line.
    pub line_merged: Vec<String>,
    /// Definitions both sides changed, merged as a rename on one side.
    pub renames: Vec<String>,
    /// Conflict hunks in all.
    pub hunks: usize,
}

/// Merge options.
pub struct Options {
    /// Labels for the markers: ours, base, theirs.
    pub labels: [String; 3],
    /// Marker length (7).
    pub marker: usize,
    /// Split versions that don't parse by layout instead of line merging.
    pub layout: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            labels: ["ours".into(), "base".into(), "theirs".into()],
            marker: 7,
            layout: false,
        }
    }
}

/// Which node of each version an identity is.
#[derive(Clone, Debug, Default)]
struct Ident {
    at: [Option<usize>; 3],
}

const B: usize = 0;
const O: usize = 1;
const T: usize = 2;

/// Matches the three versions' definitions: by key, then renames.
fn identities(trees: &[Tree; 3]) -> (Vec<Ident>, [Vec<usize>; 3]) {
    let mut ids: Vec<Ident> = Vec::new();
    let mut of: [Vec<usize>; 3] = [
        vec![usize::MAX; trees[B].nodes.len()],
        vec![usize::MAX; trees[O].nodes.len()],
        vec![usize::MAX; trees[T].nodes.len()],
    ];
    let mut by_key: BTreeMap<String, usize> = BTreeMap::new();
    for (n, node) in trees[B].nodes.iter().enumerate() {
        let mut id = Ident::default();
        id.at[B] = Some(n);
        of[B][n] = ids.len();
        by_key.insert(node.key.clone(), ids.len());
        ids.push(id);
    }
    let mut added: BTreeMap<String, usize> = BTreeMap::new();
    for s in [O, T] {
        let mut left = Vec::new();
        for (n, node) in trees[s].nodes.iter().enumerate() {
            match by_key.get(&node.key) {
                Some(&i) if ids[i].at[s].is_none() => {
                    ids[i].at[s] = Some(n);
                    of[s][n] = i;
                }
                _ => left.push(n),
            }
        }
        // Renames: a function gone on this side, and one new function of the
        // same kind and body in its place, each the only one.
        let gone: Vec<usize> = (0..trees[B].nodes.len())
            .filter(|&b| ids[of[B][b]].at[s].is_none())
            .collect();
        // Counted once by kind and body, not by comparing each new one
        // with every other: renaming N functions was 2*N^2 comparisons,
        // each cloning a hash.
        let sig = |nd: &Node| (nd.kind, nd.body_hash.clone());
        let mut gone_by: BTreeMap<(&str, String), Vec<usize>> = BTreeMap::new();
        for &b in &gone {
            let nd = &trees[B].nodes[b];
            if !nd.draft {
                gone_by.entry(sig(nd)).or_default().push(b);
            }
        }
        let mut left_by: BTreeMap<(&str, String), usize> = BTreeMap::new();
        for &m in &left {
            *left_by.entry(sig(&trees[s].nodes[m])).or_default() += 1;
        }
        let mut rest = Vec::new();
        for &n in &left {
            let nd = &trees[s].nodes[n];
            if DEF_KINDS.contains(&nd.kind) && !nd.draft {
                let key = sig(nd);
                let cands = gone_by.get(&key).map_or(&[][..], Vec::as_slice);
                let back = left_by.get(&key).copied().unwrap_or(0);
                if let [b] = cands[..]
                    && back == 1
                {
                    let i = of[B][b];
                    if ids[i].at[s].is_none() {
                        ids[i].at[s] = Some(n);
                        of[s][n] = i;
                        continue;
                    }
                }
            }
            rest.push(n);
        }
        for n in rest {
            let key = trees[s].nodes[n].key.clone();
            if s == T
                && let Some(&i) = added.get(&key)
                && ids[i].at[T].is_none()
            {
                ids[i].at[T] = Some(n);
                of[T][n] = i;
                continue;
            }
            let mut id = Ident::default();
            id.at[s] = Some(n);
            of[s][n] = ids.len();
            if s == O {
                added.insert(key, ids.len());
            }
            ids.push(id);
        }
    }
    (ids, of)
}

/// A definition's merged text, or why there's none.
#[derive(Clone, Debug)]
enum Out {
    Text(String),
    /// Deleted (by one side, the other left it as it was, or by both).
    Gone,
    /// Changed on one side, deleted on the other: no one text.
    Undecided,
}

struct Merger<'a> {
    trees: &'a [Tree; 3],
    ids: Vec<Ident>,
    of: [Vec<usize>; 3],
    opts: &'a Options,
    memo: BTreeMap<usize, Out>,
    conflicts: Vec<String>,
    line_merged: Vec<String>,
    renames: Vec<String>,
    hunks: usize,
    errors: Vec<String>,
}

impl Merger<'_> {
    fn node(&self, id: usize, s: usize) -> Option<&Node> {
        self.ids[id].at[s].map(|n| &self.trees[s].nodes[n])
    }

    fn key(&self, id: usize) -> String {
        [B, O, T]
            .iter()
            .find_map(|&s| self.node(id, s).map(|n| n.key.clone()))
            .unwrap_or_default()
    }

    /// A conflict over one definition: both texts between markers, at the
    /// definition's indentation.
    fn block(&mut self, id: usize, why: &str) -> Out {
        let m = self.opts.marker;
        let o = self
            .node(id, O)
            .map(|n| format!("{}{}\n", n.indent, n.text));
        let t = self
            .node(id, T)
            .map(|n| format!("{}{}\n", n.indent, n.text));
        let text = format!(
            "{} {}\n{}{}\n{}{} {}",
            "<".repeat(m),
            self.opts.labels[0],
            o.unwrap_or_default(),
            "=".repeat(m),
            t.unwrap_or_default(),
            ">".repeat(m),
            self.opts.labels[2],
        );
        let key = self.key(id);
        self.conflicts.push(format!("{key}: {why}"));
        self.hunks += 1;
        Out::Text(text)
    }

    fn merged(&mut self, id: usize) -> Out {
        if let Some(o) = self.memo.get(&id) {
            return o.clone();
        }
        let out = self.merge_one(id);
        self.memo.insert(id, out.clone());
        out
    }

    fn merge_one(&mut self, id: usize) -> Out {
        let (b, o, t) = (
            self.node(id, B).cloned(),
            self.node(id, O).cloned(),
            self.node(id, T).cloned(),
        );
        match (b, o, t) {
            (Some(b), Some(o), Some(t)) => {
                if o.text == t.text {
                    return Out::Text(o.text);
                }
                if b.parts.is_some() && o.parts.is_some() && t.parts.is_some() {
                    if o.text == b.text {
                        return Out::Text(t.text);
                    }
                    if t.text == b.text {
                        return Out::Text(o.text);
                    }
                    return self.holder(Some(id));
                }
                if o.text == b.text {
                    return Out::Text(t.text);
                }
                if t.text == b.text {
                    return Out::Text(o.text);
                }
                // Both changed it: one side only renamed it (and the other
                // kept its name)? Comments don't count in the hashes:
                // when the renaming side changed one too (its
                // doc comment included), the other side's text under the
                // new name is merged with it line by line, so that comment
                // isn't lost; a clash there is a conflict.
                for (r, other) in [(&o, &t), (&t, &o)] {
                    if r.key != b.key
                        && other.key == b.key
                        && r.body_hash == b.body_hash
                        && r.sig_hash == b.sig_hash
                        && let Some(text) = renamed(&other.text, &b.name, &r.name)
                    {
                        if comments_of(&r.text) == comments_of(&b.text) {
                            self.renames.push(format!("{} -> {}", b.key, r.key));
                            return Out::Text(text);
                        }
                        let Some(base) = renamed(&b.text, &b.name, &r.name) else {
                            continue;
                        };
                        let (ours, theirs) = if std::ptr::eq(r, &o) {
                            (&r.text, &text)
                        } else {
                            (&text, &r.text)
                        };
                        if let Ok((merged, 0)) = line_merge(&base, ours, theirs, self.opts) {
                            self.renames.push(format!("{} -> {}", b.key, r.key));
                            return Out::Text(merged);
                        }
                    }
                }
                let why = if o.draft || t.draft {
                    "both changed it (one half-typed)"
                } else {
                    "both changed it"
                };
                self.block(id, why)
            }
            (None, Some(o), Some(t)) => {
                if o.text == t.text {
                    Out::Text(o.text)
                } else {
                    self.block(id, "both added it, differently")
                }
            }
            (None, Some(x), None) | (None, None, Some(x)) => Out::Text(x.text),
            (Some(b), Some(x), None) | (Some(b), None, Some(x)) => {
                if x.text == b.text {
                    Out::Gone
                } else {
                    let key = self.key(id);
                    self.conflicts
                        .push(format!("{key}: changed on one side, deleted on the other"));
                    Out::Undecided
                }
            }
            (Some(_), None, None) | (None, None, None) => Out::Gone,
        }
    }

    /// The parts of holder `id` (`None`: the file) on side `s`, with
    /// identities for children.
    fn parts(&self, id: Option<usize>, s: usize) -> Option<Vec<Part>> {
        let ps = match id {
            None => &self.trees[s].top,
            Some(id) => self.node(id, s)?.parts.as_ref()?,
        };
        Some(
            ps.iter()
                .map(|p| match p {
                    Part::Lit(x) => Part::Lit(x.clone()),
                    Part::Child(n) => Part::Child(self.of[s][*n]),
                })
                .collect(),
        )
    }

    /// Writes parts out, each definition as `child` gives it.
    fn render(
        &mut self,
        parts: &[Part],
        mut child: impl FnMut(&mut Self, usize) -> String,
    ) -> String {
        let mut out = String::new();
        for p in parts {
            match p {
                Part::Lit(s) => out.push_str(s),
                Part::Child(c) => {
                    let t = child(self, *c);
                    if t.starts_with(&"<".repeat(self.opts.marker)) {
                        // Markers start their lines.
                        while out.ends_with(' ') || out.ends_with('\t') {
                            out.pop();
                        }
                        if !(out.is_empty() || out.ends_with('\n')) {
                            out.push('\n');
                        }
                    }
                    out.push_str(&t);
                }
            }
        }
        out
    }

    /// The key a definition's merged text has: a side's new key when one
    /// side renamed it, else the one it has.
    fn result_key(&self, id: usize) -> String {
        let base = self.node(id, B).map(|n| n.key.clone());
        for s in [O, T] {
            if let Some(n) = self.node(id, s)
                && Some(&n.key) != base.as_ref()
            {
                return n.key.clone();
            }
        }
        base.unwrap_or_else(|| self.key(id))
    }

    /// A merged holder's parts with no key placed twice. Two definitions
    /// (two identities) end up with one key when one side renamed `b` to
    /// `c` (or replaced it with a `c` of the same body) and the other added
    /// `c` beside `b`: the same text is placed once (where it comes first),
    /// different texts are a conflict, in the first one's place.
    fn once_per_key(&mut self, parts: &[Part]) -> Vec<Part> {
        let mut first: BTreeMap<String, usize> = BTreeMap::new();
        let mut drop = std::collections::BTreeSet::new();
        for (i, p) in parts.iter().enumerate() {
            let Part::Child(c) = p else { continue };
            let Out::Text(text) = self.merged(*c) else {
                continue;
            };
            if text.is_empty() {
                continue;
            }
            let key = self.result_key(*c);
            let Some(&at) = first.get(&key) else {
                first.insert(key, i);
                continue;
            };
            let Part::Child(f) = parts[at] else { continue };
            let Out::Text(ft) = self.merged(f) else {
                continue;
            };
            drop.insert(i);
            if ft != text {
                let m = self.opts.marker;
                let indent = [O, T, B]
                    .iter()
                    .find_map(|&s| self.node(f, s).map(|n| n.indent.clone()))
                    .unwrap_or_default();
                let block = format!(
                    "{} {}\n{indent}{ft}\n{}\n{indent}{text}\n{} {}",
                    "<".repeat(m),
                    self.opts.labels[0],
                    "=".repeat(m),
                    ">".repeat(m),
                    self.opts.labels[2],
                );
                self.conflicts
                    .push(format!("{key}: placed twice, with different texts"));
                self.hunks += 1;
                self.memo.insert(f, Out::Text(block));
            }
        }
        if drop.is_empty() {
            return parts.to_vec();
        }
        without(parts, &drop)
    }

    /// The merge of a type's own text and what's in it (`None`: the file).
    fn holder(&mut self, id: Option<usize>) -> Out {
        let (Some(b), Some(o), Some(t)) = (self.parts(id, B), self.parts(id, O), self.parts(id, T))
        else {
            return Out::Undecided;
        };
        let merged = merge3(&b, &o, &t);
        // Every definition any side places here, merged.
        let mut undecided = false;
        for p in b.iter().chain(&o).chain(&t) {
            if let Part::Child(c) = p
                && matches!(self.merged(*c), Out::Undecided)
            {
                undecided = true;
            }
        }
        if let (Some(m), false) = (&merged, undecided) {
            let m = self.once_per_key(m);
            let text = self.render(&m, |me, c| match me.merged(c) {
                Out::Text(t) => t,
                _ => String::new(),
            });
            return Out::Text(text);
        }
        // Line by line, every definition written as merged (or as each side
        // has it, where there's no one text).
        let name = id.map_or_else(|| "the file".to_string(), |i| self.key(i));
        self.line_merged.push(name.clone());
        let mut texts = Vec::new();
        for (s, ps) in [(B, &b), (O, &o), (T, &t)] {
            let text = self.render(ps, |me, c| match me.merged(c) {
                Out::Text(t) => t,
                _ => me.node(c, s).map(|n| n.text.clone()).unwrap_or_default(),
            });
            texts.push(text);
        }
        match line_merge(&texts[0], &texts[1], &texts[2], self.opts) {
            Ok((text, n)) => {
                if n > 0 {
                    self.conflicts
                        .push(format!("{name}: its own text, line by line ({n} hunks)"));
                    self.hunks += n;
                }
                Out::Text(text)
            }
            Err(e) => {
                self.errors.push(e);
                Out::Undecided
            }
        }
    }
}

/// `text` (a function) with its name `old` in its header made `new`.
fn renamed(text: &str, old: &str, new: &str) -> Option<String> {
    for lead in ["def self.", "def "] {
        if let Some(at) = text.find(lead) {
            let from = at + lead.len();
            if text[from..].starts_with(old) {
                return Some(format!(
                    "{}{new}{}",
                    &text[..from],
                    &text[from + old.len()..]
                ));
            }
        }
    }
    None
}

/// `git merge-file` on three texts: the result and how many conflicts.
pub(crate) fn line_merge(
    base: &str,
    ours: &str,
    theirs: &str,
    opts: &Options,
) -> Result<(String, usize), String> {
    // A fresh folder only this user can enter: the temporary folder is
    // the shared /tmp on Linux, where a predictable name let another user
    // make it first, read every version and plant symlinks the writes
    // below followed.
    let tmp = std::env::temp_dir();
    let dir = crate::native::fresh_private_dir(&tmp, "rain-merge")
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    let w = |name: &str, t: &str| -> Result<PathBuf, String> {
        let p = dir.join(name);
        std::fs::write(&p, t).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(p)
    };
    let (pb, po, pt) = (w("base", base)?, w("ours", ours)?, w("theirs", theirs)?);
    let out = std::process::Command::new("git")
        .arg("merge-file")
        .arg("-p")
        .arg(format!("--marker-size={}", opts.marker))
        .args([
            "-L",
            &opts.labels[0],
            "-L",
            &opts.labels[1],
            "-L",
            &opts.labels[2],
        ])
        .arg(&po)
        .arg(&pb)
        .arg(&pt)
        .output();
    let _ = std::fs::remove_dir_all(&dir);
    let out = out.map_err(|e| format!("git merge-file: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    if !(0..=127).contains(&code) {
        return Err(format!(
            "git merge-file failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text =
        String::from_utf8(out.stdout).map_err(|_| "git merge-file: not UTF-8".to_string())?;
    Ok((text, code as usize))
}

/// Merges three versions of a file.
pub fn merge(base: &str, ours: &str, theirs: &str, opts: &Options) -> Result<Merged, String> {
    let lines = |unparsed: Vec<String>| -> Result<Merged, String> {
        let (text, n) = line_merge(base, ours, theirs, opts)?;
        Ok(Merged {
            text,
            conflicts: if n > 0 {
                vec![format!("the file, line by line ({n} hunks)")]
            } else {
                Vec::new()
            },
            split: Split::Lines,
            unparsed,
            line_merged: vec!["the file".into()],
            renames: Vec::new(),
            hunks: n,
        })
    };
    // Nothing to merge.
    if ours == theirs || base == theirs {
        return Ok(trivial(ours, Split::Syntax));
    }
    if base == ours {
        return Ok(trivial(theirs, Split::Syntax));
    }
    let names = ["base", "ours", "theirs"];
    let mut unparsed = Vec::new();
    let mut trees = Vec::new();
    for (i, t) in [base, ours, theirs].iter().enumerate() {
        match split(t) {
            Ok(tr) => trees.push(Some(tr)),
            Err(e) => {
                unparsed.push(format!("{}: {e}", names[i]));
                trees.push(None);
            }
        }
    }
    let (trees, how): ([Tree; 3], Split) = if unparsed.is_empty() {
        let mut it = trees.into_iter().map(Option::unwrap);
        (
            [it.next().unwrap(), it.next().unwrap(), it.next().unwrap()],
            Split::Syntax,
        )
    } else if opts.layout {
        let mut out = Vec::new();
        for (i, t) in [base, ours, theirs].iter().enumerate() {
            match split_layout(t) {
                Ok(tr) => out.push(tr),
                Err(e) => {
                    unparsed.push(format!("{} (layout): {e}", names[i]));
                    return lines(unparsed);
                }
            }
        }
        let mut it = out.into_iter();
        (
            [it.next().unwrap(), it.next().unwrap(), it.next().unwrap()],
            Split::Layout,
        )
    } else {
        return lines(unparsed);
    };
    let (ids, of) = identities(&trees);
    let mut m = Merger {
        trees: &trees,
        ids,
        of,
        opts,
        memo: BTreeMap::new(),
        conflicts: Vec::new(),
        line_merged: Vec::new(),
        renames: Vec::new(),
        hunks: 0,
        errors: Vec::new(),
    };
    let text = match m.holder(None) {
        Out::Text(t) => t,
        _ => {
            let mut why = unparsed;
            why.extend(m.errors);
            why.push("the file couldn't be merged by definition".into());
            return lines(why);
        }
    };
    if let Some(e) = m.errors.first() {
        return Err(e.clone());
    }
    // A clean merge of versions that parse must parse.
    if how == Split::Syntax && m.hunks == 0 && !rain_syntax::parse(FileId(0), &text).complete {
        return lines(vec!["the merged text didn't parse".into()]);
    }
    Ok(Merged {
        text,
        conflicts: m.conflicts,
        split: how,
        unparsed,
        line_merged: m.line_merged,
        renames: m.renames,
        hunks: m.hunks,
    })
}

// ---------------------------------------------------------------------------
// Drafts: the half-typed definitions of a file, and the file without them.

/// A half-typed definition: one that doesn't parse alone when the file is
/// split by layout (`--layout`'s drafts).
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    /// Its key, from its header (`Cart#total/0`).
    pub key: String,
    /// Its first and last lines (1-based), doc comment included.
    pub lines: (usize, usize),
    /// What took its place: `Some(key)` the reference's definition with
    /// that key, `None` nothing (left out).
    pub from: Option<String>,
}

/// A file with its drafts put back as the reference has them.
#[derive(Debug)]
pub struct Parked {
    pub text: String,
    pub drafts: Vec<Draft>,
}

/// Key without its arity and `~n`: `Cart#total/0` -> `Cart#total`.
fn name_key(key: &str) -> &str {
    let k = key.split('~').next().unwrap_or(key);
    match k.rfind('/') {
        Some(i) if k[i + 1..].chars().all(|c| c.is_ascii_digit()) && i + 1 < k.len() => &k[..i],
        _ => k,
    }
}

/// `text` with each draft replaced by `reference`'s definition of the same
/// key (else of the same name, when exactly one there has it and `text`
/// has none of that key), or left out with its line when the reference
/// has none (a new definition still being typed). Everything else stays as
/// `text` has it. A text that parses has no drafts and comes back as it
/// is. `Err` when `text` (or the reference) can't be split by layout.
pub fn park(text: &str, reference: Option<&str>) -> Result<Parked, String> {
    if rain_syntax::parse(FileId(0), text).complete {
        return Ok(Parked {
            text: text.to_string(),
            drafts: Vec::new(),
        });
    }
    let tree = split_layout(text)?;
    let refs = match reference {
        None => None,
        Some(r) => Some(match split(r) {
            Ok(t) => t,
            Err(_) => split_layout(r).map_err(|e| format!("the reference: {e}"))?,
        }),
    };
    let keys: std::collections::BTreeSet<&str> =
        tree.nodes.iter().map(|n| n.key.as_str()).collect();
    // Each node's first byte in `text`.
    let mut starts = vec![0usize; tree.nodes.len()];
    fn walk(tree: &Tree, parts: &[Part], mut at: usize, starts: &mut [usize]) -> usize {
        for p in parts {
            match p {
                Part::Lit(s) => at += s.len(),
                Part::Child(n) => {
                    starts[*n] = at;
                    let node = &tree.nodes[*n];
                    match &node.parts {
                        Some(ps) if !node.draft => {
                            walk(tree, ps, at, starts);
                        }
                        _ => {}
                    }
                    at += node.text.len();
                }
            }
        }
        at
    }
    walk(&tree, &tree.top, 0, &mut starts);
    let line_at = |b: usize| text[..b].matches('\n').count() + 1;
    let mut drafts = Vec::new();
    let mut put: BTreeMap<usize, Option<String>> = BTreeMap::new();
    for (n, node) in tree.nodes.iter().enumerate() {
        if !node.draft {
            continue;
        }
        let found = refs.as_ref().and_then(|r| {
            let live = |m: &&Node| !m.draft;
            r.nodes
                .iter()
                .filter(live)
                .find(|m| m.key == node.key)
                .or_else(|| {
                    let same: Vec<&Node> = r
                        .nodes
                        .iter()
                        .filter(live)
                        .filter(|m| {
                            name_key(&m.key) == name_key(&node.key)
                                && m.kind == node.kind
                                && !keys.contains(m.key.as_str())
                        })
                        .collect();
                    match same[..] {
                        [one] => Some(one),
                        _ => None,
                    }
                })
        });
        let s = starts[n];
        drafts.push(Draft {
            key: node.key.clone(),
            lines: (line_at(s), line_at(s + node.text.len())),
            from: found.map(|m| m.key.clone()),
        });
        put.insert(n, found.map(|m| m.text.clone()));
    }
    fn render(tree: &Tree, parts: &[Part], put: &BTreeMap<usize, Option<String>>) -> String {
        let mut level = Vec::new();
        let mut drop = std::collections::BTreeSet::new();
        for p in parts {
            match p {
                Part::Lit(s) => level.push(Part::Lit(s.clone())),
                Part::Child(n) => {
                    let node = &tree.nodes[*n];
                    let t = match put.get(n) {
                        Some(Some(r)) => r.clone(),
                        Some(None) => {
                            drop.insert(level.len());
                            level.push(Part::Child(*n));
                            continue;
                        }
                        None => match &node.parts {
                            Some(ps) => render(tree, ps, put),
                            None => node.text.clone(),
                        },
                    };
                    level.push(Part::Lit(t));
                }
            }
        }
        without(&level, &drop)
            .into_iter()
            .map(|p| match p {
                Part::Lit(s) => s,
                Part::Child(_) => String::new(),
            })
            .collect()
    }
    let out = render(&tree, &tree.top, &put);
    Ok(Parked { text: out, drafts })
}

/// `rain drafts`' arguments.
pub struct DraftArgs {
    pub file: PathBuf,
    pub from: Option<PathBuf>,
    pub output: Option<PathBuf>,
    pub path: Option<String>,
    pub quiet: bool,
}

/// `rain drafts FILE [--from REF] [-o OUT]`: names FILE's half-typed
/// definitions on stderr and, with `-o`, writes FILE without them (each
/// as REF has it, or left out); exits 0, or 2 when it couldn't.
pub fn drafts_command(a: DraftArgs) -> ExitCode {
    let name = rain_diagnostics::render::visible(
        a.path.clone().unwrap_or_else(|| crate::display(&a.file)),
    );
    let text = match read(&a.file) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let reference = match a.from.as_ref().map(|p| read(p)).transpose() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let parked = match park(&text, reference.as_deref()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: {name}: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(out) = &a.output {
        if out.as_os_str() == "-" {
            print!("{}", parked.text);
        } else if let Err(e) = std::fs::write(out, &parked.text) {
            eprintln!("error: {}: {e}", crate::display(out));
            return ExitCode::from(2);
        }
    }
    if !a.quiet {
        eprintln!("rain drafts: {name}: {}", parked.drafts.len());
        for d in &parked.drafts {
            let what = match (&d.from, &a.from) {
                (Some(k), _) => format!("put back as the reference has {k}"),
                (None, Some(_)) => "left out (not in the reference)".to_string(),
                (None, None) => "left out".to_string(),
            };
            eprintln!(
                "  draft: {} (lines {}-{}): {what}",
                d.key, d.lines.0, d.lines.1
            );
        }
    }
    ExitCode::SUCCESS
}

fn trivial(text: &str, split: Split) -> Merged {
    Merged {
        text: text.to_string(),
        conflicts: Vec::new(),
        split,
        unparsed: Vec::new(),
        line_merged: Vec::new(),
        renames: Vec::new(),
        hunks: 0,
    }
}

// ---------------------------------------------------------------------------
// The command.

/// `rain merge`'s arguments.
pub struct Args {
    pub base: PathBuf,
    pub ours: PathBuf,
    pub theirs: PathBuf,
    pub output: Option<PathBuf>,
    pub labels: Vec<String>,
    pub path: Option<String>,
    pub marker_size: usize,
    pub layout: bool,
    pub quiet: bool,
}

fn read(p: &Path) -> Result<String, String> {
    std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", crate::display(p)))
}

/// `rain merge BASE OURS THEIRS`: writes the merge into OURS (or `-o`);
/// exits 0 when it's clean, 1 with conflicts, 2 when it couldn't merge.
pub fn command(a: Args) -> ExitCode {
    let t0 = std::time::Instant::now();
    let texts = (read(&a.base), read(&a.ours), read(&a.theirs));
    let (base, ours, theirs) = match texts {
        (Ok(b), Ok(o), Ok(t)) => (b, o, t),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let mut opts = Options {
        marker: a.marker_size.max(1),
        layout: a.layout,
        ..Options::default()
    };
    for (i, l) in a.labels.iter().take(3).enumerate() {
        opts.labels[i] = l.clone();
    }
    // Git's %P is the file's name in the repository, which may hold
    // control characters: shown, not sent to the terminal.
    let name = rain_diagnostics::render::visible(
        a.path.clone().unwrap_or_else(|| crate::display(&a.ours)),
    );
    let m = match merge(&base, &ours, &theirs, &opts) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {name}: {e}");
            return ExitCode::from(2);
        }
    };
    let out = a.output.clone().unwrap_or_else(|| a.ours.clone());
    if out.as_os_str() == "-" {
        print!("{}", m.text);
    } else if let Err(e) = std::fs::write(&out, &m.text) {
        eprintln!("error: {}: {e}", crate::display(&out));
        return ExitCode::from(2);
    }
    if !a.quiet {
        let how = match m.split {
            Split::Syntax => "by definition",
            Split::Layout => "by definition, split by layout",
            Split::Lines => "line by line",
        };
        eprintln!("rain merge: {name}: merged {how}");
        for u in &m.unparsed {
            eprintln!("  doesn't parse: {u}");
        }
        for r in &m.renames {
            eprintln!("  renamed: {r}");
        }
        for c in &m.conflicts {
            eprintln!("  conflict: {c}");
        }
    }
    if let Ok(log) = std::env::var("RAIN_MERGE_LOG")
        && !log.is_empty()
    {
        let rec = serde_json::json!({
            "path": name,
            "split": format!("{:?}", m.split).to_lowercase(),
            "unparsed": m.unparsed,
            "conflicts": m.conflicts,
            "line_merged": m.line_merged,
            "renames": m.renames,
            "hunks": m.hunks,
            "ms": t0.elapsed().as_millis() as u64,
        });
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log)
        {
            let _ = writeln!(f, "{rec}");
        }
    }
    ExitCode::from(if m.hunks > 0 { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(spec: &[&str]) -> Vec<Part> {
        spec.iter()
            .map(|s| match s.strip_prefix('@') {
                Some(id) => Part::Child(id.parse().unwrap()),
                None => Part::Lit(s.to_string()),
            })
            .collect()
    }

    fn text(parts: &[Part]) -> String {
        parts
            .iter()
            .map(|x| match x {
                Part::Lit(s) => s.clone(),
                Part::Child(id) => format!("<{id}>"),
            })
            .collect()
    }

    // The code store trial's tests (store/merge.rs), with ours first where
    // both add at one place.

    /// Audit T-10: types nested past [`MAX_NESTING`] are merged whole, so
    /// the work no longer grows with depth times size.
    #[test]
    fn deep_nesting_is_merged_whole_past_the_limit() {
        let nest = |n: usize, extra: &str| {
            let mut s = String::new();
            for i in 0..n {
                s.push_str(&format!("{}module M{i}\n", "  ".repeat(i)));
            }
            s.push_str(&format!("{}{extra}\n", "  ".repeat(n)));
            for i in (0..n).rev() {
                s.push_str(&format!("{}end\n", "  ".repeat(i)));
            }
            s
        };
        let t = split(&nest(40, "X = 1")).unwrap();
        assert_eq!(t.nodes.len(), MAX_NESTING + 1, "split no deeper");
        let opts = Options::default();
        let (b, o, th) = (nest(40, "X = 1"), nest(40, "X = 2"), nest(40, "X = 1"));
        assert_eq!(merge(&b, &o, &th, &opts).unwrap().text, o);
    }

    /// Audit T-5: the matching table is bounded; a holder whose sides
    /// differ in more than about 4,000 by 4,000 tokens goes to the line
    /// merge instead of asking for n*k cells (40 GB at 100,000 lines).
    #[test]
    fn huge_differences_are_left_to_the_line_merge() {
        let lines = |f: &dyn Fn(usize) -> String| -> Vec<Part> {
            (0..6000).map(|i| Part::Lit(f(i))).collect()
        };
        let base = lines(&|i| format!("# base {i}\n"));
        let ours = lines(&|i| {
            if i % 2 == 1 {
                format!("# ours {i}\n")
            } else {
                format!("# base {i}\n")
            }
        });
        assert!(merge3(&base, &ours, &base).is_none());
        // Small ones still merge token by token.
        let (b, o) = (&base[..200], &ours[..200]);
        assert_eq!(merge3(b, o, b).as_deref().map(text), Some(text(o)));
    }

    #[test]
    fn two_sides_adding_at_the_end_of_a_type_keep_both() {
        let base = p(&["struct A\n  ", "@1", "\nend\n"]);
        let ours = p(&["struct A\n  ", "@1", "\n\n  ", "@2", "\nend\n"]);
        let theirs = p(&["struct A\n  ", "@1", "\n\n  ", "@3", "\nend\n"]);
        let m = merge3(&base, &ours, &theirs).unwrap();
        assert_eq!(text(&m), "struct A\n  <1>\n\n  <2>\n\n  <3>\nend\n");
    }

    #[test]
    fn one_side_removing_and_the_other_adding_merge() {
        let base = p(&["struct A\n  ", "@1", "\n\n  ", "@2", "\nend\n"]);
        let ours = p(&["struct A\n  ", "@1", "\nend\n"]);
        let theirs = p(&[
            "struct A\n  ",
            "@1",
            "\n\n  ",
            "@2",
            "\n\n  ",
            "@3",
            "\nend\n",
        ]);
        let m = merge3(&base, &ours, &theirs).unwrap();
        assert_eq!(text(&m), "struct A\n  <1>\n\n  <3>\nend\n");
    }

    #[test]
    fn both_changing_one_line_of_the_holder_is_a_conflict() {
        let base = p(&["struct A\n  getter x : Int64\n  ", "@1", "\nend\n"]);
        let ours = p(&["struct A\n  getter x : Int32\n  ", "@1", "\nend\n"]);
        let theirs = p(&["struct A\n  getter x : String\n  ", "@1", "\nend\n"]);
        assert!(merge3(&base, &ours, &theirs).is_none());
    }

    /// One side deletes a definition and the blank lines around it while
    /// the other moves it to the end: the two sides' blank-line deletions
    /// joined into one that covered the moving side's insertion, and
    /// putting the edits together panicked on a slice that ran backwards.
    /// It's a conflict now, left to the line merge.
    #[test]
    fn a_joined_deletion_over_an_insertion_is_a_conflict() {
        let base = "def a\nend\n\ndef p\nend\n\n\nputs 1\n\n\n\n\n\n";
        let ours = "def a\nend\n\n\n\nputs 1\n\n\n\n\n\n\n\ndef p\nend";
        let theirs = "def a\nend\n\n\nputs 1\n\n\n\n\n\n";
        let m = merge(base, ours, theirs, &Options::default()).unwrap();
        assert!(!m.conflicts.is_empty(), "{:?}", m.text);
        assert!(
            m.text.contains("puts 1") && m.text.contains("def p"),
            "{}",
            m.text
        );
    }

    #[test]
    fn fields_added_at_one_place_are_a_conflict() {
        let base = p(&["struct A\n  getter x : Int64\nend\n"]);
        let ours = p(&["struct A\n  getter x : Int64\n  getter y : Int64\nend\n"]);
        let theirs = p(&["struct A\n  getter x : Int64\n  getter z : Int64\nend\n"]);
        assert!(merge3(&base, &ours, &theirs).is_none());
    }

    #[test]
    fn different_lines_of_the_holder_merge() {
        let base = p(&["# a\nstruct A\n  getter x : Int64\n  ", "@1", "\nend\n"]);
        let ours = p(&["# b\nstruct A\n  getter x : Int64\n  ", "@1", "\nend\n"]);
        let theirs = p(&[
            "# a\nstruct A\n  getter x : Int32\n  ",
            "@1",
            "\n\n  ",
            "@2",
            "\nend\n",
        ]);
        let m = merge3(&base, &ours, &theirs).unwrap();
        assert_eq!(
            text(&m),
            "# b\nstruct A\n  getter x : Int32\n  <1>\n\n  <2>\nend\n"
        );
    }

    #[test]
    fn definitions_stay_matched_to_themselves() {
        // Ours deletes 14 and adds 20 at the end; theirs adds 12 before 16.
        let base = p(&["h\n\n", "@10", "\n\n", "@14", "\n\n", "@16", "\n"]);
        let ours = p(&["h\n\n", "@10", "\n\n", "@16", "\n\n", "@20", "\n"]);
        let theirs = p(&[
            "h\n\n", "@10", "\n\n", "@14", "\n\n", "@12", "\n\n", "@16", "\n",
        ]);
        let m = merge3(&base, &ours, &theirs).unwrap();
        assert_eq!(text(&m), "h\n\n<10>\n\n<12>\n\n<16>\n\n<20>\n");
    }

    #[test]
    fn two_definitions_added_at_one_place_get_the_blank_lines_between() {
        let base = p(&["h\n\n", "@10", "\n\n\n"]);
        let ours = p(&["h\n\n", "@10", "\n\n", "@20", "\n"]);
        let theirs = p(&["h\n\n", "@10", "\n\n", "@16", "\n"]);
        let m = merge3(&base, &ours, &theirs).unwrap();
        assert_eq!(text(&m), "h\n\n<10>\n\n<20>\n\n<16>\n");
    }

    #[test]
    fn a_merge_never_puts_text_on_a_definitions_lines() {
        let base = p(&["struct A\n  ", "@1", "\nend\n"]);
        let ours = p(&["struct A\n  ", "@1", "end\n"]);
        let theirs = p(&["# A\nstruct A\n  ", "@1", "\nend\n"]);
        assert!(merge3(&base, &ours, &theirs).is_none());
    }

    #[test]
    fn a_merge_never_glues_two_definitions() {
        let base = p(&["h\n", "@1", "\n"]);
        let ours = p(&["h\n", "@1", "@2", "\n"]);
        let theirs = p(&["h\n", "@1", "\n\n", "@3", "\n"]);
        assert!(merge3(&base, &ours, &theirs).is_none());
    }

    #[test]
    fn a_definition_one_side_never_saw_is_kept() {
        // The trial's hidden-draft case: theirs has 9, ours never had it
        // (its base is without it) and added 5 before 2.
        let seen = p(&["struct A\n    ", "@1", "\n\n    ", "@2", "\n\n    \n  end"]);
        let ours = p(&[
            "struct A\n    ",
            "@1",
            "\n\n    ",
            "@5",
            "\n\n    ",
            "@2",
            "\n\n    \n  end",
        ]);
        let theirs = p(&[
            "struct A\n    ",
            "@1",
            "\n\n    ",
            "@2",
            "\n\n    ",
            "@9",
            "\n  end",
        ]);
        let m = merge3(&seen, &ours, &theirs).unwrap();
        assert_eq!(
            text(&m),
            "struct A\n    <1>\n\n    <5>\n\n    <2>\n\n    <9>\n  end"
        );
    }

    #[test]
    fn an_insertion_slides_out_of_the_other_sides_deletion() {
        let h = "struct R\n  ";
        let base = p(&[h, "@6", "\n\n  ", "@7", "\nend"]);
        let ours = p(&[h, "@6", "\nend"]);
        let theirs = p(&[h, "@6", "\n\n  ", "@7", "\n\n  ", "@11", "\nend"]);
        let m = merge3(&base, &ours, &theirs).unwrap();
        assert_eq!(text(&m), "struct R\n  <6>\n\n  <11>\nend");
    }

    // Whole files.

    fn mf(base: &str, ours: &str, theirs: &str) -> Merged {
        merge(base, ours, theirs, &Options::default()).unwrap()
    }

    const BASE: &str = "\
# Carts.
struct Cart
  getter items : Int64

  def total : Int64
    items * 2
  end

  def size : Int64
    items
  end
end

def tax_for(amount : Int64) : Int64
  amount // 10
end
";

    #[test]
    fn two_methods_added_at_the_end_of_a_type_both_stay_ours_first() {
        let ours = BASE.replace(
            "    items\n  end\nend",
            "    items\n  end\n\n  def a : Int64\n    1\n  end\nend",
        );
        let theirs = BASE.replace(
            "    items\n  end\nend",
            "    items\n  end\n\n  def b : Int64\n    2\n  end\nend",
        );
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert_eq!(m.split, Split::Syntax);
        assert!(m.text.contains(
            "    items\n  end\n\n  def a : Int64\n    1\n  end\n\n  def b : Int64\n    2\n  end\nend"
        ), "{}", m.text);
    }

    #[test]
    fn functions_added_at_the_end_of_the_file_both_stay() {
        let ours = format!("{BASE}\ndef a : Int64\n  1\nend\n");
        let theirs = format!("{BASE}\ndef b : Int64\n  2\nend\n");
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert!(
            m.text
                .ends_with("end\n\ndef a : Int64\n  1\nend\n\ndef b : Int64\n  2\nend\n"),
            "{}",
            m.text
        );
    }

    #[test]
    fn different_methods_changed_merge() {
        let ours = BASE.replace("items * 2", "items * 3");
        let theirs = BASE.replace("    items\n  end\nend", "    items + 0\n  end\nend");
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty());
        assert!(m.text.contains("items * 3") && m.text.contains("items + 0"));
    }

    #[test]
    fn neighbouring_lines_in_two_methods_merge() {
        // Git conflicts here: the changed lines are two apart.
        let ours = BASE.replace("    items * 2\n  end", "    items * 2\n    # a\n  end");
        let theirs = BASE.replace("  def size : Int64\n", "  # b\n  def size : Int64\n");
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty(), "{:?}\n{}", m.conflicts, m.text);
        assert!(
            m.text.contains("    # a\n  end\n\n  # b\n  def size"),
            "{}",
            m.text
        );
    }

    #[test]
    fn one_method_changed_by_both_is_a_conflict_around_it_only() {
        let ours = BASE.replace("items * 2", "items * 3");
        let theirs = BASE
            .replace("items * 2", "items * 4")
            .replace("amount // 10", "amount // 5");
        let m = mf(BASE, &ours, &theirs);
        assert_eq!(
            m.conflicts,
            vec!["Cart#total/0: both changed it".to_string()]
        );
        assert_eq!(m.hunks, 1);
        assert!(m.text.contains(
            "<<<<<<< ours\n  def total : Int64\n    items * 3\n  end\n=======\n  def total : Int64\n    items * 4\n  end\n>>>>>>> theirs\n"
        ), "{}", m.text);
        assert!(m.text.contains("amount // 5"));
    }

    #[test]
    fn the_same_change_on_both_sides_is_one() {
        let ours = BASE.replace("items * 2", "items * 3");
        let m = mf(BASE, &ours, &ours.replace("amount // 10", "amount // 10 "));
        assert!(m.conflicts.is_empty());
    }

    #[test]
    fn a_rename_and_a_change_to_the_body_merge() {
        let ours = BASE.replace("def tax_for(", "def tax_of(");
        let theirs = BASE.replace("amount // 10", "amount // 8");
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert!(
            m.text
                .contains("def tax_of(amount : Int64) : Int64\n  amount // 8\nend"),
            "{}",
            m.text
        );
        assert_eq!(m.renames, vec!["tax_for/1 -> tax_of/1".to_string()]);
    }

    /// Comments don't count in the body hash, so a rename that
    /// also edits a comment (a line of its own, a trailing one, its doc
    /// comment) is still a rename, and the other side's edit merges in.
    #[test]
    fn a_rename_with_a_comment_edit_is_still_a_rename() {
        let ours = BASE
            .replace("def tax_for(", "# The tax.\ndef tax_of(")
            .replace("  amount // 10\n", "  # tenth\n  amount // 10 # cents\n");
        let theirs = BASE.replace("items * 2", "items * 3");
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert!(m.text.contains("# The tax.\ndef tax_of("), "{}", m.text);
        assert!(m.text.contains("amount // 10 # cents"), "{}", m.text);
        assert!(!m.text.contains("tax_for"), "{}", m.text);
        assert!(m.text.contains("items * 3"), "{}", m.text);
        // Against a body change on the other side it's a rename (before,
        // "changed on one side and deleted on the other"): the next test.
        // The hashes themselves: a `#` in a string isn't a comment.
        let n = |t: &str| hashes("def", "f", t);
        assert_eq!(
            n("def f(x : Int64) : Int64\n  x # half\nend"),
            n("def f(x : Int64) : Int64\n  # first\n  x\nend")
        );
        assert_ne!(
            n("def f : String\n  \"a # b\"\nend"),
            n("def f : String\n  \"a # c\"\nend")
        );
    }

    /// The rename shortcut takes the other side's text under the new name:
    /// when the renaming side also changed a comment, the two are merged
    /// line by line so the comment isn't lost, and a clash is a conflict.
    #[test]
    fn a_rename_with_a_comment_edit_against_a_body_change_keeps_both() {
        let ours = BASE.replace(
            "def tax_for(amount : Int64) : Int64\n",
            "# The tax.\ndef tax_of(amount : Int64) : Int64\n",
        );
        let theirs = BASE.replace("amount // 10", "amount // 8");
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty(), "{:?}\n{}", m.conflicts, m.text);
        assert_eq!(m.renames, vec!["tax_for/1 -> tax_of/1".to_string()]);
        assert!(
            m.text
                .contains("# The tax.\ndef tax_of(amount : Int64) : Int64\n  amount // 8\nend"),
            "{}",
            m.text
        );
        // The comment on the line the other side changed: a conflict, with
        // both kept in it.
        let ours = BASE.replace(
            "def tax_for(amount : Int64) : Int64\n  amount // 10\n",
            "def tax_of(amount : Int64) : Int64\n  amount // 10 # cents\n",
        );
        let m = mf(BASE, &ours, &theirs);
        assert!(!m.conflicts.is_empty(), "{}", m.text);
        assert!(m.text.contains("# cents"), "{}", m.text);
        assert!(m.text.contains("amount // 8"), "{}", m.text);
    }

    #[test]
    fn deleting_one_method_while_the_other_side_changes_another_merges() {
        let ours = BASE.replace("\n  def size : Int64\n    items\n  end\n", "");
        let theirs = BASE.replace("items * 2", "items * 5");
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty(), "{:?}", m.conflicts);
        assert!(!m.text.contains("def size") && m.text.contains("items * 5"));
    }

    #[test]
    fn changed_on_one_side_and_deleted_on_the_other_is_a_conflict() {
        let ours = BASE.replace("\n  def size : Int64\n    items\n  end\n", "");
        let theirs = BASE.replace("    items\n  end\nend", "    items + 1\n  end\nend");
        let m = mf(BASE, &ours, &theirs);
        assert!(
            m.conflicts
                .iter()
                .any(|c| c.contains("Cart#size/0: changed on one side")),
            "{:?}",
            m.conflicts
        );
        assert!(m.hunks >= 1);
        assert!(m.text.contains("items + 1"));
    }

    #[test]
    fn fields_added_at_one_place_conflict_only_there() {
        let ours = BASE
            .replace(
                "getter items : Int64\n",
                "getter items : Int64\n  getter a : Int64\n",
            )
            .replace("items * 2", "items * 7");
        let theirs = BASE.replace(
            "getter items : Int64\n",
            "getter items : Int64\n  getter b : Int64\n",
        );
        let m = mf(BASE, &ours, &theirs);
        assert_eq!(m.line_merged, vec!["Cart".to_string()]);
        assert_eq!(m.hunks, 1);
        assert!(
            m.text.contains(
                "<<<<<<< ours\n  getter a : Int64\n=======\n  getter b : Int64\n>>>>>>> theirs\n"
            ),
            "{}",
            m.text
        );
        // The method ours changed is merged, outside the conflict.
        assert!(m.text.contains("items * 7"));
    }

    #[test]
    fn neighbouring_definitions_deleted_by_each_side_both_go() {
        // Each deletion takes the blank line between them (seen in
        // stress runs).
        let base =
            "def a : Int64\n  1\nend\n\ndef b : Int64\n  2\nend\n\ndef c : Int64\n  3\nend\n";
        let ours = "def a : Int64\n  1\nend\n\ndef b : Int64\n  2\nend\n";
        let theirs = "def a : Int64\n  1\nend\n\ndef c : Int64\n  3\nend\n";
        let m = mf(base, ours, theirs);
        assert!(m.conflicts.is_empty(), "{:?}\n{}", m.conflicts, m.text);
        assert_eq!(m.text, "def a : Int64\n  1\nend\n");
    }

    #[test]
    fn deleting_the_last_method_while_the_other_side_deletes_its_neighbour_and_adds_one() {
        // Seen in a stress run: ours deletes c (the
        // last), theirs deletes b and adds d after c.
        let base = "struct T
  def a : Int64
    1
  end

  def b : Int64
    2
  end

  def c : Int64
    3
  end
end
";
        let ours = "struct T
  def a : Int64
    1
  end

  def b : Int64
    2
  end
end
";
        let theirs = "struct T
  def a : Int64
    1
  end

  def c : Int64
    3
  end

  def d : Int64
    4
  end
end
";
        let m = mf(base, ours, theirs);
        assert!(m.conflicts.is_empty(), "{:?}\n{}", m.conflicts, m.text);
        assert_eq!(
            m.text,
            "struct T
  def a : Int64
    1
  end

  def d : Int64
    4
  end
end
"
        );
    }

    #[test]
    fn a_doc_comment_goes_with_its_definition() {
        let ours = BASE.replace("def tax_for", "# Tax.\ndef tax_for");
        let theirs = format!("{BASE}\n# B.\ndef b : Int64\n  2\nend\n");
        let m = mf(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty());
        assert!(m.text.contains("# Tax.\ndef tax_for") && m.text.contains("# B.\ndef b"));
    }

    #[test]
    fn a_version_that_doesnt_parse_is_merged_line_by_line() {
        let ours = BASE.replace("items * 2", "items * 2\n    x = compute(");
        let theirs = BASE.replace("amount // 10", "amount // 3");
        let m = mf(BASE, &ours, &theirs);
        assert_eq!(m.split, Split::Lines);
        assert_eq!(m.unparsed.len(), 1);
        assert!(m.unparsed[0].starts_with("ours:"));
        assert!(m.text.contains("x = compute(") && m.text.contains("amount // 3"));
    }

    #[test]
    fn by_layout_a_half_typed_method_is_a_definition_of_its_own() {
        let opts = Options {
            layout: true,
            ..Options::default()
        };
        // Ours is mid-edit in total and starting a new method; theirs adds
        // a method at the same place as the new one.
        let ours = BASE
            .replace("items * 2", "items * 2\n    x = compute(")
            .replace(
                "    items\n  end\nend",
                "    items\n  end\n\n  ## d open\n  def d : Int64\nend",
            );
        let theirs = BASE.replace(
            "    items\n  end\nend",
            "    items\n  end\n\n  def b : Int64\n    2\n  end\nend",
        );
        let m = merge(BASE, &ours, &theirs, &opts).unwrap();
        assert_eq!(m.split, Split::Layout);
        assert!(m.conflicts.is_empty(), "{:?}\n{}", m.conflicts, m.text);
        assert!(m.text.contains(
            "    items\n  end\n\n  ## d open\n  def d : Int64\n\n  def b : Int64\n    2\n  end\nend"
        ), "{}", m.text);
        assert!(m.text.contains("x = compute("));
    }

    // A definition placed twice.

    const APP: &str =
        "struct App\n  def a : Int64\n    1\n  end\n\n  def b : Int64\n    2\n  end\nend\n";

    #[test]
    fn replaced_on_one_side_and_added_beside_it_on_the_other_is_placed_once() {
        // Ours replaces b with c (the same body: a rename by body hash);
        // theirs adds the same c after b. The stress run's Reflect seed 6.
        let ours = APP.replace("def b", "def c");
        let theirs = APP.replace(
            "    2\n  end\nend",
            "    2\n  end\n\n  def c : Int64\n    2\n  end\nend",
        );
        let want =
            "struct App\n  def a : Int64\n    1\n  end\n\n  def c : Int64\n    2\n  end\nend\n";
        for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
            let m = mf(APP, o, t);
            assert!(m.conflicts.is_empty(), "{:?}\n{}", m.conflicts, m.text);
            assert_eq!(m.text, want);
        }
    }

    #[test]
    fn replaced_and_added_with_another_body_is_placed_once_too() {
        // Not a rename (c's body differs from b's): one identity placed by
        // both sides at two places.
        let ours = APP.replace("  def b : Int64\n    2", "  def c : Int64\n    3");
        let theirs = APP.replace(
            "    2\n  end\nend",
            "    2\n  end\n\n  def c : Int64\n    3\n  end\nend",
        );
        let want =
            "struct App\n  def a : Int64\n    1\n  end\n\n  def c : Int64\n    3\n  end\nend\n";
        for (o, t) in [(&ours, &theirs), (&theirs, &ours)] {
            let m = mf(APP, o, t);
            assert!(m.conflicts.is_empty(), "{:?}\n{}", m.conflicts, m.text);
            assert_eq!(m.text, want);
        }
    }

    #[test]
    fn placed_twice_with_different_texts_is_a_conflict() {
        // Ours renames b to c; theirs adds a different c beside b.
        let ours = APP.replace("def b", "def c");
        let theirs = APP.replace(
            "    2\n  end\nend",
            "    2\n  end\n\n  def c : Int64\n    9\n  end\nend",
        );
        let m = mf(APP, &ours, &theirs);
        assert_eq!(
            m.conflicts,
            vec!["App#c/0: placed twice, with different texts".to_string()]
        );
        assert_eq!(m.text.matches("def c").count(), 2, "{}", m.text);
        assert!(m.text.contains("<<<<<<< ours\n  def c : Int64\n    2\n  end\n=======\n  def c : Int64\n    9\n  end\n>>>>>>> theirs\nend\n"), "{}", m.text);
    }

    #[test]
    fn a_duplicate_goes_with_its_line_and_one_blank_line() {
        let ps = p(&["h\n\n  ", "@1", "\n\n  ", "@2", "\n\n  ", "@1", "\nend\n"]);
        let one: std::collections::BTreeSet<usize> = [5].into();
        assert_eq!(text(&without(&ps, &one)), "h\n\n  <1>\n\n  <2>\nend\n");
        let mid: std::collections::BTreeSet<usize> = [3].into();
        assert_eq!(text(&without(&ps, &mid)), "h\n\n  <1>\n\n  <1>\nend\n");
        let first = p(&["struct A\n  ", "@1", "\n\n  ", "@2", "\nend\n"]);
        let at0: std::collections::BTreeSet<usize> = [1].into();
        assert_eq!(text(&without(&first, &at0)), "struct A\n  <2>\nend\n");
    }

    // Drafts.

    #[test]
    fn a_file_that_parses_has_no_drafts() {
        let p = park(BASE, Some(BASE)).unwrap();
        assert!(p.drafts.is_empty());
        assert_eq!(p.text, BASE);
    }

    #[test]
    fn a_string_saying_error_makes_no_drafts() {
        let src = "struct A\n  private(drop) def a : String\n    \"<error>\"\n  end\nend\n";
        let p = park(src, None).unwrap();
        assert!(p.drafts.is_empty(), "{}", p.text);
    }

    #[test]
    fn drafts_are_put_back_as_the_reference_has_them_and_new_ones_left_out() {
        // Mid-edit in total, a finished edit in size, and a new method
        // being typed: only the drafts go.
        let reference = BASE.replace("items * 2", "items * 5");
        let typed = BASE
            .replace("items * 2", "items * 2\n    x = compute(")
            .replace(
                "    items\n  end\nend",
                "    items + 1\n  end\n\n  ## d open\n  def d : Int64\nend",
            );
        let p = park(&typed, Some(&reference)).unwrap();
        let keys: Vec<(&str, Option<&str>)> = p
            .drafts
            .iter()
            .map(|d| (d.key.as_str(), d.from.as_deref()))
            .collect();
        assert_eq!(
            keys,
            vec![("Cart#total/0", Some("Cart#total/0")), ("Cart#d/0", None)]
        );
        assert_eq!(p.drafts[0].lines, (5, 8));
        assert_eq!(
            p.text,
            BASE.replace("items * 2", "items * 5")
                .replace("    items\n  end\nend", "    items + 1\n  end\nend")
        );
        assert!(rain_syntax::parse(FileId(0), &p.text).complete);
        // Without a reference, every draft is left out.
        let alone = park(&typed, None).unwrap();
        assert!(
            !alone.text.contains("total") && !alone.text.contains("def d"),
            "{}",
            alone.text
        );
        assert!(alone.text.contains("items + 1"));
    }

    #[test]
    fn a_draft_with_a_new_arity_comes_back_by_name() {
        let typed = BASE.replace(
            "def tax_for(amount : Int64) : Int64\n  amount // 10",
            "def tax_for(amount : Int64, rate : Int64) : Int64\n  amount // (",
        );
        let p = park(&typed, Some(BASE)).unwrap();
        assert_eq!(p.drafts[0].key, "tax_for/2");
        assert_eq!(p.drafts[0].from.as_deref(), Some("tax_for/1"));
        assert_eq!(p.text, BASE);
    }

    #[test]
    fn layout_and_syntax_give_the_same_keys() {
        let a = split(BASE).unwrap();
        let b = split_layout(BASE).unwrap();
        let ka: Vec<&str> = a.nodes.iter().map(|n| n.key.as_str()).collect();
        let mut kb: Vec<&str> = b.nodes.iter().map(|n| n.key.as_str()).collect();
        let mut ka2 = ka.clone();
        ka2.sort();
        kb.sort();
        assert_eq!(ka2, kb);
        let ta: Vec<&str> = a.nodes.iter().map(|n| n.text.as_str()).collect();
        for n in &b.nodes {
            assert!(ta.contains(&n.text.as_str()), "{}", n.text);
        }
    }
}

/// Compares the syntax and layout splits of the files listed in
/// `RAIN_MERGE_PROBE` (comma-separated paths): `cargo test -p rain_driver
/// --bin rain probe_files -- --ignored --nocapture`.
#[cfg(test)]
mod probe {
    #[test]
    #[ignore]
    fn probe_files() {
        let Ok(list) = std::env::var("RAIN_MERGE_PROBE") else {
            return;
        };
        for f in list.split(',') {
            let text = std::fs::read_to_string(f).unwrap();
            let Ok(a) = super::split(&text) else {
                eprintln!("{f}: doesn't parse");
                continue;
            };
            let b = match super::split_layout(&text) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("{f}: layout failed: {e}");
                    continue;
                }
            };
            let ka: Vec<(String, String)> = a
                .nodes
                .iter()
                .map(|n| (n.key.clone(), n.text.clone()))
                .collect();
            let kb: Vec<(String, String)> = b
                .nodes
                .iter()
                .map(|n| (n.key.clone(), n.text.clone()))
                .collect();
            let mut sa = ka.clone();
            sa.sort();
            let mut sb = kb.clone();
            sb.sort();
            eprintln!("{f}: syntax {} layout {}", sa.len(), sb.len());
            if std::env::var("RAIN_MERGE_PROBE_KEYS").is_ok() {
                for (k, _) in &sa {
                    eprintln!("key {k}");
                }
            }
            for x in &sa {
                if !sb.contains(x) {
                    eprintln!("  only syntax: {} {:?}", x.0, &x.1[..x.1.len().min(60)]);
                }
            }
            for x in &sb {
                if !sa.contains(x) {
                    eprintln!("  only layout: {} {:?}", x.0, &x.1[..x.1.len().min(60)]);
                }
            }
        }
    }
}
