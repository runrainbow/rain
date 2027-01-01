//! `rain dev` (SPEC §16, decided for M10): runs a program as a native dev
//! build and keeps it running while its files change.
//!
//! A watcher thread follows the project's files (each loaded `.rn` file and
//! `rain.yml`) through the system's file notifications (inotify, FSEvents),
//! polling only where those don't work. On a change the project is checked
//! again (only the edited bodies, when nothing else changed):
//!
//! - with errors, they're printed and the old code keeps running;
//! - with the same declarations (types, signatures, fields, constants,
//!   requires, manifests), the new code is compiled into a patch the
//!   program loads while it runs: calls that start from now on run it,
//!   frames already running finish the old code, and every value the
//!   program holds stays as it was;
//! - otherwise the program restarts, losing its state, and says why.
//!
//! A program that has exited (or panicked) runs again on the next change.
//! When the `rain` binary itself is rebuilt, `rain dev` stops the program
//! and starts again as the new binary, with the same arguments.
//! Messages go to stderr, prefixed `rain dev:`; the program's output goes
//! to stdout.

use crate::drop;
use crate::manifest::Capability;
use rain_diagnostics::{FileId, Severity, render};
use rain_hir::FuncBody;
use rain_syntax::ast;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

/// Files to watch, and their stamps when they were read.
type Watch = (Vec<PathBuf>, Vec<Option<(SystemTime, u64)>>);

/// What `rain dev` knows about the code that's running: its files (as
/// last read), the checker's state, where each file's bodies are, and each
/// function's capabilities. A fast build after an edit updates it.
struct Live {
    project: drop::Project,
    core: drop::Drop,
    session: rain_hir::Session,
    /// Each file's body regions ([`regions`]), in the text as last read.
    regions: BTreeMap<FileId, Vec<(u32, u32)>>,
    /// Each lowered function's capabilities, by symbol.
    caps: BTreeMap<String, BTreeSet<Capability>>,
    /// The declarations' fingerprint.
    print: String,
    /// What it was built from.
    watch: Watch,
    /// Functions checked again since the running code was built (by builds
    /// that failed): lowered with the next swap.
    stale: BTreeSet<rain_hir::FuncId>,
    /// Functions that only moved since then: they go with
    /// the next swap as stubs, which take their new spans without new code.
    moved: BTreeSet<rain_hir::FuncId>,
    /// Who calls each function, once a generic or yielding body changed.
    callers: Option<BTreeMap<rain_hir::FuncId, BTreeSet<rain_hir::FuncId>>>,
}

/// What `rain dev` keeps between full builds: parsed files.
#[derive(Default)]
struct Caches {
    parse: drop::ParseCache,
}

thread_local! {
    /// What `rain dev`'s latest check printed, each diagnostic as JSON:
    /// what the program reads with `Os.dev_diagnostics` and agents with
    /// `GET /diagnostics`.
    static CHECKED: std::cell::RefCell<Vec<(String, Severity)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A check starts: forgets the last one's diagnostics.
fn begin_check() {
    CHECKED.with(|c| c.borrow_mut().clear());
}

/// Keeps diagnostics a check printed.
fn record(map: &rain_diagnostics::SourceMap, diags: &[rain_diagnostics::Diagnostic]) {
    let items = render::json_items(map, diags);
    CHECKED.with(|c| c.borrow_mut().extend(items));
}

/// The latest check's diagnostics, as `rain check --format=json` writes
/// them (without the newline).
pub(crate) fn checked_json() -> String {
    CHECKED.with(|c| render::json_join(&c.borrow()))
}

/// Whether a project has errors that stop checking (all but naming ones).
fn structural(project: &drop::Project) -> bool {
    project
        .diagnostics
        .iter()
        .any(|d| d.severity() == Severity::Error && !d.code.id.starts_with("E020"))
}

/// Checks and lowers the whole project at `path`, keeping what a fast build
/// needs; the project with its diagnostics, and the files to watch, if that
/// fails.
fn full_build(
    path: &Path,
    caches: &mut Caches,
) -> Result<(Live, rain_mir::Program), (drop::Project, Watch)> {
    begin_check();
    // Dependencies from their interface files where those are up to date
    // (docs/interfaces.md); every drop from source if one didn't load.
    let mut from_source = false;
    loop {
        let r = full_build_once(path, caches, from_source);
        match r {
            Err(Retry) if !from_source => from_source = true,
            Err(Retry) => unreachable!("a load from source has no interface files"),
            Ok(r) => return r,
        }
    }
}

/// A full build found a body of an interface file that didn't load.
struct Retry;

#[allow(clippy::type_complexity)]
fn full_build_once(
    path: &Path,
    caches: &mut Caches,
    from_source: bool,
) -> Result<Result<(Live, rain_mir::Program), (drop::Project, Watch)>, Retry> {
    let mut project = crate::timed("load", || {
        if from_source {
            drop::load_from_source(path, false)
        } else {
            drop::load_with_interfaces_cached(path, &mut caches.parse)
        }
    });
    // Stamped as read, so an edit made while checking still counts.
    let list = watched(&project, path);
    let stamps = stamp(&list);
    let watch = (list, stamps);
    let fail = |mut project: drop::Project, watch: Watch| {
        crate::mark_root_causes(&mut project.diagnostics);
        Ok(Err((project, watch)))
    };
    if structural(&project) || project.drops.iter().all(|d| d.files.is_empty()) {
        return fail(project, watch);
    }
    // `rain check`'s cache: a session checks every body, but the ownership
    // check reuses the results of unchanged ones, and the cache is saved
    // for the next full build (or `rain check`, `rain build`).
    let mut cache = crate::check_cache::CheckCache::open(path, &project);
    let core = crate::take_core(&mut project);
    let (mut session, diags) = {
        let input = crate::hir_input(&project, &core);
        let (session, diags, times) =
            rain_hir::Session::check(&input, Some(&mut cache as &mut dyn rain_hir::BodyCache));
        for (name, d) in times {
            crate::timing(name, d);
        }
        (session, diags)
    };
    project.diagnostics.extend(diags);
    if !session.program().unloadable.is_empty() {
        crate::unloadable_note(session.program());
        return Err(Retry);
    }
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        return fail(project, watch);
    }
    // A return or block type inferred from a body changed: the saved
    // ownership results may not hold.
    if !cache.inferred_unchanged(session.program()) {
        session.forget_unchanged();
    }
    let program = session.program();
    let mir = crate::timed("lower", || rain_mir::lower::lower(program));
    let checked = crate::timed("borrowck", || crate::borrowck(&project, program, &mir));
    let found_in = crate::check_cache::found_in(&mir, &checked);
    let mut diags: Vec<rain_diagnostics::Diagnostic> =
        checked.into_iter().map(|(_, d)| d).collect();
    diags.extend(mir.diags.iter().cloned());
    let per_fn = crate::caps::per_function(&project, &mir, &BTreeMap::new());
    let used = crate::caps::by_drop(&project, &mir, &per_fn, &[]);
    diags.extend(crate::caps::check_with(&project, &used));
    diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
    project.diagnostics.extend(diags);
    let saved = crate::timed("cache", || {
        cache.save(
            &project.map,
            program,
            &mir,
            &per_fn,
            &project.diagnostics,
            &found_in,
        )
    });
    // Interface files for dependencies read from source (the core library
    // is the session's, so it's lent to the project meanwhile).
    project.core = Some(core);
    crate::write_interfaces(&project, program, &saved);
    let core = project.core.take().expect("the core library");
    // Rechecks change bodies: nothing later may reuse results by it.
    session.forget_unchanged();
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        return fail(project, watch);
    }
    crate::mark_root_causes(&mut project.diagnostics);
    // Warnings still show.
    if !project.diagnostics.is_empty() {
        eprint!("{}", render::human(&project.map, &project.diagnostics));
        record(&project.map, &project.diagnostics);
    }
    let caps = mir
        .funcs
        .iter()
        .zip(&per_fn.caps)
        .filter(|(f, _)| !f.skipped)
        .map(|(f, c)| (f.symbol.clone(), c.clone()))
        .collect();
    let mut regs = BTreeMap::new();
    for (d, drop) in project.drops.iter().enumerate() {
        if drop.std {
            continue;
        }
        for (k, f) in drop.files.iter().enumerate() {
            let text = &project.map.file(f.id).text;
            regs.insert(f.id, regions(&f.ast, text, d == 0 && k == 0));
        }
    }
    Ok(Ok((
        Live {
            project,
            core,
            session,
            regions: regs,
            caps,
            print: cache.print().to_string(),
            watch,
            stale: BTreeSet::new(),
            moved: BTreeSet::new(),
            callers: None,
        },
        mir,
    )))
}

