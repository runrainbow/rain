//! `rain query` (SPEC §16, decided for M10): answers questions about a
//! checked program, as text or JSON, so an agent learns what it needs
//! without reading whole files.
//!
//! - `signatures [PATH]`: the public declarations of a drop, or of one file;
//! - `type FILE:LINE:COL`: the type of the expression there;
//! - `refs NAME`: where a function, method, type or constant is used;
//! - `affected`: what changed since the last `rain check`, what calls it,
//!   and which tests reach it (compared with `rain check`'s cache);
//! - `expand TYPE`: the methods a type's `@[Derive]` writes.

use crate::check_cache::{CheckCache, Fingerprint};
use crate::drop;
use rain_diagnostics::{FileId, SourceMap, Span};
use rain_hir::{ExprKind, FuncBody, FuncId, Owner, Program};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// A checked program, or the exit code after reporting why there isn't one.
pub struct Checked {
    pub project: drop::Project,
    pub program: Program,
    /// The declarations' fingerprint.
    pub print: String,
}

/// Loads and checks the project at `path` (a drop, or a file: the drop it
/// belongs to, else the file on its own).
pub fn checked(path: &Path) -> Result<Checked, drop::Project> {
    let mut project = drop::load(&drop::project_root(path));
    let mut probe = Fingerprint::new(&project);
    let program = crate::type_check(
        &mut project,
        Some(&mut probe as &mut dyn rain_hir::BodyCache),
    );
    crate::mark_root_causes(&mut project.diagnostics);
    match program {
        Some(program)
            if rain_diagnostics::render::count(
                &project.diagnostics,
                rain_diagnostics::Severity::Error,
            ) == 0 =>
        {
            Ok(Checked {
                project,
                program,
                print: probe.print,
            })
        }
        _ => Err(project),
    }
}

/// Loads and checks the project at `path` with `rain check`'s cache,
/// leaving out the bodies its records say are unchanged and clean, except
/// those `also` picks (from the records' references: what each body names,
/// the definition index's dependencies, docs/index.md). Nothing is saved:
/// the cache and index stay as the last `rain check` left them. With the
/// cache whose records it used.
pub fn checked_leaving_out(
    path: &Path,
    also: std::rc::Rc<crate::check_cache::AlsoFn>,
) -> Result<(Checked, CheckCache), drop::Project> {
    let root = drop::project_root(path);
    let mut project = drop::load_with_interfaces(&root);
    let mut cache = CheckCache::open(&root, &project);
    cache.check_also(std::rc::Rc::clone(&also));
    let mut program = crate::type_check(&mut project, Some(&mut cache));
    if let Some(p) = &program
        && !cache.inferred_unchanged(p)
    {
        // A type inferred from a body changed: what left-out bodies name
        // may differ, so check every body.
        project = drop::load_with_interfaces(&root);
        cache = CheckCache::open(&root, &project);
        let mut all = cache.clone();
        all.forget();
        program = crate::type_check(&mut project, Some(&mut all));
    }
    crate::mark_root_causes(&mut project.diagnostics);
    if let Some(p) = &program {
        crate::timing_note(&format!(
            "query left out {} of {} bodies",
            p.skipped.len(),
            p.def_spans.iter().filter(|s| s.is_some()).count()
        ));
    }
    match program {
        Some(program)
            if rain_diagnostics::render::count(
                &project.diagnostics,
                rain_diagnostics::Severity::Error,
            ) == 0 =>
        {
            let print = cache.print().to_string();
            Ok((
                Checked {
                    project,
                    program,
                    print,
                },
                cache,
            ))
        }
        _ => Err(project),
    }
}

/// The file loaded from `path`, if any.
fn file_of(project: &drop::Project, path: &Path) -> Option<(usize, FileId)> {
    let want = std::fs::canonicalize(path).ok()?;
    for (d, drop) in project.drops.iter().enumerate() {
        for f in &drop.files {
            if std::fs::canonicalize(&f.path).ok().as_deref() == Some(want.as_path()) {
                return Some((d, f.id));
            }
        }
    }
    None
}

