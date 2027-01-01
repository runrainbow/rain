//! Capabilities (SPEC §12): which each drop's code uses, inferred from the
//! checked program, against what its `rain.yml` grants.
//!
//! A call to a `Net` operation uses `net`; a call to a C function, a raw
//! pointer operation and an `@[Link]` annotation use `ffi`, except in the
//! standard drops that bind a C library (`STD_C_DROPS`): `tls`'s OpenSSL
//! calls use `net`, and those that only compute (`compress` over zlib,
//! `zstd`, `crypto`'s OpenSSL ciphers, `base64`'s loops in Rain's own runtime)
//! use nothing, since the `Io` they read and write answers for itself. The standard library is part of the platform: what its code uses
//! counts as used by the code that calls it, so `server.listen(8080)` in a
//! program uses `net`. Code of another (non-standard) drop answers for
//! itself, through the grant its user gives it. Calls through interface
//! values and procs aren't followed: the code they run is checked where
//! it's written.
//!
//! The rules, for a drop with a `rain.yml` (a single file run on its own has
//! every capability):
//!
//! - its code uses only the capabilities its `rain.yml` lists;
//! - each dependency is granted at least what its own `rain.yml` lists;
//! - it grants a dependency only capabilities it has itself.

use crate::drop::Project;
use crate::manifest::Capability;
use rain_diagnostics::codes::{E0901, E0912};
use rain_diagnostics::{Diagnostic, Span};
use rain_mir::{Callee, Program, Rvalue, Statement};
use std::collections::{BTreeMap, BTreeSet};

/// Standard drops that bind a C library, and what their C calls count as
/// for the code calling them instead of `ffi`: `net` for TLS, nothing for
/// compression, cryptography (`crypto`'s AES-GCM and PBKDF2) and `base64`
/// (over Rain's own runtime), which only compute.
pub const STD_C_DROPS: &[(&str, Option<Capability>)] = &[
    ("tls", Some(Capability::Net)),
    ("compress", None),
    ("zstd", None),
    ("crypto", None),
    ("base64", None),
];

/// Where a drop uses a capability first: the call, and what it calls.
#[derive(Clone)]
pub struct Use {
    /// The call in the drop's own code.
    pub span: Span,
    /// What it calls (`Net.listen`, `Server#listen`, `C function cbrt`).
    pub callee: String,
}

/// What `rain check`'s cache remembers about a function it left out
/// (an [`rain_mir::Function::skipped`] stub): the capabilities it uses,
/// counting the standard library code it calls, and where its own code
/// first uses each.
#[derive(Clone, Default)]
pub struct Summary {
    /// Every capability it uses.
    pub caps: BTreeSet<Capability>,
    /// Its first use of each, with the location in today's source.
    pub uses: BTreeMap<Capability, Use>,
}

/// Capabilities per MIR function: each function's set (its own calls and
/// the standard library code it calls), and where its own code first uses
/// each. Skipped functions take theirs from `cached`.
pub struct PerFunction {
    /// By MIR function index.
    pub caps: Vec<BTreeSet<Capability>>,
    /// By MIR function index; empty for standard library code.
    pub uses: Vec<BTreeMap<Capability, Use>>,
}