/// The regions of a file's text that are bodies: each method's (from the
/// end of its first line to its `end`, or a one-line method's expression),
/// each test block's, and in the entry
/// file each top-level statement. An edit that changes text only inside
/// them can be checked quickly ([`fast_build`]).
fn regions(ast: &ast::File, text: &str, entry: bool) -> Vec<(u32, u32)> {
    fn body(text: &str, head: usize, end: usize) -> Option<(u32, u32)> {
        let h = crate::check_cache::head_of(text, head).end;
        let e = end
            .checked_sub(3)
            .filter(|e| text.get(*e..end) == Some("end"))?;
        (h <= e).then_some((h as u32, e as u32))
    }
    fn walk(items: &[ast::Expr], text: &str, out: &mut Vec<(u32, u32)>) {
        for e in items {
            match &e.kind {
                ast::ExprKind::Def(d) if d.one_line => {
                    if let Some(b) = d.body.first() {
                        out.push((b.span.start, e.span.end));
                    }
                }
                ast::ExprKind::Def(d) if !d.body.is_empty() => {
                    if let Some(r) = body(text, d.name.span.start as usize, e.span.end as usize) {
                        out.push(r);
                    }
                }
                ast::ExprKind::Test { .. } => {
                    if let Some(r) = body(text, e.span.start as usize, e.span.end as usize) {
                        out.push(r);
                    }
                }
                ast::ExprKind::TypeDecl(t) => walk(&t.body, text, out),
                ast::ExprKind::Enum(en) => walk(&en.body, text, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&ast.items, text, &mut out);
    if entry {
        for e in &ast.items {
            if !e.is_declaration() {
                out.push((e.span.start, e.span.end));
            }
        }
    }
    out.sort_unstable();
    out
}

/// A text without its regions: what must stay the same for a fast build.
fn outside(text: &str, regions: &[(u32, u32)]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0usize;
    for &(a, b) in regions {
        out.push_str(text.get(at..a as usize).unwrap_or(""));
        out.push('\u{1}');
        at = b as usize;
    }
    out.push_str(text.get(at..).unwrap_or(""));
    out
}

/// What a fast build did.
enum Fast {
    /// Nothing that matters changed.
    Unchanged,
    /// New code to swap in (only the functions that changed, or moved).
    Swap(Box<rain_mir::Program>),
    /// The edit has errors (they're printed): the old code keeps running.
    Failed,
    /// The edit changed more than bodies: build everything.
    Slow,
}

/// Takes an edit of `changed` files that touches only bodies: checks the
/// changed bodies again and lowers just those functions (and the ones that
/// moved, or inline changed generic or yielding code).
///
/// A function that only moved isn't lowered (its panic sites count from
/// its start): it comes as a stub with its new span, and keeps its code
/// (docs/dev.md, "Panic positions").
fn fast_build(live: &mut Live, changed: &BTreeSet<PathBuf>) -> Fast {
    let mut edits = Vec::new();
    let mut updates = Vec::new();
    for path in changed {
        let found = live.project.drops.iter().enumerate().find_map(|(d, drop)| {
            (!drop.std)
                .then(|| {
                    drop.files
                        .iter()
                        .position(|f| &f.path == path)
                        .map(|k| (d, k))
                })
                .flatten()
        });
        let Some((d, k)) = found else {
            return Fast::Slow;
        };
        // A dependency read from its interface file has no bodies to
        // check again here: a full build reads it from source, and checks
        // again what its edit reaches.
        if live.project.drops[d].from_interface {
            return Fast::Slow;
        }
        let id = live.project.drops[d].files[k].id;
        let Ok(text) = std::fs::read_to_string(path) else {
            return Fast::Slow;
        };
        let old_text = &live.project.map.file(id).text;
        if *old_text == text {
            continue;
        }
        let parsed = rain_syntax::parse(id, &text);
        if !parsed.errors.is_empty() || !rain_syntax::naming::check(&parsed.file).is_empty() {
            // The full build reports them.
            return Fast::Slow;
        }
        let new_regions = regions(&parsed.file, &text, d == 0 && k == 0);
        let old_regions = &live.regions[&id];
        if old_regions.len() != new_regions.len()
            || outside(old_text, old_regions) != outside(&text, &new_regions)
        {
            return Fast::Slow;
        }
        let regs: Vec<rain_hir::Region> = old_regions
            .iter()
            .zip(&new_regions)
            .map(|(&o, &n)| rain_hir::Region {
                old: o,
                new: n,
                changed: old_text.get(o.0 as usize..o.1 as usize)
                    != text.get(n.0 as usize..n.1 as usize),
            })
            .collect();
        edits.push(rain_hir::FileEdit {
            file: id,
            regions: regs,
        });
        updates.push((d, k, id, text, parsed.file, new_regions));
    }
    if edits.is_empty() {
        return Fast::Unchanged;
    }
    for (d, k, id, text, tree, regs) in updates {
        live.project.map.replace(id, text);
        live.project.drops[d].files[k].ast = std::rc::Rc::new(tree);
        live.regions.insert(id, regs);
    }
    begin_check();
    let r = {
        let input = crate::hir_input(&live.project, &live.core);
        crate::timed("recheck", || live.session.recheck(&input, &edits))
    };
    if r.declarations_changed {
        return Fast::Slow;
    }
    live.stale.extend(r.rechecked.iter().copied());
    let map = &live.project.map;
    if !r.diagnostics.is_empty() {
        eprint!("{}", render::human(map, &r.diagnostics));
        record(map, &r.diagnostics);
    }
    if render::count(&r.diagnostics, Severity::Error) > 0 {
        report_count(&r.diagnostics);
        return Fast::Failed;
    }
    let prog = live.session.program();
    // Code that inlines changed generic or yielding code is lowered again.
    let inlined =
        |f: rain_hir::FuncId| prog.func(f).block.is_some() || !prog.generic_params(f).is_empty();
    // A moved generic or yielding function is lowered still: its callers
    // carry copies of its code, with its positions, which may be in
    // another file than theirs.
    for f in &r.moved {
        if inlined(*f) {
            live.stale.insert(*f);
        } else {
            live.moved.insert(*f);
        }
    }
    let mut lower: BTreeSet<rain_hir::FuncId> = live.stale.clone();
    let mut todo: Vec<rain_hir::FuncId> =
        live.stale.iter().copied().filter(|f| inlined(*f)).collect();
    if !todo.is_empty() {
        let callers = live.callers.get_or_insert_with(|| callers_of(prog));
        for f in &r.rechecked {
            if let FuncBody::Code(b) = &prog.func(*f).body {
                let mut calls = Vec::new();
                b.expr.calls(&mut calls);
                for c in calls {
                    callers.entry(c).or_default().insert(*f);
                }
            }
        }
        while let Some(f) = todo.pop() {
            for c in callers.get(&f).into_iter().flatten() {
                if lower.insert(*c) && inlined(*c) {
                    todo.push(*c);
                }
            }
        }
    }
    let mir = crate::timed("lower", || {
        rain_mir::lower::lower_only_with_stubs(prog, &lower, &live.moved)
    });
    let mut diags = rain_mir::borrowck::check(&mir);
    diags.extend(mir.diags.iter().cloned());
    // Capabilities: stubs bring what they used before.
    let summaries: BTreeMap<usize, crate::caps::Summary> = mir
        .funcs
        .iter()
        .enumerate()
        .filter(|(_, f)| f.skipped)
        .map(|(i, f)| {
            (
                i,
                crate::caps::Summary {
                    caps: live.caps.get(&f.symbol).cloned().unwrap_or_default(),
                    uses: BTreeMap::new(),
                },
            )
        })
        .collect();
    let per_fn = crate::caps::per_function(&live.project, &mir, &summaries);
    let used = crate::caps::by_drop(&live.project, &mir, &per_fn, &[]);
    diags.extend(crate::caps::check_with(&live.project, &used));
    // A body-only edit can't add a C function (that's a declaration), so
    // the full build's link found them all.
    if !diags.is_empty() {
        let mut project_diags = diags;
        project_diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
        eprint!("{}", render::human(map, &project_diags));
        record(map, &project_diags);
        if render::count(&project_diags, Severity::Error) > 0 {
            report_count(&project_diags);
            return Fast::Failed;
        }
    }
    for (f, c) in mir.funcs.iter().zip(&per_fn.caps) {
        if !f.skipped {
            live.caps.insert(f.symbol.clone(), c.clone());
        }
    }
    Fast::Swap(Box::new(mir))
}

/// Who calls each function, in the checked program.
fn callers_of(p: &rain_hir::Program) -> BTreeMap<rain_hir::FuncId, BTreeSet<rain_hir::FuncId>> {
    let mut out: BTreeMap<rain_hir::FuncId, BTreeSet<rain_hir::FuncId>> = BTreeMap::new();
    for (i, f) in p.funcs.iter().enumerate() {
        if let FuncBody::Code(b) = &f.body {
            let mut calls = Vec::new();
            b.expr.calls(&mut calls);
            for c in calls {
                out.entry(c).or_default().insert(rain_hir::FuncId(i as u32));
            }
        }
    }
    out
}

/// Prints how many errors there are.
fn report_count(diags: &[rain_diagnostics::Diagnostic]) {
    let n = render::count(diags, Severity::Error);
    eprintln!(
        "error: {n} error{}; run `rain explain <code>` for details",
        if n == 1 { "" } else { "s" }
    );
}

/// The files a project was loaded from: what the watcher looks at.
fn watched(project: &drop::Project, path: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = project
        .drops
        .iter()
        .filter(|d| !d.std)
        .flat_map(|d| {
            d.files.iter().flat_map(|f| {
                std::iter::once(f.path.clone())
                    .chain(f.templates.iter().map(|t| t.2.clone()))
                    // The folders embedded files are in: a file added or
                    // removed there changes what a pattern matches. Their
                    // contents aren't watched, since dev mode reads them
                    // from disk (SPEC §11).
                    .chain(f.embeds.iter().flat_map(|e| {
                        e.files
                            .iter()
                            .filter_map(|x| x.path.parent().map(Path::to_path_buf))
                    }))
            })
        })
        .collect();
    if let Some(m) = drop::find_manifest(path) {
        out.push(m);
    }
    for d in project
        .drops
        .iter()
        .filter(|d| !d.std && d.manifest.is_some())
    {
        if let Some(m) = d.files.first().and_then(|f| drop::find_manifest(&f.path)) {
            out.push(m);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Each file's modification time and size (`None` if it's gone).
fn stamp(files: &[PathBuf]) -> Vec<Option<(SystemTime, u64)>> {
    files
        .iter()
        .map(|f| {
            std::fs::metadata(f)
                .ok()
                .map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()))
        })
        .collect()
}

fn note(msg: &str) {
    eprintln!("rain dev: {msg}");
}

/// A file's identity and content stamp: modification time, size and
/// inode (a rebuild that renames a new file over it changes the inode
/// even within one tick of the clock).
type ExeStamp = (SystemTime, u64, u64);

fn exe_stamp(path: &Path) -> Option<ExeStamp> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((
        m.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        m.len(),
        m.ino(),
    ))
}

/// Whether the `rain` binary was replaced:
///
/// it differs from `start`, what it was when `rain dev`
/// started, and is the same as at the last look (`last`, updated here),
/// so a binary still being written isn't run. A binary that's gone (in
/// the middle of a rebuild) isn't a change.
fn exe_replaced(start: ExeStamp, now: Option<ExeStamp>, last: &mut Option<ExeStamp>) -> bool {
    let stable = now.is_some() && now == *last;
    *last = now;
    stable && now != Some(start)
}

/// Set once the `rain` binary was replaced: `rain dev` restarts as it.
static NEW_RAIN: AtomicBool = AtomicBool::new(false);

/// The `rain` binary as it was started (`current_exe` names a replaced
/// one differently on Linux, `... (deleted)`), and its stamp.
static EXE: std::sync::OnceLock<Option<(PathBuf, ExeStamp)>> = std::sync::OnceLock::new();

/// Stops nothing itself: called with no program running, it replaces this
/// process with the new `rain` binary, with the same arguments (the first
/// one included) and environment. Returns only if that failed, with why;
/// the flag is cleared then, so the old binary goes on.
fn restart_as_new_rain() -> String {
    use std::os::unix::process::CommandExt;
    NEW_RAIN.store(false, Ordering::Relaxed);
    let Some(Some((exe, _))) = EXE.get() else {
        return "no path to the rain binary".to_string();
    };
    note("the rain binary changed; restarting with the new one");
    let mut args = std::env::args_os();
    let mut cmd = std::process::Command::new(exe);
    if let Some(a0) = args.next() {
        cmd.arg0(a0);
    }
    cmd.args(args);
    cmd.exec().to_string()
}

/// Prints a build's errors.
fn report(project: &drop::Project) {
    eprint!("{}", render::human(&project.map, &project.diagnostics));
    record(&project.map, &project.diagnostics);
    let n = render::count(&project.diagnostics, Severity::Error);
    if n > 0 {
        eprintln!(
            "error: {n} error{}; run `rain explain <code>` for details",
            if n == 1 { "" } else { "s" }
        );
    }
}

/// What the program's thread is told about.
pub enum Event {
    /// Watched files changed.
    Changed(Vec<PathBuf>),
    /// An API request.
    Api(crate::dev_api::Request),
    /// The native program of this generation ended.
    Ended(u64),
    /// The `rain` binary was replaced ([`NEW_RAIN`] is set).
    NewRain,
}

/// Whether the program is running, or why not.
#[derive(Clone, Copy, PartialEq)]
enum State {
    Running,
    Exited,
    Panicked,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Exited => "exited",
            State::Panicked => "panicked",
        }
    }
}