/// A span as JSON.
fn loc(map: &SourceMap, s: Span) -> Value {
    let f = map.file(s.file);
    let a = f.line_col(s.start);
    let b = f.line_col(s.end);
    json!({"file": f.name, "line": a.line, "col": a.col, "end_line": b.line, "end_col": b.col})
}

/// `file:line:col`.
fn at(map: &SourceMap, s: Span) -> String {
    let f = map.file(s.file);
    let a = f.line_col(s.start);
    format!("{}:{}:{}", f.name, a.line, a.col)
}

/// A function's name as people write it: `Cart#total`, `Cart.new`,
/// `tax_for`, `main`, `test "name"`.
pub(crate) fn name_of(p: &Program, id: FuncId) -> String {
    let f = p.func(id);
    if let Some(t) = p.tests.iter().find(|t| t.func == id) {
        return format!("test {:?}", t.name);
    }
    match f.owner {
        Owner::Free => f.name.clone(),
        Owner::Instance(t) => format!("{}#{}", p.ty(t).name, f.name),
        Owner::Class(t) => format!("{}.{}", p.ty(t).name, f.name),
    }
}

/// A program checked as `rain check` checks it (saving its cache and
/// index), with what each of its functions touches.
pub struct Touched {
    pub project: drop::Project,
    pub program: Program,
    pub saved: crate::check_cache::Saved,
    pub graph: crate::touches::Graph,
}

/// Loads and checks the project at `path` (a drop or a file in one, or a
/// file on its own) as `rain check` does, writing its cache and index,
/// also checking the bodies `also` picks; and works out what each function
/// touches. The project with its errors if it doesn't type-check
/// (ownership and capability errors don't stop it: everything was
/// lowered).
pub fn checked_with_touches(
    path: &Path,
    also: Option<std::rc::Rc<crate::check_cache::AlsoFn>>,
) -> Result<Touched, drop::Project> {
    let root = drop::project_root(path);
    let mut project = crate::timed("load", || drop::load_with_interfaces(&root));
    let result = crate::check_saving(&mut project, &root, also);
    crate::mark_root_causes(&mut project.diagnostics);
    match result {
        Some((program, saved)) => {
            let graph = crate::timed("touches", || {
                crate::touches::compute(&project, &program, &saved)
            });
            Ok(Touched {
                project,
                program,
                saved,
                graph,
            })
        }
        None => Err(project),
    }
}

/// `rain query signatures [PATH]`.
pub fn signatures(path: &Path, json_out: bool) -> Result<String, String> {
    let c = checked_with_touches(path, None).map_err(report)?;
    let (d, file) = if path.extension().is_some_and(|e| e == "rn") {
        match file_of(&c.project, path) {
            Some((d, f)) => (d, Some(f)),
            None => return Err(format!("{} isn't part of the drop", crate::display(path))),
        }
    } else {
        (0, None)
    };
    let touches = |f: FuncId| c.graph.touches.get(f.0 as usize).copied();
    Ok(if json_out {
        format!(
            "{}\n",
            crate::doc::json(&c.program, d, file, Some(&touches))
        )
    } else {
        crate::doc::text(&c.program, d, file, Some(&touches))
    })
}

/// `rain query embeds`: each `embed`/`embed_text` call of the project's
/// own drops, by file, with the files it matched (SPEC §11). It only loads
/// the project, so it answers even when the code doesn't check.
pub fn embeds(path: &Path, json_out: bool) -> String {
    let project = drop::load(&drop::project_root(path));
    let mut text = String::new();
    let mut calls = Vec::new();
    for d in project.drops.iter().filter(|d| !d.std) {
        for f in &d.files {
            for c in &f.embeds {
                let what = if c.text { "embed_text" } else { "embed" };
                let file = crate::display(&f.path);
                text.push_str(&format!("{file}: {what}({:?})\n", c.pattern));
                for x in &c.files {
                    text.push_str(&format!(
                        "  {}  ({}, {} bytes)\n",
                        x.key,
                        x.id,
                        x.bytes.len()
                    ));
                }
                calls.push(json!({
                    "file": file,
                    "call": what,
                    "pattern": c.pattern,
                    "files": c.files.iter().map(|x| json!({"key": x.key, "id": x.id, "size": x.bytes.len()})).collect::<Vec<_>>(),
                }));
            }
        }
    }
    if json_out {
        format!("{}\n", json!({"version": 1, "embeds": calls}))
    } else if text.is_empty() {
        "no `embed` or `embed_text` calls\n".to_string()
    } else {
        text
    }
}

