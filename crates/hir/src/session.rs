//! A checked program kept between edits (`rain dev`, SPEC §16): after a
//! full check, the checker's state is kept without references to the
//! syntax, and an edit that changes only text inside bodies (methods'
//! bodies, test blocks, the entry file's statements) is checked by moving
//! the positions in the edited files and checking only the bodies that
//! changed. Everything else (declarations, types, other bodies) stays as
//! it was, so the work depends on the edit, not on the program's size.
//!
//! The caller decides that an edit qualifies (the text outside bodies is
//! unchanged, in order) and describes it as [`FileEdit`]s. If a body
//! whose return or block type is inferred now infers a different one, the
//! declarations did change after all: [`Recheck::declarations_changed`]
//! says to check everything again.

use crate::collect::{Checker, Scope};
use crate::program::*;
use crate::{Input, Timings};
use rain_diagnostics::{Diagnostic, FileId, Span};
use rain_syntax::ast;
use std::collections::BTreeSet;

/// A checked program and what checking more of it needs.
pub struct Session {
    state: crate::collect::State,
}

/// An edited file whose text changed only inside bodies.
pub struct FileEdit {
    /// The file.
    pub file: FileId,
    /// Each body region of the file, in order: its old and new byte ranges,
    /// and whether its text changed. Text outside these regions is the
    /// same before and after.
    pub regions: Vec<Region>,
}

/// A body region of an edited file ([`FileEdit`]).
#[derive(Clone, Copy, Debug)]
pub struct Region {
    /// Byte range in the old text.
    pub old: (u32, u32),
    /// Byte range in the new text.
    pub new: (u32, u32),
    /// Whether the text in it changed.
    pub changed: bool,
}

/// What [`Session::recheck`] found.
#[derive(Default)]
pub struct Recheck {
    /// Diagnostics from the bodies checked again.
    pub diagnostics: Vec<Diagnostic>,
    /// Functions whose bodies were checked again.
    pub rechecked: Vec<FuncId>,
    /// Functions in edited files whose bodies are unchanged but moved.
    pub moved: Vec<FuncId>,
    /// An inferred return or block type changed: the edit wasn't only
    /// inside bodies after all. The session must be built again.
    pub declarations_changed: bool,
}

impl FileEdit {
    /// Where an offset of the old text is in the new text.
    fn map(&self, x: u32) -> u32 {
        let mut last_end: Option<(u32, u32)> = None;
        for r in &self.regions {
            if x < r.old.0 {
                break;
            }
            if x < r.old.1 {
                let into = x - r.old.0;
                return r.new.0 + into.min(r.new.1 - r.new.0);
            }
            last_end = Some((r.old.1, r.new.1));
        }
        match last_end {
            Some((o, n)) => n + (x - o),
            None => x,
        }
    }

    /// Whether a changed region overlaps `old` (a range of the old text).
    fn changes(&self, s: Span) -> bool {
        self.regions.iter().any(|r| {
            r.changed && r.old.0 < s.end.max(s.start + 1) && s.start < r.old.1.max(r.old.0 + 1)
        })
    }
}