/// Diagnostics as the list `rain check --format=json` prints.
fn diagnostics_json(project: &drop::Project) -> serde_json::Value {
    let v: serde_json::Value =
        serde_json::from_str(&render::json(&project.map, &project.diagnostics))
            .unwrap_or(serde_json::Value::Null);
    v["diagnostics"].clone()
}

/// A location as JSON: file, line, column.
fn location(map: &rain_diagnostics::SourceMap, span: rain_diagnostics::Span) -> serde_json::Value {
    let f = map.file(span.file);
    let lc = f.line_col(span.start);
    serde_json::json!({"file": f.name, "line": lc.line, "col": lc.col})
}

/// The names `rain dev` gives an eval snippet's functions.
pub(crate) const EVAL_FN: &str = "rain_dev_eval";
pub(crate) const SEE_FN: &str = "rain_dev_see";

/// Checks and lowers the project with an eval snippet added: a private
/// function taking `locals` (name and type) whose last line's value goes to
/// [`SEE_FN`], in a file that sees every file of the main drop and every
/// drop it requires. An HTTP status and JSON body if that fails.
fn build_eval(
    path: &Path,
    current: &Live,
    code: &str,
    locals: &[(String, String)],
    caches: &mut Caches,
) -> Result<(rain_mir::Program, drop::Project), (u16, serde_json::Value)> {
    let mut project = drop::load_with(path, &mut caches.parse);
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        return Err((
            409,
            serde_json::json!({"error": "the program's files have errors", "diagnostics": diagnostics_json(&project)}),
        ));
    }
    let mut probe = crate::check_cache::Fingerprint::new(&project);
    let lines: Vec<&str> = code.trim_end().lines().collect();
    let Some((last, before)) = lines.split_last() else {
        return Err((400, serde_json::json!({"error": "`code` is empty"})));
    };
    let params: Vec<String> = locals.iter().map(|(n, t)| format!("{n} : {t}")).collect();
    let mut text = format!(
        "private def {SEE_FN}(x : T) forall T\nend\n\nprivate def {EVAL_FN}({})\n",
        params.join(", ")
    );
    for l in before {
        text.push_str("  ");
        text.push_str(l);
        text.push('\n');
    }
    text.push_str(&format!("  {SEE_FN}({})\nend\n", last.trim()));
    let id = project.map.add("(eval)".to_string(), text.clone());
    let parsed = rain_syntax::parse(id, &text);
    if !parsed.errors.is_empty() {
        project.diagnostics.extend(parsed.errors);
        return Err((
            400,
            serde_json::json!({"diagnostics": diagnostics_json(&project), "source": text}),
        ));
    }
    let Some(main) = project.drops.first_mut() else {
        return Err((409, serde_json::json!({"error": "there's no program"})));
    };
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
        path: PathBuf::from("(eval)"),
        ast: std::rc::Rc::new(parsed.file),
        requires,
        drop_requires,
        templates: Vec::new(),
        embeds: Vec::new(),
    });
    probe.skip = Some(id);
    let program = crate::type_check(
        &mut project,
        Some(&mut probe as &mut dyn rain_hir::BodyCache),
    );
    // Positions are in the wrapper around the snippet, so it comes along.
    let failed = |project: &drop::Project| {
        (
            400,
            serde_json::json!({"diagnostics": diagnostics_json(project), "source": text}),
        )
    };
    let Some(program) = program else {
        return Err(failed(&project));
    };
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        return Err(failed(&project));
    }
    if probe.print != current.print {
        return Err((
            409,
            serde_json::json!({"error": "the program's declarations changed since it was built; wait for it to restart"}),
        ));
    }
    let mir = rain_mir::lower::lower(&program);
    let mut diags = rain_mir::borrowck::check(&mir);
    diags.extend(mir.diags.iter().cloned());
    if !diags.is_empty() {
        project.diagnostics.extend(diags);
        if render::count(&project.diagnostics, Severity::Error) > 0 {
            return Err(failed(&project));
        }
    }
    Ok((mir, project))
}