/// Errors as text, for a query that couldn't check the program.
fn report(project: drop::Project) -> String {
    rain_diagnostics::render::human(&project.map, &project.diagnostics)
}

/// The innermost expression of `e` whose span holds `pos`.
fn innermost(e: &rain_hir::Expr, pos: u32) -> Option<&rain_hir::Expr> {
    if !(e.span.start <= pos && pos < e.span.end.max(e.span.start + 1)) {
        return None;
    }
    for c in e.children() {
        // An implicit `self` receiver shares its call's span: the call is
        // what's there.
        if matches!(c.kind, ExprKind::SelfRef) && c.span == e.span {
            continue;
        }
        if let Some(x) = innermost(c, pos) {
            return Some(x);
        }
    }
    Some(e)
}

/// `rain query type FILE:LINE:COL`.
pub fn type_at(spec: &str, json_out: bool) -> Result<String, String> {
    let mut parts = spec.rsplitn(3, ':');
    let (Some(col), Some(line), Some(file)) = (parts.next(), parts.next(), parts.next()) else {
        return Err("give a position as FILE:LINE:COL".into());
    };
    let (Ok(line), Ok(col)) = (line.parse::<u32>(), col.parse::<u32>()) else {
        return Err("give a position as FILE:LINE:COL, with numbers".into());
    };
    let path = PathBuf::from(file);
    let c = checked(&path).map_err(report)?;
    let Some((_, fid)) = file_of(&c.project, &path) else {
        return Err(format!("{file} isn't part of the program"));
    };
    let src = c.project.map.file(fid);
    if line == 0 || line as usize > src.text.lines().count().max(1) {
        return Err(format!("{file} has no line {line}"));
    }
    let line_start: usize = src
        .text
        .split_inclusive('\n')
        .take(line as usize - 1)
        .map(str::len)
        .sum();
    let pos = line_start
        + src.text[line_start..]
            .chars()
            .take(col.saturating_sub(1) as usize)
            .map(char::len_utf8)
            .sum::<usize>();
    let pos = pos as u32;
    let p = &c.program;
    let mut found: Option<(String, String, Span)> = None;
    for (i, f) in p.funcs.iter().enumerate() {
        let FuncBody::Code(body) = &f.body else {
            continue;
        };
        let Some(def) = p.def_spans.get(i).copied().flatten() else {
            continue;
        };
        if def.file != fid || !(def.start <= pos && pos < def.end) {
            continue;
        }
        // A local's declaration.
        for l in &body.locals {
            if l.span.file == fid && l.span.start <= pos && pos < l.span.end.max(l.span.start + 1) {
                found = Some((p.ty_name(l.ty), format!("local `{}`", l.name), l.span));
            }
        }
        if found.is_some() {
            break;
        }
        if let Some(e) = innermost(&body.expr, pos) {
            let what = match &e.kind {
                ExprKind::Call { func, .. } => format!("call to `{}`", name_of(p, *func)),
                ExprKind::Local(l) => format!("local `{}`", body.locals[l.0 as usize].name),
                ExprKind::Assign(l, _) => {
                    format!("assignment to `{}`", body.locals[l.0 as usize].name)
                }
                ExprKind::Field { index, recv } => {
                    let name = match recv.ty {
                        rain_hir::Ty::Named(t) => {
                            p.ty(t).fields.get(*index).map(|f| f.name.clone())
                        }
                        _ => None,
                    };
                    format!("field `@{}`", name.unwrap_or_default())
                }
                ExprKind::Const(k) => format!("constant `{}`", p.consts[k.0 as usize].name),
                ExprKind::Int(_)
                | ExprKind::Float(_)
                | ExprKind::Str(_)
                | ExprKind::Bool(_)
                | ExprKind::Char(_)
                | ExprKind::Nil => "literal".into(),
                ExprKind::SelfRef => "`self`".into(),
                other => {
                    let d = format!("{other:?}");
                    d.split(['(', ' ', '{'])
                        .next()
                        .unwrap_or("expression")
                        .to_lowercase()
                }
            };
            found = Some((p.ty_name(e.ty), what, e.span));
        }
        break;
    }
    let Some((ty, what, span)) = found else {
        return Err(format!("nothing typed at {spec}"));
    };
    Ok(if json_out {
        format!(
            "{}\n",
            json!({"version": 1, "type": ty, "what": what, "span": loc(&c.project.map, span)})
        )
    } else {
        format!("{ty} ({what}, {})\n", at(&c.project.map, span))
    })
}

