//! The clone lint: which functions it looks
//! in, and the source text its fix deletes. The analysis is
//! [`rain_mir::clones`].

use crate::drop;
use rain_diagnostics::{Diagnostic, Span};
use std::collections::{BTreeMap, BTreeSet};

/// Whether the lint covers the project's drop `d`: the one being checked
/// or its tests, unless its `rain.yml` says `unneeded_clones: false`. A
/// dependency isn't covered, so a record saved while checking one says
/// nothing about its clones (docs/check-cache.md).
pub(crate) fn covers(project: &drop::Project, d: usize) -> bool {
    project.drops.get(d).is_some_and(|p| {
        (d == 0 || p.tests) && !p.std && p.manifest.as_ref().is_none_or(|m| m.unneeded_clones)
    })
}

/// L0010 for the functions the ownership check just checked (`ran`) and
/// found clean (nothing in `checked`, nothing from lowering), in the drop
/// being checked and its tests: each warning with the index of a MIR
/// function lowered from the function it's in, as `checked` has them, so
/// `rain check`'s cache keeps no record of it and checks it again next
/// time (docs/check-cache.md).
pub(crate) fn unneeded(
    project: &drop::Project,
    program: &rain_hir::Program,
    mir: &rain_mir::Program,
    checked: &[(usize, Diagnostic)],
    ran: &dyn Fn(usize, &rain_mir::Function) -> bool,
) -> Vec<(usize, Diagnostic)> {
    let linted = |d: usize| {
        covers(project, d)
            && mir
                .drops
                .get(d)
                .is_some_and(|m| m.name == project.drops[d].name && !m.core)
    };
    let mut bad: BTreeSet<rain_hir::FuncId> = BTreeSet::new();
    for i in mir
        .diag_fns
        .iter()
        .map(|f| f.0 as usize)
        .chain(checked.iter().map(|(i, _)| *i))
    {
        if let Some(o) = mir.origins.get(i).copied().flatten() {
            bad.insert(o);
        }
    }
    // Each function to look in, with the first MIR function lowered from it.
    let mut funcs: BTreeMap<rain_hir::FuncId, usize> = BTreeMap::new();
    for (i, f) in mir.funcs.iter().enumerate() {
        let Some(o) = mir.origins.get(i).copied().flatten() else {
            continue;
        };
        if f.instance
            || f.skipped
            || !ran(i, f)
            || bad.contains(&o)
            || !linted(program.func(o).drop)
            || program
                .def_spans
                .get(o.0 as usize)
                .is_none_or(|s| s.is_none())
        {
            continue;
        }
        funcs.entry(o).or_insert(i);
    }
    if funcs.is_empty() {
        return Vec::new();
    }
    let trusted = |d: usize| {
        mir.drops.get(d).is_some_and(|m| m.core) || project.drops.get(d).is_some_and(|p| p.std)
    };
    let edit = |recv: Span, call: Span| clone_text(&project.map, recv, call);
    let list: Vec<rain_hir::FuncId> = funcs.keys().copied().collect();
    rain_mir::clones::find(
        program,
        &list,
        &rain_mir::clones::Options {
            trusted: &trusted,
            edit: &edit,
            jobs: crate::native::jobs_count(),
        },
    )
    .into_iter()
    .map(|u| (funcs[&u.func], u.diagnostic()))
    .collect()
}

/// The span of `.clone` in `recv.clone` (also `(a + b).clone` and
/// `x.clone()`), when the source between the receiver and the call's end
/// reads only that, on one line.
fn clone_text(map: &rain_diagnostics::SourceMap, recv: Span, call: Span) -> Option<Span> {
    if recv.file != call.file || recv.end > call.end || recv.start < call.start {
        return None;
    }
    let text = &map.file(call.file).text;
    let gap = text.get(recv.end as usize..call.end as usize)?;
    let dot = gap.rfind('.')?;
    let (before, after) = gap.split_at(dot);
    if !before.chars().all(|c| c == ')' || c == ' ') || !matches!(after, ".clone" | ".clone()") {
        return None;
    }
    // A space before the dot goes too: `(x) .clone` reads `(x)`.
    let trailing = before.len() - before.trim_end_matches(' ').len();
    let start = recv.end as usize + dot - trailing;
    Some(Span::new(call.file, start, call.end as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span_of(src: &str, recv: &str, call: &str) -> Option<String> {
        let mut map = rain_diagnostics::SourceMap::new();
        let f = map.add("t.rn", src);
        let c = src.find(call).unwrap();
        let r = c + call.find(recv).unwrap();
        let s = clone_text(
            &map,
            Span::new(f, r, r + recv.len()),
            Span::new(f, c, c + call.len()),
        )?;
        Some(src[s.start as usize..s.end as usize].to_string())
    }

    #[test]
    fn clone_text_is_the_dot_clone() {
        assert_eq!(
            span_of("x = a.clone", "a", "a.clone").as_deref(),
            Some(".clone")
        );
        assert_eq!(
            span_of("x = a.clone()", "a", "a.clone()").as_deref(),
            Some(".clone()")
        );
        assert_eq!(
            span_of("x = (a + b).clone", "a + b", "(a + b).clone").as_deref(),
            Some(".clone")
        );
        assert_eq!(span_of("x = a\n  .clone", "a", "a\n  .clone"), None);
        assert_eq!(span_of("x = a.dup", "a", "a.dup"), None);
        assert_eq!(span_of("x = a.clone_all", "a", "a.clone_all"), None);
    }
}