/// [`PerFunction`] for a lowered program.
pub fn per_function(
    project: &Project,
    mir: &Program,
    cached: &BTreeMap<usize, Summary>,
) -> PerFunction {
    // MIR drop index to project drop index (the core library is neither).
    let drop_of: Vec<Option<usize>> = mir
        .drops
        .iter()
        .map(|d| {
            (!d.core)
                .then(|| project.drops.iter().position(|p| p.name == d.name))
                .flatten()
        })
        .collect();
    let trusted = |mir_drop: usize| match drop_of.get(mir_drop).copied().flatten() {
        None => true,
        Some(i) => project.drops[i].std,
    };
    // The standard drops binding a C library: their C calls count as
    // what `STD_C_DROPS` says (TLS makes and uses network connections; the
    // files it loads are read in Rain, as `fs.read`).
    let c_calls_use = |mir_drop: usize| -> Option<Option<Capability>> {
        let i = drop_of.get(mir_drop).copied().flatten()?;
        let d = &project.drops[i];
        if !d.std {
            return None;
        }
        STD_C_DROPS
            .iter()
            .find(|(n, _)| *n == d.name)
            .map(|(_, c)| *c)
    };
    // Each function's capabilities: its own calls, and those of the
    // standard library functions it calls, to a fixed point.
    let mut caps: Vec<BTreeSet<Capability>> = (0..mir.funcs.len())
        .map(|i| cached.get(&i).map(|c| c.caps.clone()).unwrap_or_default())
        .collect();
    loop {
        let mut changed = false;
        for (i, f) in mir.funcs.iter().enumerate() {
            if (f.check_only && !f.skipped) || cached.contains_key(&i) {
                continue;
            }
            let mut c = caps[i].clone();
            for b in &f.blocks {
                for (s, _) in &b.stmts {
                    for (cap, callee) in calls(s) {
                        match (cap, callee) {
                            (Some(cap), _) => {
                                c.insert(cap);
                            }
                            (None, Some(g)) if trusted(mir.funcs[g].drop) => {
                                c.extend(caps[g].iter().copied());
                            }
                            _ => {}
                        }
                    }
                }
            }
            if c.contains(&Capability::Ffi)
                && let Some(instead) = c_calls_use(f.drop)
            {
                c.remove(&Capability::Ffi);
                c.extend(instead);
            }
            if c != caps[i] {
                caps[i] = c;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut uses: Vec<BTreeMap<Capability, Use>> = vec![BTreeMap::new(); mir.funcs.len()];
    for (fi, f) in mir.funcs.iter().enumerate() {
        let Some(d) = drop_of.get(f.drop).copied().flatten() else {
            continue;
        };
        if project.drops[d].std {
            continue;
        }
        if let Some(c) = cached.get(&fi) {
            uses[fi] = c.uses.clone();
            continue;
        }
        if f.check_only {
            continue;
        }
        for b in &f.blocks {
            for (s, span) in &b.stmts {
                for (cap, callee) in calls(s) {
                    let (found, name): (Vec<Capability>, String) = match (cap, callee) {
                        (Some(cap), _) => (vec![cap], direct_name(s, mir)),
                        (None, Some(g)) if trusted(mir.funcs[g].drop) => {
                            (caps[g].iter().copied().collect(), mir.funcs[g].name.clone())
                        }
                        _ => continue,
                    };
                    for cap in found {
                        first_use(&mut uses[fi], cap, *span, &name);
                    }
                }
            }
        }
    }
    PerFunction { caps, uses }
}

/// Contract clauses that use a capability (E0912, SPEC §3, "Contracts"):
/// a call inside a clause (a span within a [`Statement::Contract`]'s, or
/// a [`Statement::Hold`] marking a clause that's only tested) that uses
/// one itself, or reaches code that does through any calls.
pub fn contract_uses(project: &Project, mir: &Program, per_fn: &PerFunction) -> Vec<Diagnostic> {
    // Every capability each function reaches, through any code.
    let mut all = per_fn.caps.clone();
    loop {
        let mut changed = false;
        for (i, f) in mir.funcs.iter().enumerate() {
            let mut c = all[i].clone();
            for b in &f.blocks {
                for (s, _) in &b.stmts {
                    for (cap, callee) in calls(s) {
                        if let Some(cap) = cap {
                            c.insert(cap);
                        }
                        if let Some(g) = callee {
                            c.extend(all[g].iter().copied());
                        }
                    }
                }
            }
            if c != all[i] {
                all[i] = c;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mine = |mir_drop: usize| {
        mir.drops
            .get(mir_drop)
            .is_some_and(|d| !d.core && project.drops.iter().any(|p| p.name == d.name && !p.std))
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for f in &mir.funcs {
        if !mine(f.drop) {
            continue;
        }
        let clauses: Vec<Span> = f
            .blocks
            .iter()
            .flat_map(|b| &b.stmts)
            .filter(|(s, _)| match s {
                Statement::Contract(..) => true,
                Statement::Hold(h) => h.as_slice() == [rain_mir::lower::contract_mark()],
                _ => false,
            })
            .map(|(_, sp)| *sp)
            .collect();
        if clauses.is_empty() {
            continue;
        }
        let inside = |sp: &Span| {
            clauses
                .iter()
                .any(|c| c.file == sp.file && c.start <= sp.start && sp.end <= c.end)
        };
        for b in &f.blocks {
            for (s, sp) in &b.stmts {
                if !inside(sp) {
                    continue;
                }
                for (cap, callee) in calls(s) {
                    let found = cap.or_else(|| callee.and_then(|g| all[g].iter().next().copied()));
                    let Some(cap) = found else { continue };
                    if !seen.insert((sp.file, sp.start, sp.end)) {
                        continue;
                    }
                    let what = match callee {
                        Some(g) => format!("`{}` uses `{}`", mir.funcs[g].name, cap.name()),
                        None => format!("this uses `{}`", cap.name()),
                    };
                    out.push(
                        Diagnostic::new(&E0912, "a contract clause can't use a capability")
                            .at(*sp)
                            .label(what)
                            .help("a contract only tests values: check what depends on files, the network, the environment or C in the method's body, and return an error (SPEC §3, \"Contracts\")"),
                    );
                }
            }
        }
    }
    out
}

/// Records `span` as the use of `cap` if it's the first in the source.
fn first_use(out: &mut BTreeMap<Capability, Use>, cap: Capability, span: Span, callee: &str) {
    let entry = out.entry(cap).or_insert_with(|| Use {
        span,
        callee: callee.to_string(),
    });
    if (span.file, span.start) < (entry.span.file, entry.span.start) {
        *entry = Use {
            span,
            callee: callee.to_string(),
        };
    }
}

/// For each project drop (by index), the capabilities its code uses, with
/// the first place each is used.
pub fn infer(project: &Project, mir: &Program) -> Vec<BTreeMap<Capability, Use>> {
    by_drop(
        project,
        mir,
        &per_function(project, mir, &BTreeMap::new()),
        &[],
    )
}

/// [`infer`] from per-function results, plus uses remembered for code that
/// wasn't lowered (`(drop name, use, capability)`).
pub fn by_drop(
    project: &Project,
    mir: &Program,
    pf: &PerFunction,
    extra: &[(String, Use, Capability)],
) -> Vec<BTreeMap<Capability, Use>> {
    let mut out: Vec<BTreeMap<Capability, Use>> =
        (0..project.drops.len()).map(|_| BTreeMap::new()).collect();
    for (drop, u, cap) in extra {
        if let Some(d) = project.drops.iter().position(|p| &p.name == drop && !p.std) {
            first_use(&mut out[d], *cap, u.span, &u.callee);
        }
    }
    // Linking a C library uses `ffi` whether or not it's called: the
    // library's code runs when it's loaded.
    for (md, span, lib) in &mir.link_uses {
        let Some(d) = mir
            .drops
            .get(*md)
            .filter(|x| !x.core)
            .and_then(|x| project.drops.iter().position(|p| p.name == x.name))
        else {
            continue;
        };
        if !project.drops[d].std {
            first_use(
                &mut out[d],
                Capability::Ffi,
                *span,
                &format!("@[Link(\"{lib}\")]"),
            );
        }
    }
    for (fi, f) in mir.funcs.iter().enumerate() {
        let Some(d) = mir
            .drops
            .get(f.drop)
            .filter(|md| !md.core)
            .and_then(|md| project.drops.iter().position(|p| p.name == md.name))
        else {
            continue;
        };
        for (cap, u) in &pf.uses[fi] {
            first_use(&mut out[d], *cap, u.span, &u.callee);
        }
    }
    out
}

/// What a statement calls: a capability it uses directly, or a function.
fn calls(s: &Statement) -> Vec<(Option<Capability>, Option<usize>)> {
    let Statement::Assign(_, rv) = s else {
        return Vec::new();
    };
    match rv {
        // Waiting for a descriptor reads and changes nothing, and a
        // descriptor comes only from a call that needs its own capability
        // (`net` for a socket, `exec` for a child's pipe).
        Rvalue::Call(Callee::Net("wait_readable" | "wait_writable" | "wait_until"), _) => {
            Vec::new()
        }
        Rvalue::Call(Callee::Net(_), _) => vec![(Some(Capability::Net), None)],
        Rvalue::Call(Callee::Os(op), _) => {
            let cap = match rain_mir::os_op(op).map(|o| o.cap) {
                Some(rain_mir::OsCap::FsRead) => Some(Capability::FsRead),
                Some(rain_mir::OsCap::FsWrite) => Some(Capability::FsWrite),
                Some(rain_mir::OsCap::Env) => Some(Capability::Env),
                Some(rain_mir::OsCap::Exec) => Some(Capability::Exec),
                _ => None,
            };
            vec![(cap, None)]
        }
        // C calls, and raw pointers (`unsafe` code, SPEC §12).
        Rvalue::Call(Callee::Extern(_) | Callee::Ptr(_), _) => {
            vec![(Some(Capability::Ffi), None)]
        }
        Rvalue::Call(Callee::Fn(g), _) | Rvalue::Spawn(_, g, _, _) => {
            vec![(None, Some(g.0 as usize))]
        }
        _ => Vec::new(),
    }
}

/// The name of what a statement that uses a capability itself calls.
fn direct_name(s: &Statement, mir: &Program) -> String {
    match s {
        Statement::Assign(_, Rvalue::Call(Callee::Net(op), _)) => format!("Net.{op}"),
        Statement::Assign(_, Rvalue::Call(Callee::Os(op), _)) => format!("Os.{op}"),
        Statement::Assign(_, Rvalue::Call(Callee::Extern(e), _)) => {
            format!("C function {}", mir.externs[*e as usize].c_name)
        }
        Statement::Assign(_, Rvalue::Call(Callee::Ptr(op), _)) if *op == "from_c" => {
            "String.from_c".into()
        }
        Statement::Assign(_, Rvalue::Call(Callee::Ptr(op), _)) => format!("Pointer#{op}"),
        _ => "this call".into(),
    }
}

/// The capability errors (E0901) for a project.
pub fn check(project: &Project, mir: &Program) -> Vec<Diagnostic> {
    check_with(project, &infer(project, mir))
}

/// [`check`] with the uses already inferred.
pub fn check_with(project: &Project, used: &[BTreeMap<Capability, Use>]) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (i, d) in project.drops.iter().enumerate() {
        let Some(m) = &d.manifest else { continue };
        for (cap, u) in &used[i] {
            if m.capabilities.contains(cap) {
                continue;
            }
            let c = cap.name();
            let label = match u.callee.strip_prefix("C function ") {
                Some(name) => format!("the C function `{name}` uses `{c}`"),
                None => format!("`{}` uses `{c}`", u.callee),
            };
            out.push(
                Diagnostic::new(
                    &E0901,
                    format!("`{}` uses `{c}`, which its rain.yml doesn't list", d.name),
                )
                .at(u.span)
                .label(label)
                .help(format!(
                    "add `{c}` to `capabilities` in {}'s rain.yml (SPEC §12)",
                    d.name
                )),
            );
        }
        for dep in &m.dependencies {
            let Some(target) = project.drops.iter().find(|x| x.name == dep.name) else {
                continue;
            };
            if let Some(tm) = &target.manifest {
                for cap in &tm.capabilities {
                    if !dep.capabilities.contains(cap) {
                        let c = cap.name();
                        out.push(
                            Diagnostic::new(
                                &E0901,
                                format!("`{}` needs `{c}`, which isn't granted to it here", dep.name),
                            )
                            .at(dep.name_span)
                            .help(format!(
                                "grant it with `capabilities: [{c}]` under `{}`, if it should have it",
                                dep.name
                            )),
                        );
                    }
                }
            }
            for cap in &dep.capabilities {
                if !m.capabilities.contains(cap) {
                    let c = cap.name();
                    out.push(
                        Diagnostic::new(
                            &E0901,
                            format!(
                                "`{}` can't grant `{c}` to `{}`: it doesn't have `{c}` itself",
                                d.name, dep.name
                            ),
                        )
                        .at(dep.name_span)
                        .help(format!(
                            "add `{c}` to {}'s own `capabilities`, or don't grant it",
                            d.name
                        )),
                    );
                }
            }
        }
    }
    out
}