/// What a `refs` name stands for.
pub(crate) enum Target {
    Funcs(BTreeSet<FuncId>),
    Const(usize),
    Type(rain_hir::TypeId),
}

/// Whether an expression is a use of what `refs` looks for.
type Matcher = Box<dyn Fn(&rain_hir::Expr) -> bool>;

/// Whether type `t` is the one `name` means (full or last part).
fn type_named(p: &Program, t: rain_hir::TypeId, name: &str) -> bool {
    let full = &p.ty(t).name;
    full == name || full.rsplit("::").next() == Some(name)
}

/// What a `refs` name stands for in `p`.
pub(crate) fn resolve(p: &Program, name: &str) -> Target {
    let funcs_where = |pred: &dyn Fn(&rain_hir::FuncDef) -> bool| -> BTreeSet<FuncId> {
        (0..p.funcs.len())
            .map(|i| FuncId(i as u32))
            .filter(|f| pred(p.func(*f)))
            .collect()
    };
    if let Some((ty, m)) = name.split_once('#') {
        Target::Funcs(funcs_where(&|f| {
            matches!(f.owner, Owner::Instance(t) if type_named(p, t, ty)) && f.name == m
        }))
    } else if let Some((ty, m)) = name.split_once('.') {
        Target::Funcs(funcs_where(&|f| {
            matches!(f.owner, Owner::Class(t) if type_named(p, t, ty)) && f.name == m
        }))
    } else if let Some(k) = p
        .consts
        .iter()
        .position(|k| !k.hidden && (k.name == name || k.name.rsplit("::").next() == Some(name)))
    {
        Target::Const(k)
    } else if let Some(t) = (0..p.types.len())
        .map(|i| rain_hir::TypeId(i as u32))
        .find(|t| type_named(p, *t, name))
    {
        Target::Type(t)
    } else {
        Target::Funcs(funcs_where(&|f| {
            matches!(f.owner, Owner::Free) && f.name == name
        }))
    }
}

/// How the records' references name what `target` stands for
/// ([`crate::index::func_refs`]): a generated constructor, getter or
/// setter as its type.
fn target_refs(p: &Program, target: &Target) -> BTreeSet<String> {
    let keys = p.func_keys();
    let ty = |t: rain_hir::TypeId| -> String {
        let mut td = p.ty(t);
        if let Some((e, _)) = td.variant_of {
            td = p.ty(e);
        }
        format!("t:{}|{}", p.drops[td.drop], td.name)
    };
    let func = |f: FuncId| -> String {
        let fd = p.func(f);
        match (&fd.body, fd.owner) {
            (
                FuncBody::Constructor(_) | FuncBody::Getter(_) | FuncBody::Setter(_),
                Owner::Instance(t) | Owner::Class(t),
            ) => ty(t),
            _ => format!("f:{}", keys[f.0 as usize]),
        }
    };
    match target {
        Target::Funcs(fs) => fs.iter().map(|f| func(*f)).collect(),
        Target::Const(k) => {
            let c = &p.consts[*k];
            BTreeSet::from([format!("c:{}|{}", p.drops[c.drop], c.name)])
        }
        Target::Type(t) => {
            let mut out: BTreeSet<String> = p
                .ty(*t)
                .class_methods
                .values()
                .flatten()
                .map(|f| func(*f))
                .collect();
            out.insert(ty(*t));
            out
        }
    }
}