impl Session {
    /// Checks `input` completely and keeps the result. `cache` is told
    /// when signatures are resolved, but leaves nothing out.
    pub fn check(
        input: &Input,
        cache: Option<&mut dyn crate::BodyCache>,
    ) -> (Session, Vec<Diagnostic>, Timings) {
        let mut times = Vec::new();
        let mut t = std::time::Instant::now();
        let mut lap = |name: &'static str, times: &mut Timings| {
            times.push((name, t.elapsed()));
            t = std::time::Instant::now();
        };
        let mut ck = Checker::new(input);
        ck.collect();
        lap("collect", &mut times);
        ck.resolve_signatures();
        lap("signatures", &mut times);
        ck.record_def_spans();
        // A cache only watches here (`rain dev` takes the fingerprint, and
        // the ownership checker reuses results for unchanged bodies,
        // [`Program::unchanged`]): every body is checked.
        ck.leave_out = false;
        let mut cache = cache;
        if let Some(c) = cache.as_deref_mut() {
            c.start(&ck.prog, input.map);
        }
        ck.check_bodies(cache.as_deref());
        lap("bodies", &mut times);
        let (state, mut diags) = ck.suspend();
        diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
        (Session { state }, diags, times)
    }

    /// The checked program.
    pub fn program(&self) -> &Program {
        &self.state.prog
    }

    /// Forgets which bodies the cache said were unchanged
    /// ([`Program::unchanged`]), so nothing reuses its results.
    pub fn forget_unchanged(&mut self) {
        self.state.prog.unchanged.clear();
    }

    /// Takes `edits` (files whose text changed only inside bodies; `input`
    /// has their new text and syntax, and the same files in the same order
    /// as before): moves positions, and checks again the bodies that changed.
    pub fn recheck(&mut self, input: &Input, edits: &[FileEdit]) -> Recheck {
        let mut out = Recheck::default();
        let st = &mut self.state;
        let main = st.prog.main;
        let tests: BTreeSet<FuncId> = st.prog.tests.iter().map(|t| t.func).collect();
        // What each edit touches, in old positions.
        let mut recheck_fns: Vec<usize> = Vec::new();
        let mut recheck_main = false;
        let mut recheck_tests: Vec<(FuncId, String, Span)> = Vec::new();
        // The functions of each file.
        let mut in_file: std::collections::BTreeMap<FileId, Vec<usize>> = Default::default();
        for e in edits {
            in_file.insert(e.file, Vec::new());
        }
        for (i, p) in st.pending.iter().enumerate() {
            if let Some(v) = in_file.get_mut(&p.span.file) {
                v.push(i);
            }
        }
        for e in edits {
            for &i in &in_file[&e.file] {
                let p = &st.pending[i];
                if !p.derived && e.changes(p.span) {
                    recheck_fns.push(i);
                } else if e.map(p.span.start) != p.span.start {
                    out.moved.push(p.id);
                }
            }
            for t in &st.prog.tests {
                if t.span.file != e.file {
                    continue;
                }
                if e.changes(t.span) {
                    recheck_tests.push((t.func, t.name.clone(), t.span));
                } else if e.map(t.span.start) != t.span.start {
                    out.moved.push(t.func);
                }
            }
            // A changed region in no method or test: the entry file's
            // statements.
            for r in e.regions.iter().filter(|r| r.changed) {
                let s = Span::new(e.file, r.old.0 as usize, r.old.1 as usize);
                let in_fn = in_file[&e.file]
                    .iter()
                    .map(|&i| &st.pending[i])
                    .any(|p| p.span.start <= s.start && s.end <= p.span.end);
                let in_test = st.prog.tests.iter().any(|t| {
                    t.span.file == e.file && t.span.start <= s.start && s.end <= t.span.end
                });
                if !in_fn && !in_test {
                    recheck_main = true;
                }
            }
            if let Some(m) = main
                && !recheck_main
                && st
                    .prog
                    .def_spans
                    .get(m.0 as usize)
                    .copied()
                    .flatten()
                    .is_some_and(|s| s.file == e.file && e.map(s.start) != s.start)
            {
                out.moved.push(m);
            }
        }
        // Move every position in the edited files.
        for e in edits {
            let f = |x: u32| e.map(x);
            move_program(&mut st.prog, e.file, &f);
            for p in &mut st.pending {
                move_span(&mut p.span, e.file, &f);
                move_span(&mut p.name, e.file, &f);
            }
        }
        // Check again what changed.
        let state = std::mem::take(&mut self.state);
        let mut ck = Checker::resume(input, state);
        for &i in &recheck_fns {
            let id = ck.pending_fns[i].id;
            let before = (ck.prog.func(id).ret, ck.prog.func(id).block.clone());
            ck.reset_body(i);
            ck.check_fn(i);
            let after = (ck.prog.func(id).ret, ck.prog.func(id).block.clone());
            let inferred = ck.inferred_ret.contains(&id) || ck.infer_block.contains(&id);
            if inferred
                && (ck.prog.ty_name(before.0) != ck.prog.ty_name(after.0)
                    || block_names(&ck.prog, &before.1) != block_names(&ck.prog, &after.1))
            {
                out.declarations_changed = true;
            }
            out.rechecked.push(id);
        }
        if recheck_main && let Some(m) = main {
            let d = input.main_drop.unwrap_or(0);
            let scope = Scope {
                ns: ck.roots[d],
                drop: d,
                file: 0,
                owner: None,
            };
            let stmts: Vec<(&ast::Expr, Scope)> = input.drops[d].files[0]
                .ast
                .items
                .iter()
                .filter(|item| !item.is_declaration())
                .map(|item| (item, scope))
                .collect();
            ck.recheck_main(m, stmts);
            out.rechecked.push(ck.prog.main.unwrap_or(m));
        }
        for (old, name, span) in recheck_tests {
            if let Some(new) = ck.recheck_test(old, &name, span) {
                out.rechecked.push(new);
            }
        }
        let _ = tests;
        let (state, mut diags) = ck.suspend();
        diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
        out.diagnostics = diags;
        self.state = state;
        out
    }
}