/// The folder for `.rain/dev-api.json`: the drop's root, or a single
/// file's folder.
fn api_dir(path: &Path) -> PathBuf {
    if path.extension().is_some_and(|e| e == "rn") {
        return path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    }
    drop::find_manifest(path)
        .and_then(|m| m.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| path.to_path_buf())
}

/// Runs `rain dev` on the project at `path`, with the agent API if `api`.
/// Returns only if the watcher stops (it doesn't, short of the process
/// being stopped).
/// How long to let an editor finish writing after a change, in ms: short
/// with file notifications (a write still in progress is seen again by
/// the event that follows it), longer when polling.
static SETTLE_MS: AtomicU64 = AtomicU64::new(50);

/// Waits for an editor to finish writing.
fn settle_pause() {
    std::thread::sleep(Duration::from_millis(SETTLE_MS.load(Ordering::Relaxed)));
}

/// The folders whose notifications cover the files in `files`: each
/// file's folder, and each watched folder itself (an `embed` pattern's,
/// where a file can appear).
fn watch_dirs(files: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut dirs = BTreeSet::new();
    for f in files {
        if f.is_dir() {
            dirs.insert(f.clone());
        }
        match f.parent() {
            Some(p) if !p.as_os_str().is_empty() => dirs.insert(p.to_path_buf()),
            _ => dirs.insert(PathBuf::from(".")),
        };
    }
    dirs
}