/// `rain query refs NAME`.
pub fn refs(path: &Path, name: &str, json_out: bool) -> Result<String, String> {
    // Only bodies whose records name the target (or that changed, or have
    // no record) are checked: the others can't use it.
    let wanted = name.to_string();
    let pick = move |p: &Program,
                     _: &BTreeMap<String, String>,
                     refs: &BTreeMap<String, (&str, &[std::rc::Rc<str>])>|
          -> BTreeSet<String> {
        let names = target_refs(p, &resolve(p, &wanted));
        refs.iter()
            .filter(|(_, (_, r))| r.iter().any(|x| names.contains(&**x)))
            .map(|(k, _)| k.clone())
            .collect()
    };
    let (c, _) = checked_leaving_out(path, std::rc::Rc::new(pick)).map_err(report)?;
    let p = &c.program;
    let target = resolve(p, name);
    let (defs, matches): (Vec<Span>, Matcher) = match &target {
        Target::Funcs(fs) => {
            let fs = fs.clone();
            (
                fs.iter().map(|f| p.func(*f).span).collect(),
                Box::new(
                    move |e| matches!(&e.kind, ExprKind::Call { func, .. } if fs.contains(func)),
                ),
            )
        }
        Target::Const(k) => {
            let k = *k;
            (
                vec![p.consts[k].span],
                Box::new(move |e| matches!(&e.kind, ExprKind::Const(c) if c.0 as usize == k)),
            )
        }
        Target::Type(t) => {
            let t = *t;
            let class: BTreeSet<FuncId> =
                p.ty(t).class_methods.values().flatten().copied().collect();
            (
                vec![p.ty(t).span],
                Box::new(
                    move |e| matches!(&e.kind, ExprKind::Call { func, .. } if class.contains(func)),
                ),
            )
        }
    };
    if defs.is_empty() {
        return Err(format!("nothing is named `{name}`"));
    }
    // Uses in the project's own code (not the standard library's).
    let ours: BTreeSet<usize> = c
        .project
        .drops
        .iter()
        .enumerate()
        .filter(|(_, d)| !d.std)
        .map(|(i, _)| i)
        .collect();
    fn walk(e: &rain_hir::Expr, m: &dyn Fn(&rain_hir::Expr) -> bool, out: &mut Vec<Span>) {
        if m(e) {
            out.push(e.span);
        }
        for c in e.children() {
            walk(c, m, out);
        }
    }
    let mut uses: Vec<(Span, String)> = Vec::new();
    for (i, f) in p.funcs.iter().enumerate() {
        if !ours.contains(&f.drop) {
            continue;
        }
        let FuncBody::Code(body) = &f.body else {
            continue;
        };
        let mut found = Vec::new();
        walk(&body.expr, &*matches, &mut found);
        for s in found {
            uses.push((s, name_of(p, FuncId(i as u32))));
        }
    }
    uses.sort_by_key(|(s, _)| (s.file, s.start));
    let map = &c.project.map;
    Ok(if json_out {
        let refs: Vec<Value> = uses
            .iter()
            .map(|(s, inside)| {
                let mut v = loc(map, *s);
                v["in"] = json!(inside);
                v
            })
            .collect();
        format!(
            "{}\n",
            json!({"version": 1, "name": name, "definitions": defs.iter().map(|s| loc(map, *s)).collect::<Vec<_>>(), "references": refs})
        )
    } else {
        let mut out = String::new();
        for d in &defs {
            out.push_str(&format!("{}: defined\n", at(map, *d)));
        }
        for (s, inside) in &uses {
            out.push_str(&format!("{}: in {inside}\n", at(map, *s)));
        }
        out
    })
}

