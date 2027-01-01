//! What `rain test` adds to a program's own `test` blocks (SPEC §16,
//! decided for M10): doc tests, and running only the tests a change
//! affects.
//!
//! **Doc tests.** Each ` ```rain ` block in a `#` comment above a public
//! declaration of the main drop is a test named `doc: NAME (FILE:LINE)`.
//! Its lines run in order; a line `expr # => value` checks that `expr`,
//! written like `inspect` (`[1, 2]`, `"text"`, `Point(x: 1, y: 2)`), is
//! `value`. The tests are built as a file that sees the whole drop, and
//! errors in it point back at the doc comment.
//!
//! **Affected tests.** After a run, each test's record holds a hash of
//! everything it can reach (the text of every function it can call,
//! directly or not, and the program's declarations) and whether it passed.
//! `rain test --affected` runs only tests that are new, failed last time,
//! or whose hash changed. Calls through an interface or an abstract method
//! count every method of that name, so a change to an implementation
//! reaches the tests that call through the interface.

use crate::drop;
use rain_diagnostics::{Diagnostic, FileId, SourceMap, Span};
use rain_hir::{ExprKind, FuncBody, FuncId, Program};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The name doc tests call to check a value (the interpreter compares).
pub const EXPECT_FN: &str = "rain_doc_expect";

/// The generated doc-test file, and where each of its lines came from.
pub struct DocTests {
    /// The generated file.
    pub file: FileId,
    /// For each line (0-based): the doc comment's file and the byte range
    /// of the code on that line.
    lines: Vec<Option<(FileId, u32, u32)>>,
}