/// Watches the files in `files`, sending each change. File notifications wake it as soon as something in the
/// files' folders changes; it then compares each file's time and size
/// with what was read, so an event for another file, or one that changed
/// nothing, sends nothing. It also looks every second, in case a
/// notification was missed, and polls every 100 ms if notifications can't
/// be had (some network and container file systems).
fn watch_files(files: &Arc<Mutex<Watch>>, tx: &mpsc::Sender<Event>) {
    let files = Arc::clone(files);
    let tx = tx.clone();
    std::thread::spawn(move || {
        use notify::Watcher;
        let (wake_tx, wake_rx) = mpsc::channel::<()>();
        let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if res.is_ok() {
                let _ = wake_tx.send(());
            }
        })
        .ok();
        if watcher.is_some() {
            SETTLE_MS.store(10, Ordering::Relaxed);
        }
        let mut watched: BTreeSet<PathBuf> = BTreeSet::new();
        let mut since_look = Duration::ZERO;
        let exe = EXE.get().cloned().flatten();
        let mut exe_last = exe.as_ref().map(|e| e.1);
        loop {
            // Follow the folders of the files now loaded.
            if let Some(w) = watcher.as_mut() {
                let want = match files.lock() {
                    Ok(f) => watch_dirs(&f.0),
                    Err(_) => return,
                };
                for d in watched.difference(&want) {
                    let _ = w.unwatch(d);
                }
                for d in want.difference(&watched) {
                    if w.watch(d, notify::RecursiveMode::NonRecursive).is_err() {
                        // Not watchable: back to polling.
                        SETTLE_MS.store(50, Ordering::Relaxed);
                    }
                }
                watched = want;
            }
            let tick = Duration::from_millis(100);
            let woke = match wake_rx.recv_timeout(tick) {
                Ok(()) => true,
                Err(mpsc::RecvTimeoutError::Timeout) => false,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // The watcher stopped: poll from now on.
                    watcher = None;
                    SETTLE_MS.store(50, Ordering::Relaxed);
                    std::thread::sleep(tick);
                    false
                }
            };
            while wake_rx.try_recv().is_ok() {}
            since_look += tick;
            let look = woke
                || watcher.is_none()
                || SETTLE_MS.load(Ordering::Relaxed) == 50
                || since_look >= Duration::from_secs(1);
            if !look {
                continue;
            }
            since_look = Duration::ZERO;
            if let Some((path, start)) = &exe
                && !NEW_RAIN.load(Ordering::Relaxed)
                && exe_replaced(*start, exe_stamp(path), &mut exe_last)
            {
                NEW_RAIN.store(true, Ordering::Relaxed);
                if tx.send(Event::NewRain).is_err() {
                    return;
                }
            }
            let changed: Vec<PathBuf> = match files.lock() {
                Ok(mut w) => {
                    let now = stamp(&w.0);
                    let changed =
                        w.0.iter()
                            .zip(now.iter().zip(&w.1))
                            .filter(|(_, (a, b))| a != b)
                            .map(|(p, _)| p.clone())
                            .collect();
                    w.1 = now;
                    changed
                }
                Err(_) => return,
            };
            if !changed.is_empty() && tx.send(Event::Changed(changed)).is_err() {
                return;
            }
        }
    });
}