/// `rain query expand TYPE`.
pub fn expand(path: &Path, name: &str, json_out: bool) -> Result<String, String> {
    let c = checked(path).map_err(report)?;
    let p = &c.program;
    let Some(t) = (0..p.types.len())
        .map(|i| rain_hir::TypeId(i as u32))
        .find(|t| type_named(p, *t, name))
    else {
        return Err(format!("there's no type `{name}`"));
    };
    let methods: Vec<&str> = p
        .derived
        .iter()
        .filter(|(dt, _)| *dt == t)
        .map(|(_, s)| s.as_str())
        .collect();
    Ok(if json_out {
        format!(
            "{}\n",
            json!({"version": 1, "type": p.ty(t).name, "methods": methods})
        )
    } else if methods.is_empty() {
        format!("{} derives nothing\n", p.ty(t).name)
    } else {
        methods.join("\n")
    })
}

/// Functions reachable by calls, in both directions.
struct Calls {
    callers: BTreeMap<FuncId, BTreeSet<FuncId>>,
}

impl Calls {
    fn new(p: &Program) -> Calls {
        let mut callers: BTreeMap<FuncId, BTreeSet<FuncId>> = BTreeMap::new();
        for (i, f) in p.funcs.iter().enumerate() {
            let FuncBody::Code(body) = &f.body else {
                continue;
            };
            let mut calls = Vec::new();
            body.expr.calls(&mut calls);
            for c in calls {
                callers.entry(c).or_default().insert(FuncId(i as u32));
            }
        }
        Calls { callers }
    }

    /// Everything that calls one of `from`, directly or not.
    fn callers_of(&self, from: &BTreeSet<FuncId>) -> BTreeSet<FuncId> {
        let mut out = BTreeSet::new();
        let mut todo: Vec<FuncId> = from.iter().copied().collect();
        while let Some(f) = todo.pop() {
            for c in self.callers.get(&f).into_iter().flatten() {
                if out.insert(*c) {
                    todo.push(*c);
                }
            }
        }
        out
    }
}

/// What changed since `rain check` last saved its cache: the functions
/// whose text differs (or that are new), whether declarations changed, and
/// the program.
pub struct Changes {
    pub checked: Checked,
    pub declarations_changed: bool,
    pub changed: BTreeSet<FuncId>,
    /// Functions that call a changed one, directly or not.
    pub callers: BTreeSet<FuncId>,
}

