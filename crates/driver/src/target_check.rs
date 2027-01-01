//! `rain build --target T`: what the program can reach that the target
//! can't run, as E0910 errors: on WASM (SPEC §13) what one thread under WASI
//! hasn't got, and on Windows what isn't built
//! yet. The standard drops that bind a C library (`tls` over OpenSSL, `compress`,
//! `zstd`, `crypto`) are reported once, where a program calls into one of
//! their functions that reaches C; their functions written only in Rain
//! (`crypto`'s bcrypt) run on every target.

use rain_diagnostics::codes::E0910;
use rain_diagnostics::{Diagnostic, Span};
use rain_mir::{Callee, FnId, Program, Rvalue, Statement};
use std::collections::BTreeSet;

/// Standard drops over a C library, and what E0910 calls them.
const C_DROPS: &[(&str, &str)] = &[
    ("tls", "TLS (`require \"tls\"`, OpenSSL)"),
    ("compress", "compression (`require \"compress\"`, zlib)"),
    ("zstd", "Zstandard (`require \"zstd\"`, libzstd)"),
    (
        "crypto",
        "encryption (`require \"crypto\"`'s AES-GCM and PBKDF2, OpenSSL)",
    ),
];

/// A target whose programs are checked.
#[derive(Clone, Copy, PartialEq)]
pub enum Platform {
    /// `wasm32-wasi`.
    Wasm,
    /// `*-pc-windows-gnu`.
    Windows,
}

/// Whether the drop named `name` is a standard one over a C library, which
/// no checked program calls into: a Windows link leaves its library out.
pub fn is_c_drop(name: &str) -> bool {
    C_DROPS.iter().any(|(n, _)| *n == name)
}

/// Whether an [`rain_mir::ExternFn`] is in Rain's own runtime, which every
/// target has: `base64`'s loops.
fn in_runtime(p: &Program, id: u32) -> bool {
    p.externs
        .get(id as usize)
        .is_some_and(|e| e.c_name.starts_with("rain_base64_"))
}

/// Which functions call C, directly or through the functions they call.
fn reaching_c(p: &Program) -> Vec<bool> {
    let mut reach = vec![false; p.funcs.len()];
    loop {
        let mut changed = false;
        for (i, f) in p.funcs.iter().enumerate() {
            if reach[i] {
                continue;
            }
            let calls_c = f.blocks.iter().any(|b| {
                b.stmts.iter().any(|(st, _)| match st {
                    Statement::Assign(_, Rvalue::Call(Callee::Extern(e), _)) => !in_runtime(p, *e),
                    Statement::Assign(_, Rvalue::Call(Callee::Fn(g), _))
                    | Statement::Assign(_, Rvalue::Spawn(_, g, _, _))
                    | Statement::Assign(_, Rvalue::ParMap(g, ..)) => {
                        reach.get(g.0 as usize).copied().unwrap_or(false)
                    }
                    _ => false,
                })
            });
            if calls_c {
                reach[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    reach
}

/// Every use of what `platform` hasn't got (fibers, scopes, channels'
/// waiting, sockets; C functions on WASM) in code reachable from `main`, an export or a constant.
pub fn unsupported(p: &Program, platform: Platform) -> Vec<Diagnostic> {
    let mut seen: BTreeSet<u32> = BTreeSet::new();
    let mut queue: Vec<FnId> = Vec::new();
    queue.extend(p.main);
    queue.extend(p.exports.iter().map(|e| e.0));
    queue.extend(p.globals.iter().map(|g| g.1));
    // Calls through interfaces and procs: everything they might run. (A
    // finalizer runs only for a value reachable code made, and making a
    // socket is reported where it's made.)
    queue.extend(p.vtables.iter().flat_map(|v| v.methods.iter().copied()));
    let mut out: Vec<(Span, String)> = Vec::new();
    // A call into a standard drop over a C library, to a function that
    // reaches C, is reported there, by the library's name, rather than at
    // each C call inside it.
    let reach = reaching_c(p);
    let c_drop = |g: FnId| -> Option<&'static str> {
        if !reach.get(g.0 as usize).copied().unwrap_or(false) {
            return None;
        }
        let d = p.drops.get(p.funcs.get(g.0 as usize)?.drop)?;
        if d.core {
            return None;
        }
        C_DROPS
            .iter()
            .find(|(n, _)| *n == d.name)
            .map(|(_, what)| *what)
    };
    while let Some(f) = queue.pop() {
        if !seen.insert(f.0) {
            continue;
        }
        let Some(func) = p.funcs.get(f.0 as usize) else {
            continue;
        };
        let inside = c_drop(f);
        for b in &func.blocks {
            for (st, span) in &b.stmts {
                match st {
                    Statement::ScopeEnter(..) => out.push((*span, "`scope`".into())),
                    Statement::Detach(..) => out.push((*span, "`spawn_detached`".into())),
                    Statement::Assign(_, rv) => match rv {
                        Rvalue::Spawn(..) => out.push((*span, "spawning a fiber".into())),
                        Rvalue::Wait(..) => out.push((*span, "waiting for a fiber".into())),
                        Rvalue::ParMap(g, ..) => queue.push(*g),
                        Rvalue::Call(c, _) => match c {
                            Callee::Fn(g) if inside.is_none() && c_drop(*g).is_some() => {
                                out.push((*span, c_drop(*g).unwrap_or("C").to_string()))
                            }
                            Callee::Fn(g) => queue.push(*g),
                            // A child's pipes wait this way too; running the
                            // child is reported already.
                            Callee::Net("wait_readable" | "wait_writable" | "wait_until") => {}
                            Callee::Net(_) => out.push((*span, "sockets".into())),
                            Callee::Os("hostname") if platform == Platform::Wasm => {
                                out.push((*span, "the host name".into()))
                            }
                            Callee::Os("signal_watch") => {
                                out.push((*span, "catching signals".into()))
                            }
                            // On Windows, C's own library is there; the
                            // standard drops' libraries aren't.
                            Callee::Extern(e) if in_runtime(p, *e) => {}
                            Callee::Extern(_) if platform == Platform::Wasm || inside.is_some() => {
                                out.push((*span, "calling C".into()))
                            }
                            Callee::Os(op)
                                if rain_mir::os_op(op)
                                    .is_some_and(|o| o.cap == rain_mir::OsCap::Exec) =>
                            {
                                out.push((*span, "running another program".into()))
                            }
                            Callee::Sched(op)
                                if !matches!(*op, "sleep" | "current" | "cancelled?") =>
                            {
                                out.push((
                                    *span,
                                    "waiting on another fiber (a channel, a lock)".into(),
                                ))
                            }
                            _ => {}
                        },
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
    }
    out.sort_by_key(|(s, _)| (s.file.0, s.start));
    out.dedup_by_key(|(s, _)| (s.file.0, s.start));
    out.into_iter()
        .map(|(span, what)| {
            let (on, help) = match platform {
                Platform::Wasm => (
                    "WASM",
                    "the wasm32-wasi target runs one thread: no fibers, channels, sockets, TLS or C calls (SPEC §13)",
                ),
                Platform::Windows => (
                    "Windows yet",
                    "Windows support is being built in phases: no fibers, channels, sockets, other programs or TLS yet",
                ),
            };
            Diagnostic::new(&E0910, format!("{what} isn't available on {on}"))
                .at(span)
                .help(help)
        })
        .collect()
}