/// Waits for a file to change, leaving out programs' ends and refusing API
/// requests (there's no program to ask); `false` when nothing can change
/// any more.
fn wait_for_change(rx: &mpsc::Receiver<Event>) -> bool {
    loop {
        match rx.recv() {
            Err(_) => return false,
            Ok(Event::Changed(_) | Event::NewRain) => return true,
            Ok(Event::Api(req)) => {
                let a = diagnostics_answer(&req).unwrap_or_else(|| {
                    (
                        409,
                        serde_json::json!({"error": "the program doesn't compile; fix the errors first"}),
                    )
                });
                let _ = req.reply.send(a);
            }
            Ok(Event::Ended(_)) => {}
        }
    }
}

/// `rain dev` (docs/dev.md): the program runs as a native dev build in a
/// child process ([`crate::native_dev`]), and each edit that keeps the
/// declarations is compiled into a patch it loads.
pub fn dev(path: &Path, api: bool) -> ExitCode {
    EXE.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let stamp = exe_stamp(&exe)?;
        Some((exe, stamp))
    });
    // With no program running: start again as a new `rain` binary.
    let restart = || {
        if NEW_RAIN.load(Ordering::Relaxed) {
            let why = restart_as_new_rain();
            note(&format!(
                "can't start the new rain binary ({why}); going on with this one"
            ));
        }
    };
    let files: Arc<Mutex<Watch>> = Arc::new(Mutex::new((Vec::new(), Vec::new())));
    let (tx, rx) = mpsc::channel::<Event>();
    watch_files(&files, &tx);
    if api {
        match crate::dev_api::start(&api_dir(path), tx.clone()) {
            Ok(a) => note(&format!(
                "agent API on http://127.0.0.1:{} (token in {})",
                a.port,
                crate::display(&a.file)
            )),
            Err(e) => {
                eprintln!("error: can't start the agent API: {e}");
                return ExitCode::from(1);
            }
        }
    }
    let set_files = |w: &Watch| {
        if let Ok(mut f) = files.lock() {
            *f = w.clone();
        }
    };
    let mut caches = Caches::default();
    let mut ready: Option<(Live, rain_mir::Program)> = None;
    let mut generation = 0u64;
    'outer: loop {
        // Build until it compiles.
        let (mut live, mir) = loop {
            restart();
            if let Some(b) = ready.take() {
                break b;
            }
            // A cold cache can take a while (the standard library compiles
            // first): say so, so the terminal doesn't look stuck.
            note("building");
            match full_build(path, &mut caches) {
                Ok(b) => break b,
                Err((project, watch)) => {
                    report(&project);
                    set_files(&watch);
                    note("waiting for changes");
                    if !wait_for_change(&rx) {
                        return ExitCode::SUCCESS;
                    }
                    let _ = settle(&rx);
                }
            }
        };
        set_files(&live.watch);
        generation += 1;
        let this = generation;
        let name = live
            .project
            .drops
            .first()
            .map_or("main".to_string(), |d| d.name.clone());
        let ended = {
            let tx = tx.clone();
            move || {
                let _ = tx.send(Event::Ended(this));
            }
        };
        // For E0906, if the link can't find a C function.
        let c_functions = (mir.externs.clone(), mir.links.clone());
        let started = crate::native_dev::Running::start(
            live.session.program(),
            mir,
            &live.project.map,
            &name,
            api,
            ended,
        );
        let mut running = match started {
            Ok(r) => r,
            Err(e) => {
                let missing = crate::missing_c_functions(&c_functions.0, &c_functions.1, &e);
                if missing.is_empty() {
                    eprintln!("error: {e}");
                } else {
                    let map = &live.project.map;
                    eprint!("{}", render::human(map, &missing));
                    record(map, &missing);
                    report_count(&missing);
                }
                note("waiting for changes");
                if !wait_for_change(&rx) {
                    return ExitCode::SUCCESS;
                }
                let _ = settle(&rx);
                continue;
            }
        };
        note("running");
        tell(&mut running);
        let mut state = State::Running;
        let mut changed_paths: BTreeSet<PathBuf> = BTreeSet::new();
        'session: loop {
            let mut handle =
                |ev: Event,
                 changed: &mut BTreeSet<PathBuf>,
                 state: &mut State,
                 running: &mut crate::native_dev::Running| match ev {
                    Event::Changed(paths) => changed.extend(paths),
                    Event::Ended(g) if g == this && *state == State::Running => {
                        // A panic's report is the program's own (exit code 101).
                        if running.exit_code() == Some(i32::from(crate::PANIC_EXIT)) {
                            *state = State::Panicked;
                            note("the program panicked; waiting for changes");
                        } else {
                            *state = State::Exited;
                            note("the program exited; waiting for changes");
                        }
                    }
                    Event::Api(req) => {
                        let a = answer_native(&req, running, &live, state, path, &mut caches);
                        let _ = req.reply.send(a);
                    }
                    Event::Ended(_) | Event::NewRain => {}
                };
            match rx.recv() {
                Err(_) => return ExitCode::SUCCESS,
                Ok(ev) => handle(ev, &mut changed_paths, &mut state, &mut running),
            }
            while let Ok(ev) = rx.try_recv() {
                handle(ev, &mut changed_paths, &mut state, &mut running);
            }
            // The `rain` binary was rebuilt: the program stops as on a
            // restart, then the new binary starts over.
            if NEW_RAIN.load(Ordering::Relaxed) {
                drop(running);
                restart();
                ready = None;
                continue 'outer;
            }
            // An eval's patch failed: the program can't take more.
            if running.broken() {
                note("restarting: a patch failed to load (state is lost)");
                break 'session;
            }
            if changed_paths.is_empty() {
                continue;
            }
            // Let an editor finish writing; programs' ends are seen next
            // time round.
            settle_pause();
            while let Ok(ev) = rx.try_recv() {
                handle(ev, &mut changed_paths, &mut state, &mut running);
            }
            if state != State::Running {
                // It runs again with the new code.
                break 'session;
            }
            let started = std::time::Instant::now();
            let fast = fast_build(&mut live, &changed_paths);
            changed_paths.clear();
            crate::timing("dev build", started.elapsed());
            match fast {
                Fast::Unchanged => {}
                Fast::Failed => {
                    tell(&mut running);
                    note("the old code keeps running until the errors are fixed");
                }
                Fast::Swap(mir) => {
                    match crate::timed("swap", || running.swap(&mir, &live.project.map)) {
                        Ok(swap) => {
                            live.stale.clear();
                            live.moved.clear();
                            tell(&mut running);
                            if !swap.changed.is_empty()
                                && let Err(e) = running.swapped()
                            {
                                note(&format!("couldn't tell the program about the swap: {e}"));
                            }
                            report_swap(&swap);
                        }
                        Err(why) => {
                            note(&format!("restarting: {why} (state is lost)"));
                            break 'session;
                        }
                    }
                }
                Fast::Slow => match full_build(path, &mut caches) {
                    Err((project, watch)) => {
                        report(&project);
                        tell(&mut running);
                        set_files(&watch);
                        note("the old code keeps running until the errors are fixed");
                    }
                    Ok((next, mir)) if next.print != live.print => {
                        note("restarting: declarations changed (state is lost)");
                        ready = Some((next, mir));
                        break 'session;
                    }
                    Ok((next, mir)) => {
                        match crate::timed("swap", || running.swap(&mir, &next.project.map)) {
                            Ok(swap) => {
                                tell(&mut running);
                                if !swap.changed.is_empty()
                                    && let Err(e) = running.swapped()
                                {
                                    note(&format!("couldn't tell the program about the swap: {e}"));
                                }
                                report_swap(&swap);
                                set_files(&next.watch);
                                live = next;
                            }
                            Err(why) => {
                                note(&format!("restarting: {why} (state is lost)"));
                                ready = Some((next, mir));
                                break 'session;
                            }
                        }
                    }
                },
            }
        }
        // Its socket and port are free before the next one starts.
        drop(running);
    }
}