/// Compares the project at `path` with `rain check`'s cache.
pub fn changes(path: &Path) -> Result<Changes, String> {
    // Checked: the bodies whose text changed (or that have no record), and
    // every body whose record names one of them, directly or not (their
    // callers). Any other body is unchanged and names none of them, so it
    // can't be a caller.
    let pick = |p: &Program,
                today: &BTreeMap<String, String>,
                refs: &BTreeMap<String, (&str, &[std::rc::Rc<str>])>|
     -> BTreeSet<String> {
        // Functions with code of their own (not intrinsics, C functions,
        // abstract or generated ones, which have no records).
        let keys = p.func_keys();
        let with_code: BTreeSet<&str> = p
            .funcs
            .iter()
            .zip(&keys)
            .filter(|(f, _)| {
                !matches!(
                    f.body,
                    FuncBody::Intrinsic
                        | FuncBody::Extern(_)
                        | FuncBody::Abstract
                        | FuncBody::Constructor(_)
                        | FuncBody::Getter(_)
                        | FuncBody::Setter(_)
                )
            })
            .map(|(_, k)| k.as_str())
            .collect();
        let mut named_by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (k, (_, r)) in refs {
            for x in r.iter() {
                if let Some(f) = x.strip_prefix("f:") {
                    named_by.entry(f).or_default().push(k);
                }
            }
        }
        let mut out: BTreeSet<String> = BTreeSet::new();
        let mut todo: Vec<&str> = today
            .iter()
            .filter(|(k, h)| {
                with_code.contains(k.as_str()) && refs.get(*k).is_none_or(|(saved, _)| saved != h)
            })
            .map(|(k, _)| k.as_str())
            .collect();
        while let Some(k) = todo.pop() {
            if out.insert(k.to_string()) {
                todo.extend(named_by.get(k).into_iter().flatten().copied());
            }
        }
        out
    };
    let (c, cache) = checked_leaving_out(path, std::rc::Rc::new(pick)).map_err(report)?;
    let saved = cache.all_saved_hashes();
    if saved.is_empty() {
        return Err(
            "there's no earlier `rain check` to compare with; run `rain check` first".into(),
        );
    }
    let p = &c.program;
    let keys = p.func_keys();
    let ours: BTreeSet<usize> = c
        .project
        .drops
        .iter()
        .enumerate()
        .filter(|(_, d)| !d.std)
        .map(|(i, _)| i)
        .collect();
    let mut changed = BTreeSet::new();
    for (i, f) in p.funcs.iter().enumerate() {
        if !ours.contains(&f.drop) || !matches!(f.body, FuncBody::Code(_)) {
            continue;
        }
        let Some(span) = p.def_spans.get(i).copied().flatten() else {
            continue;
        };
        if saved.get(&keys[i]).map(String::as_str)
            != Some(crate::check_cache::text_hash(&c.project.map, span).as_str())
        {
            changed.insert(FuncId(i as u32));
        }
    }
    let callers: BTreeSet<FuncId> = Calls::new(p)
        .callers_of(&changed)
        .difference(&changed)
        .copied()
        .collect();
    let declarations_changed = !cache.same_fingerprint(&c.print);
    Ok(Changes {
        checked: c,
        declarations_changed,
        changed,
        callers,
    })
}

/// `rain query affected`.
pub fn affected(path: &Path, json_out: bool) -> Result<String, String> {
    let ch = changes(path)?;
    let p = &ch.checked.program;
    let map = &ch.checked.project.map;
    let item = |f: &FuncId| json!({"name": name_of(p, *f), "at": loc(map, p.func(*f).span)});
    let tests: Vec<&rain_hir::TestDef> = p
        .tests
        .iter()
        .filter(|t| ch.changed.contains(&t.func) || ch.callers.contains(&t.func))
        .collect();
    let non_tests = |set: &BTreeSet<FuncId>| -> Vec<FuncId> {
        set.iter()
            .copied()
            .filter(|f| !p.tests.iter().any(|t| t.func == *f))
            .collect()
    };
    let changed = non_tests(&ch.changed);
    let callers = non_tests(&ch.callers);
    Ok(if json_out {
        format!(
            "{}\n",
            json!({
                "version": 1,
                "declarations_changed": ch.declarations_changed,
                "changed": changed.iter().map(item).collect::<Vec<_>>(),
                "callers": callers.iter().map(item).collect::<Vec<_>>(),
                "tests": tests.iter().map(|t| json!({"name": t.name, "at": loc(map, t.span)})).collect::<Vec<_>>(),
            })
        )
    } else {
        let mut out = String::new();
        if ch.declarations_changed {
            out.push_str("declarations changed since the last check\n");
        }
        let list = |title: &str, xs: Vec<String>, out: &mut String| {
            if !xs.is_empty() {
                out.push_str(&format!("{title}:\n"));
                for x in xs {
                    out.push_str(&format!("  {x}\n"));
                }
            }
        };
        list(
            "changed",
            changed.iter().map(|f| name_of(p, *f)).collect(),
            &mut out,
        );
        list(
            "callers",
            callers.iter().map(|f| name_of(p, *f)).collect(),
            &mut out,
        );
        list(
            "tests",
            tests.iter().map(|t| format!("{:?}", t.name)).collect(),
            &mut out,
        );
        if out.is_empty() {
            out.push_str("nothing changed since the last check\n");
        }
        out
    })
}