/// A block's types by name, to compare across checks.
fn block_names(p: &Program, b: &Option<BlockSig>) -> Option<String> {
    b.as_ref()
        .map(|b| p.proc_name(&b.params, &b.muts, b.ret, None))
}

fn move_span(s: &mut Span, file: FileId, f: &dyn Fn(u32) -> u32) {
    if s.file == file {
        let (a, b) = (f(s.start), f(s.end));
        *s = Span::new(file, a as usize, b.max(a) as usize);
    }
}

fn move_expr(e: &mut Expr, file: FileId, f: &dyn Fn(u32) -> u32) {
    move_span(&mut e.span, file, f);
    if let ExprKind::Call { block: Some(b), .. } = &mut e.kind {
        move_span(&mut b.span, file, f);
    }
    e.for_each_child_mut(&mut |c| move_expr(c, file, f));
}

/// Moves every position in `file` that the program holds.
fn move_program(p: &mut Program, file: FileId, f: &dyn Fn(u32) -> u32) {
    for t in &mut p.types {
        if t.span.file != file {
            continue;
        }
        move_span(&mut t.span, file, f);
        for fl in &mut t.fields {
            move_span(&mut fl.span, file, f);
            if let Some(d) = &mut fl.default {
                move_expr(d, file, f);
            }
        }
    }
    for fd in &mut p.funcs {
        // Everything of a function is in its own file.
        if fd.file != file {
            continue;
        }
        move_span(&mut fd.span, file, f);
        for prm in &mut fd.params {
            if let Some(d) = &mut prm.default {
                move_expr(d, file, f);
            }
        }
        if let FuncBody::Code(b) = &mut fd.body {
            move_span(&mut b.exit, file, f);
            for l in &mut b.locals {
                move_span(&mut l.span, file, f);
            }
            move_expr(&mut b.expr, file, f);
        }
    }
    for c in &mut p.consts {
        if c.span.file != file {
            continue;
        }
        move_span(&mut c.span, file, f);
        if let Some(v) = &mut c.value {
            move_expr(v, file, f);
        }
    }
    for t in &mut p.tests {
        move_span(&mut t.span, file, f);
    }
    for g in &mut p.params {
        move_span(&mut g.span, file, f);
    }
    for s in p.def_spans.iter_mut().flatten() {
        move_span(s, file, f);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{InputDrop, InputFile};

    /// A session owns the syntax derives write, and frees it when it goes.
    /// It was leaked (`Box::leak`) at every check, and `rain dev` checks
    /// again at every full build: ~24 MB a build on a large web app.
    #[test]
    fn derived_syntax_goes_with_the_session() {
        let mut map = rain_diagnostics::SourceMap::new();
        let src = "@[Derive(Clone)]\nstruct Point\nend\n";
        let id = map.add("main.rn", src);
        let parsed = rain_syntax::parse(id, src);
        let input = Input {
            map: &map,
            drops: vec![InputDrop {
                name: "main".into(),
                namespace: "Main".into(),
                core: false,
                stripped: None,
                contracts_dev_only: false,
                files: vec![InputFile {
                    id,
                    ast: &parsed.file,
                    requires: vec![],
                    drop_requires: vec![],
                    templates: Vec::new(),
                    embeds: Vec::new(),
                }],
            }],
            main_drop: Some(0),
            embeds: Vec::new(),
        };
        let (session, _, _) = Session::check(&input, None);
        let derived = session
            .state
            .derived_defs
            .values()
            .next()
            .expect("the derive wrote a method");
        let syntax = std::rc::Rc::downgrade(derived);
        drop(session);
        assert!(
            syntax.upgrade().is_none(),
            "the derived method's syntax outlived its session"
        );
    }
}