/// The JSON of `GET /inspect`.
fn inspect_json(
    map: &rain_diagnostics::SourceMap,
    fibers: &[crate::native_inspect::FiberInfo],
    state: &str,
) -> serde_json::Value {
    use serde_json::json;
    let fibers: Vec<serde_json::Value> = fibers
        .iter()
        .map(|f| {
            let frames: Vec<serde_json::Value> = f
                .frames
                .iter()
                .map(|fr| {
                    let locals: serde_json::Map<String, serde_json::Value> = fr
                        .locals
                        .iter()
                        .map(|l| (l.name.clone(), json!({"type": l.ty, "value": l.value})))
                        .collect();
                    json!({
                        "id": fr.id,
                        "function": fr.function,
                        "at": location(map, fr.span),
                        "locals": locals,
                    })
                })
                .collect();
            json!({"id": f.id, "state": f.state, "frames": frames})
        })
        .collect();
    json!({"version": 1, "state": state, "fibers": fibers})
}

/// Answers an API request for a native program (docs/dev.md).
fn answer_native(
    req: &crate::dev_api::Request,
    running: &mut crate::native_dev::Running,
    current: &Live,
    state_mut: &mut State,
    path: &Path,
    caches: &mut Caches,
) -> (u16, serde_json::Value) {
    use serde_json::json;
    if let Some(a) = diagnostics_answer(req) {
        return a;
    }
    let map = &current.project.map;
    let state = *state_mut;
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/inspect") => {
            if state != State::Running {
                return (200, inspect_json(map, &[], state.name()));
            }
            match running.inspect(map) {
                Ok((fibers, _)) => (200, inspect_json(map, &fibers, state.name())),
                Err(e) => (500, json!({"error": e})),
            }
        }
        ("POST", "/eval") => {
            let Some(code) = req.body["code"].as_str() else {
                return (
                    400,
                    json!({"error": "send {\"code\": \"...\"}, and optionally \"frame\": an id from /inspect"}),
                );
            };
            if state != State::Running {
                return (409, json!({"error": "the program isn't running"}));
            }
            let frame = req.body["frame"].as_u64().map(|f| f as usize);
            let locals = match frame {
                None => Vec::new(),
                Some(f) => match running.frame_locals(f) {
                    Some(l) => l,
                    None => return (404, json!({"error": format!("there's no frame {f}")})),
                },
            };
            let (mir, project) = match build_eval(path, current, code, &locals, caches) {
                Ok(b) => b,
                Err(e) => return e,
            };
            match running.eval(&mir, &project.map, frame) {
                Ok(Some((value, ty))) => (200, json!({"value": value, "type": ty})),
                Ok(None) => (200, json!({"value": null})),
                Err(Ok(raw)) => match running.parse_panic(&raw) {
                    Some(p) => {
                        let d = crate::panic_diagnostic(&project.map, &p);
                        let v: serde_json::Value =
                            serde_json::from_str(&render::json(&project.map, &[d]))
                                .unwrap_or_default();
                        (200, json!({"panic": v["diagnostics"][0]}))
                    }
                    None => (500, json!({"error": "the snippet panicked", "report": raw})),
                },
                Err(Err(why)) => (409, json!({"error": format!("can't run it now: {why}")})),
            }
        }
        ("POST", "/snapshot") => {
            if state != State::Running {
                return (409, json!({"error": "the program isn't running"}));
            }
            match running.snapshot() {
                Ok(n) => (200, json!({"id": format!("s{n}")})),
                Err((status, e)) => (status, json!({"error": e})),
            }
        }
        ("POST", "/rollback") => {
            let id = req.body["id"]
                .as_str()
                .and_then(|s| s.strip_prefix('s'))
                .and_then(|n| n.parse::<usize>().ok());
            let missing = || {
                (
                    404,
                    json!({"error": "no such snapshot; send {\"id\": \"s1\"}"}),
                )
            };
            let Some(n) = id else { return missing() };
            match running.rollback(n, state == State::Running) {
                Ok(true) => {
                    if state != State::Running {
                        note(&format!("rolled back to s{n}; running"));
                    }
                    *state_mut = State::Running;
                    (200, json!({"ok": true}))
                }
                Ok(false) => missing(),
                Err(e) => (500, json!({"error": format!("the rollback failed: {e}")})),
            }
        }
        (_, p) => (
            404,
            json!({"error": format!("no endpoint {} {p}; there are GET /inspect, GET /diagnostics, POST /eval, POST /snapshot and POST /rollback", req.method)}),
        ),
    }
}