/// A string as a Rain literal.
fn literal(s: &str) -> String {
    let mut out = String::from("\"");
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '#' if chars.peek() == Some(&'{') => out.push_str("\\#"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The name a declaration line declares (`def total`, `struct Cart`,
/// `RATE = 8`), or `None` for a private one.
fn declared_name(line: &str) -> Option<String> {
    let mut l = line.trim_start();
    if l.starts_with("private ") {
        return None;
    }
    for kw in ["abstract ", "override "] {
        l = l.strip_prefix(kw).unwrap_or(l);
    }
    for kw in [
        "def self.",
        "def ",
        "struct ",
        "class ",
        "module ",
        "enum ",
        "lib ",
    ] {
        if let Some(rest) = l.strip_prefix(kw) {
            l = rest;
            break;
        }
    }
    // An operator's name (`<=>`, `==`, `<<`) is made of characters that end
    // any other name.
    let operator = l.starts_with(['=', '<']);
    let name: String = l
        .chars()
        .take_while(|&c| !matches!(c, '(' | ' ') && (operator || !matches!(c, ':' | '=' | '<')))
        .collect();
    (!name.is_empty()).then_some(name)
}

/// Adds the doc tests of the main drop's public declarations to the
/// project, as a file of `test` blocks; `None` if there are none.
pub fn add_doc_tests(project: &mut drop::Project) -> Option<DocTests> {
    let main = project.drops.first()?;
    if main.std {
        return None;
    }
    let (text, lines) = doc_test_source(&project.map, &main.files, "")?;
    let id = project.map.add("(doc tests)".to_string(), text.clone());
    let parsed = rain_syntax::parse(id, &text);
    project.diagnostics.extend(parsed.errors);
    let main = project.drops.first_mut()?;
    let requires: Vec<PathBuf> = main.files.iter().map(|f| f.path.clone()).collect();
    let mut drop_requires: Vec<String> = main
        .files
        .iter()
        .flat_map(|f| f.drop_requires.iter().cloned())
        .collect();
    drop_requires.sort();
    drop_requires.dedup();
    main.files.push(drop::DropFile {
        id,
        path: PathBuf::from("(doc tests)"),
        ast: std::rc::Rc::new(parsed.file),
        requires,
        drop_requires,
        templates: Vec::new(),
        embeds: Vec::new(),
    });
    // Its interface hash counts the doc tests too: they're its records'.
    if project.core.is_some() {
        let h = crate::iface::hashes(&project.map, &project.drops[0]);
        project.drops[0].iface_hash = h.public;
        project.drops[0].decl_hash = h.decl;
    }
    Some(DocTests { file: id, lines })
}

/// The standard library's doc tests (`rain test --std-docs NAME`): a
/// project whose only drop is a generated file of the doc examples of the
/// prelude (`core`) or of a standard drop (`json`), which sees them as a
/// program does (it requires a standard drop by name).
pub fn std_doc_project(name: &str) -> Option<(drop::Project, DocTests)> {
    let mut map = SourceMap::new();
    let (lib, diags) = if name == "core" {
        crate::core::load(&mut map)
    } else {
        crate::core::load_std_drop(name, &mut map)?
    };
    let prelude = if name == "core" {
        String::new()
    } else {
        format!("require \"{name}\"\n")
    };
    let (text, lines) = doc_test_source(&map, &lib.files, &prelude)?;
    let missing = crate::doclint::missing_examples(&map, &lib.files);
    let id = map.add(format!("(doc tests of {name})"), text.clone());
    let parsed = rain_syntax::parse(id, &text);
    let mut diagnostics = diags;
    diagnostics.extend(missing);
    diagnostics.extend(parsed.errors);
    let file = drop::DropFile {
        id,
        path: PathBuf::from(format!("(doc tests of {name})")),
        ast: std::rc::Rc::new(parsed.file),
        requires: Vec::new(),
        // The drop, and the standard drops it requires itself, whose names
        // its examples may use (`http`'s name `Tls::Context`).
        drop_requires: if name == "core" {
            Vec::new()
        } else {
            let mut r = vec![name.to_string()];
            for f in &lib.files {
                for d in &f.drop_requires {
                    if !r.contains(d) {
                        r.push(d.clone());
                    }
                }
            }
            r
        },
        templates: Vec::new(),
        embeds: Vec::new(),
    };
    let mut drops = vec![drop::Drop {
        name: "std_docs".into(),
        namespace: "StdDocs".into(),
        files: vec![file],
        manifest: None,
        std: false,
        ..drop::Drop::default()
    }];
    if name != "core" {
        // The standard drops it requires in turn (`http` needs `digest`).
        let mut wanted: Vec<String> = lib
            .files
            .iter()
            .flat_map(|f| f.drop_requires.iter().cloned())
            .collect();
        drops.push(lib);
        while let Some(dep) = wanted.pop() {
            if drops.iter().any(|d| d.name == dep) {
                continue;
            }
            let (d, more) = crate::core::load_std_drop(&dep, &mut map)?;
            diagnostics.extend(more);
            wanted.extend(d.files.iter().flat_map(|f| f.drop_requires.iter().cloned()));
            drops.push(d);
        }
    }
    Some((
        drop::Project {
            map,
            drops,
            diagnostics,
            core: None,
        },
        DocTests { file: id, lines },
    ))
}

/// The doc tests of `files` as Rain source (after `prelude`), and where
/// each of its lines came from; `None` if there are none.
#[allow(clippy::type_complexity)]
fn doc_test_source(
    map: &SourceMap,
    files: &[drop::DropFile],
    prelude: &str,
) -> Option<(String, Vec<Option<(FileId, u32, u32)>>)> {
    // `rain_doc_expect` compares the value as the interpreter renders it;
    // the checker calls `_text` with the value's `inspect` instead when its
    // type has one.
    let mut text = format!(
        "{prelude}private def {EXPECT_FN}(x : T, expected : String) forall T\nend\n\
         private def {EXPECT_FN}_text(actual : String, expected : String)\nend\n"
    );
    let mut lines: Vec<Option<(FileId, u32, u32)>> = vec![None; text.lines().count()];
    let mut any = false;
    for f in files {
        let src = map.file(f.id);
        // Lines that are only a comment.
        let starts: Vec<usize> = std::iter::once(0)
            .chain(src.text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let line_at = |i: usize| -> &str {
            let s = starts[i];
            let e = starts.get(i + 1).map_or(src.text.len(), |e| e - 1);
            &src.text[s..e.max(s)]
        };
        let full_comment: BTreeSet<usize> = f
            .ast
            .comments
            .iter()
            .filter_map(|c| {
                let line = starts.partition_point(|&s| s <= c.span.start as usize) - 1;
                src.text[starts[line]..c.span.start as usize]
                    .trim()
                    .is_empty()
                    .then_some(line)
            })
            .collect();
        let n = starts.len();
        let mut i = 0;
        while i < n {
            if !(full_comment.contains(&i) && line_at(i).trim() == "# ```rain") {
                i += 1;
                continue;
            }
            let open = i;
            let mut body = Vec::new();
            i += 1;
            while i < n && full_comment.contains(&i) && line_at(i).trim() != "# ```" {
                body.push(i);
                i += 1;
            }
            // The declaration it documents: the first line after the
            // comment it's in.
            let mut d = i;
            while d < n && (full_comment.contains(&d) || line_at(d).trim().starts_with("@[")) {
                d += 1;
            }
            let Some(name) = (d < n).then(|| declared_name(line_at(d))).flatten() else {
                continue;
            };
            any = true;
            let title = format!("doc: {name} ({}:{})", src.name, open + 1);
            text.push_str(&format!("\ntest {} do\n", literal(&title)));
            // The `test` line stands for the block's opening line.
            let o = starts[open] as u32;
            let opening = (
                f.id,
                o + line_at(open).len() as u32 - line_at(open).trim_start().len() as u32,
                o + line_at(open).len() as u32,
            );
            lines.push(None);
            lines.push(Some(opening));
            for &l in &body {
                let raw = line_at(l);
                let hash = raw.find('#').unwrap_or(0);
                let mut code_start = hash + 1;
                if raw[code_start..].starts_with(' ') {
                    code_start += 1;
                }
                let code = &raw[code_start.min(raw.len())..];
                // A `require` in an example is for readers: the doc tests
                // already see the drop and what it requires.
                if code.trim_start().starts_with("require ") {
                    continue;
                }
                let base = starts[l] as u32;
                let range = (f.id, base + code_start as u32, base + raw.len() as u32);
                if let Some(k) = code.rfind("# => ") {
                    let (expr, expected) = (code[..k].trim_end(), code[k + 5..].trim());
                    text.push_str(&format!("  {EXPECT_FN}({expr}, {})\n", literal(expected)));
                } else {
                    text.push_str(&format!("  {code}\n"));
                }
                lines.push(Some(range));
            }
            text.push_str("end\n");
            lines.push(None);
        }
    }
    any.then_some((text, lines))
}

impl DocTests {
    /// A span in the generated file as the doc comment's code it came from.
    pub fn map(&self, map: &SourceMap, s: Span) -> Span {
        if s.file != self.file {
            return s;
        }
        let line = map.file(s.file).line_col(s.start).line as usize - 1;
        match self.lines.get(line).copied().flatten() {
            Some((file, a, b)) => Span::new(file, a as usize, b as usize),
            None => s,
        }
    }

    /// A diagnostic with its spans moved to the doc comments.
    pub fn map_diagnostic(&self, map: &SourceMap, d: &mut Diagnostic) {
        if let Some(s) = d.span {
            d.span = Some(self.map(map, s));
        }
        for l in &mut d.secondary {
            l.span = self.map(map, l.span);
        }
        if let Some(f) = &mut d.fix {
            // A fix inside generated code can't be applied.
            if f.edits.iter().any(|e| e.span.file == self.file) {
                d.fix = None;
            }
        }
    }

    /// A panic with its location and stack moved to the doc comments.
    /// Frames inside the generated checking helpers are left out, so a
    /// failed `# =>` points at its example.
    pub fn map_panic(&self, map: &SourceMap, p: &mut crate::panic::Panic) {
        let helper = |s: &Span| {
            s.file == self.file
                && self
                    .lines
                    .get(map.file(s.file).line_col(s.start).line as usize - 1)
                    .copied()
                    .flatten()
                    .is_none()
        };
        while p.stack.len() > 1 && helper(&p.stack[0].1) {
            p.stack.remove(0);
            p.span = p.stack[0].1;
        }
        p.span = self.map(map, p.span);
        for (_, s) in &mut p.stack {
            *s = self.map(map, *s);
        }
    }
}

fn hash(text: &str) -> String {
    let d = Sha256::digest(text.as_bytes());
    d.iter().take(10).map(|b| format!("{b:02x}")).collect()
}

/// Hashes of what each test can reach ([`Reach::hash`]). The tables of
/// methods by name and of function keys, and each function's calls and
/// text hash, are made once for the program, not once per test: at 1,111
/// tests over a 20,000-line file, making them per test took 1.4 s.
pub struct Reach<'a> {
    p: &'a Program,
    map: &'a SourceMap,
    print: &'a str,
    /// Methods by name and arity, for calls through interfaces.
    by_name: BTreeMap<(&'a str, usize), Vec<FuncId>>,
    keys: Vec<String>,
    /// Per function, once looked at: what it may call and the constants it
    /// reads.
    calls: Vec<Option<(Vec<FuncId>, Vec<usize>)>>,
    /// Per function, once looked at: its key and its text's hash.
    parts: Vec<Option<Option<String>>>,
}

impl<'a> Reach<'a> {
    /// For the tests of `p`, with the declarations' fingerprint `print`.
    pub fn new(p: &'a Program, map: &'a SourceMap, print: &'a str) -> Reach<'a> {
        let mut by_name: BTreeMap<(&str, usize), Vec<FuncId>> = BTreeMap::new();
        for (i, f) in p.funcs.iter().enumerate() {
            by_name
                .entry((f.name.as_str(), f.params.len()))
                .or_default()
                .push(FuncId(i as u32));
        }
        Reach {
            p,
            map,
            print,
            by_name,
            keys: p.func_keys(),
            calls: vec![None; p.funcs.len()],
            parts: vec![None; p.funcs.len()],
        }
    }

    /// What `f` may call (an abstract method: every method of its name;
    /// a call to an abstract class's method: its overrides too), and the
    /// constants it reads.
    fn calls(&mut self, f: FuncId) -> &(Vec<FuncId>, Vec<usize>) {
        if self.calls[f.0 as usize].is_none() {
            fn walk(e: &rain_hir::Expr, calls: &mut Vec<FuncId>, consts: &mut BTreeSet<usize>) {
                match &e.kind {
                    ExprKind::Call { func, .. } => calls.push(*func),
                    ExprKind::Const(c) => {
                        consts.insert(c.0 as usize);
                    }
                    _ => {}
                }
                for c in e.children() {
                    walk(c, calls, consts);
                }
            }
            let p = self.p;
            let def = p.func(f);
            let mut calls = Vec::new();
            let mut consts = BTreeSet::new();
            match &def.body {
                FuncBody::Code(b) => walk(&b.expr, &mut calls, &mut consts),
                FuncBody::Abstract => {
                    // Any type's method of that name may run.
                    calls.extend(
                        self.by_name
                            .get(&(def.name.as_str(), def.params.len()))
                            .into_iter()
                            .flatten(),
                    );
                }
                _ => {}
            }
            for prm in &def.params {
                if let Some(d) = &prm.default {
                    walk(d, &mut calls, &mut consts);
                }
            }
            let mut out = Vec::new();
            for c in calls {
                // A method of an abstract class may be overridden.
                if let rain_hir::Owner::Instance(t) = p.func(c).owner
                    && p.ty(t).is_abstract
                {
                    out.extend(
                        self.by_name
                            .get(&(p.func(c).name.as_str(), p.func(c).params.len()))
                            .into_iter()
                            .flatten(),
                    );
                }
                out.push(c);
            }
            self.calls[f.0 as usize] = Some((out, consts.into_iter().collect()));
        }
        self.calls[f.0 as usize].as_ref().expect("just made")
    }

    /// `f`'s key and its text's hash, if it has text.
    fn part(&mut self, f: FuncId) -> Option<String> {
        let (p, map) = (self.p, self.map);
        let keys = &self.keys;
        self.parts[f.0 as usize]
            .get_or_insert_with(|| {
                let s = p.def_spans.get(f.0 as usize).copied().flatten()?;
                let text = &map.file(s.file).text;
                Some(format!(
                    "{} {}",
                    keys[f.0 as usize],
                    hash(text.get(s.start as usize..s.end as usize).unwrap_or(""))
                ))
            })
            .clone()
    }

    /// A hash of everything test function `test` can reach: the text of
    /// each function it may call, directly or not, and of the constants
    /// they read, with the declarations' fingerprint.
    pub fn hash(&mut self, test: FuncId) -> String {
        let mut seen: BTreeSet<FuncId> = BTreeSet::new();
        let mut consts: BTreeSet<usize> = BTreeSet::new();
        let mut todo = vec![test];
        while let Some(f) = todo.pop() {
            if !seen.insert(f) {
                continue;
            }
            let (calls, cs) = self.calls(f);
            consts.extend(cs.iter().copied());
            todo.extend(calls.iter().copied());
        }
        let mut parts: Vec<String> = seen.iter().filter_map(|&f| self.part(f)).collect();
        let (p, map) = (self.p, self.map);
        for c in consts {
            let k = &p.consts[c];
            let text = &map.file(k.span.file).text;
            let start = k.span.start as usize;
            let end = text[start..].find("\n\n").map_or(text.len(), |n| start + n);
            parts.push(format!("const {} {}", k.name, hash(&text[start..end])));
        }
        parts.sort();
        hash(&format!(
            "{}\n{}\n{}",
            crate::check_cache::compiler_id(),
            self.print,
            parts.join("\n")
        ))
    }
}

/// The records of the last `rain test` run: per test, its reach hash and
/// whether it passed.
pub struct TestCache {
    file: PathBuf,
    saved: BTreeMap<String, (String, bool)>,
}

impl TestCache {
    /// The cache of the project at `path`.
    pub fn open(path: &Path) -> TestCache {
        let root = drop::project_root(path);
        let root = match drop::find_manifest(&root) {
            Some(m) if root.is_dir() => m.parent().map_or(root, Path::to_path_buf),
            _ => root,
        };
        let abs = std::fs::canonicalize(&root).unwrap_or(root);
        let file = crate::native::cache_dir()
            .join("test")
            .join(format!("{}.json", hash(&abs.to_string_lossy())));
        let mut saved = BTreeMap::new();
        if let Some(v) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            crate::cache::used(&file);
            for (k, r) in v["tests"].as_object().into_iter().flatten() {
                if let (Some(h), Some(ok)) = (r["hash"].as_str(), r["passed"].as_bool()) {
                    saved.insert(k.clone(), (h.to_string(), ok));
                }
            }
        }
        TestCache { file, saved }
    }

    /// Whether a test must run: it's new, failed last time, or reaches
    /// something that changed.
    pub fn affected(&self, name: &str, reach: &str) -> bool {
        self.saved
            .get(name)
            .is_none_or(|(h, passed)| !passed || h != reach)
    }

    /// Records this run's results; tests that didn't run keep theirs.
    pub fn save(&mut self, results: &[(String, String, bool)]) {
        for (name, reach, passed) in results {
            self.saved.insert(name.clone(), (reach.clone(), *passed));
        }
        let tests: serde_json::Map<String, Value> = self
            .saved
            .iter()
            .map(|(k, (h, ok))| (k.clone(), json!({"hash": h, "passed": ok})))
            .collect();
        if let Some(dir) = self.file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self
            .file
            .with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, json!({"version": 1, "tests": tests}).to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.file);
        }
    }
}