/// `GET /diagnostics`: the latest check's diagnostics, as `rain check
/// --format=json` writes them, whether or not the program is running.
fn diagnostics_answer(req: &crate::dev_api::Request) -> Option<(u16, serde_json::Value)> {
    (req.method == "GET" && req.path == "/diagnostics").then(|| {
        (
            200,
            serde_json::from_str(&checked_json()).unwrap_or_default(),
        )
    })
}

/// Sends the native program the latest check's diagnostics (before a
/// swap's count, so a program that sees the swap sees them too).
fn tell(running: &mut crate::native_dev::Running) {
    if let Err(e) = running.tell_diagnostics(&checked_json()) {
        note(&format!("couldn't tell the program about the check: {e}"));
    }
}

/// Says what a swap changed. The program has been told by then (for
/// `Os.dev_swaps`), so a message's reader can count on it.
fn report_swap(swap: &rain_mir::hotswap::Swap) {
    if swap.changed.is_empty() {
        note("no code changed");
    } else {
        let n = swap.changed.len();
        let shown: Vec<&str> = swap.changed.iter().take(5).map(String::as_str).collect();
        let more = if n > 5 { ", ..." } else { "" };
        note(&format!(
            "swapped {n} function{} ({}{more})",
            if n == 1 { "" } else { "s" },
            shown.join(", ")
        ));
    }
}

/// Waits a moment for an editor to finish writing; what came meanwhile:
/// requests (to answer once the new code is in) and changed files.
fn settle(rx: &mpsc::Receiver<Event>) -> (Vec<crate::dev_api::Request>, Vec<PathBuf>) {
    settle_pause();
    let mut keep = Vec::new();
    let mut paths = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            Event::Api(r) => keep.push(r),
            Event::Changed(p) => paths.extend(p),
            Event::Ended(_) | Event::NewRain => {}
        }
    }
    (keep, paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A replaced `rain` binary counts once it holds still for a look; one
    /// that's missing (mid-rebuild) or unchanged doesn't.
    #[test]
    fn exe_replaced_waits_for_a_stable_new_binary() {
        let t = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let start = (t(1), 100, 7);
        let mut last = Some(start);
        assert!(!exe_replaced(start, Some(start), &mut last));
        // Gone while the linker writes it.
        assert!(!exe_replaced(start, None, &mut last));
        // Written, still changing.
        assert!(!exe_replaced(start, Some((t(2), 50, 8)), &mut last));
        assert!(!exe_replaced(start, Some((t(2), 120, 8)), &mut last));
        // The same twice: replaced.
        assert!(exe_replaced(start, Some((t(2), 120, 8)), &mut last));
        // Another inode alone is enough (same time and size).
        let mut last = Some((t(1), 100, 9));
        assert!(exe_replaced(start, Some((t(1), 100, 9)), &mut last));
    }
}
