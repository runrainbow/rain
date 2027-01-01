//! A readable dump of MIR, for debugging and tests.

use crate::*;
use std::fmt::Write;

fn place(p: &Place) -> String {
    let mut s = format!("_{}", p.local.0);
    let mut idx = p.indices.iter();
    for f in &p.fields {
        if *f == INDEX {
            let _ = write!(s, "[_{}]", idx.next().map_or(0, |l| l.0));
        } else {
            let _ = write!(s, ".{f}");
        }
    }
    s
}

fn operand(o: &Operand) -> String {
    match o {
        Operand::Copy(p) => place(p),
        Operand::Move(p, _) => format!("move {}", place(p)),
        Operand::Ref(p) => format!("&{}", place(p)),
        Operand::RefMut(p) => format!("&mut {}", place(p)),
        Operand::Const(c) => match c {
            Const::Int(v, p) => format!("{v}_{}", p.name()),
            Const::Float(v, _) => format!("{v:?}"),
            Const::Bool(b) => b.to_string(),
            Const::Char(c) => format!("{c:?}"),
            Const::Nil => "nil".into(),
            Const::DevBuild => "dev_build".into(),
            Const::Str(s) => format!("{s:?}"),
        },
    }
}

fn ops(o: &[Operand]) -> String {
    o.iter().map(operand).collect::<Vec<_>>().join(", ")
}

/// Prints one function.
pub fn print_fn(p: &Program, f: &Function) -> String {
    let mut s = format!("fn {}({} params)\n", f.name, f.params);
    for (i, l) in f.locals.iter().enumerate() {
        let ty = p.ty_name(&l.ty);
        let _ = writeln!(
            s,
            "  let _{i}: {ty}{}",
            l.name
                .as_ref()
                .map_or(String::new(), |n| format!(" // {n}"))
        );
    }
    for (i, b) in f.blocks.iter().enumerate() {
        let _ = writeln!(s, "  bb{i}:");
        for (st, _) in &b.stmts {
            let line = match st {
                Statement::Assign(pl, rv) => {
                    let r = match rv {
                        Rvalue::Use(o) => operand(o),
                        Rvalue::Struct(i, o) => {
                            format!("{} {{ {} }}", p.structs[*i as usize].name, ops(o))
                        }
                        Rvalue::Concat(o) => format!("concat({})", ops(o)),
                        Rvalue::Not(o) => format!("!{}", operand(o)),
                        Rvalue::Call(Callee::Fn(id), o) => {
                            format!("call {}({})", p.funcs[id.0 as usize].name, ops(o))
                        }
                        Rvalue::Call(Callee::Intrinsic(t, n), o) => {
                            format!("intrinsic {}#{n}({})", t.name(), ops(o))
                        }
                        Rvalue::Call(Callee::Check, o) => format!("check-call({})", ops(o)),
                        Rvalue::Call(Callee::Array(n), o) => format!("array {n}({})", ops(o)),
                        Rvalue::Call(Callee::StaticArray(n), o) => {
                            format!("static_array {n}({})", ops(o))
                        }
                        Rvalue::StaticArray(o) => format!("StaticArray[{}]", ops(o)),
                        Rvalue::Call(Callee::Extern(e), o) => {
                            format!("extern {}({})", p.externs[*e as usize].c_name, ops(o))
                        }
                        Rvalue::Call(Callee::DynCatch(d, _), o) => {
                            let dd = &p.dyns[*d as usize];
                            format!("dyn {}#call_catching({})", dd.name, ops(o))
                        }
                        Rvalue::Call(Callee::Dyn(d, slot), o) => {
                            let dd = &p.dyns[*d as usize];
                            format!(
                                "dyn {}#{}({})",
                                dd.name,
                                dd.slots[*slot as usize].name,
                                ops(o)
                            )
                        }
                        Rvalue::Dyn(v, o) => {
                            let vt = &p.vtables[*v as usize];
                            format!(
                                "dyn {} as {}({})",
                                p.ty_name(&vt.ty),
                                p.dyns[vt.dyn_ as usize].name,
                                operand(o)
                            )
                        }
                        Rvalue::Global(g) => format!("global {}", p.globals[*g as usize].0),
                        Rvalue::Variant(t, i, o) => {
                            format!("{} #{i}({})", p.ty_name(t), operand(o))
                        }
                        Rvalue::IsMember(o, ms) => format!("is_member({}, {ms:?})", operand(o)),
                        Rvalue::Inner(o) => format!("inner({})", operand(o)),
                        Rvalue::Guard(o, m) => {
                            format!(
                                "{}({})",
                                if *m { "borrow_mut" } else { "borrow" },
                                operand(o)
                            )
                        }
                        Rvalue::Call(Callee::Shared(op), o) => format!("shared {op}({})", ops(o)),
                        Rvalue::Call(Callee::Atomic(op), o) => format!("atomic {op}({})", ops(o)),
                        Rvalue::Call(Callee::ArenaNew, _) => "arena_new".into(),
                        Rvalue::Call(Callee::Replace, o) => format!("replace({})", ops(o)),
                        Rvalue::Call(Callee::Sched(op), o) => format!("sched {op}({})", ops(o)),
                        Rvalue::Call(Callee::Net(op), o) => format!("net {op}({})", ops(o)),
                        Rvalue::Call(Callee::Os(op), o) => format!("os {op}({})", ops(o)),
                        Rvalue::Call(Callee::Lock(op), o) => format!("lock {op}({})", ops(o)),
                        Rvalue::Call(Callee::Ptr(op), o) => format!("ptr {op}({})", ops(o)),
                        Rvalue::Spawn(s, f, o, site) => {
                            format!("spawn {} fn{} ({}) site {site}", operand(s), f.0, ops(o))
                        }
                        Rvalue::Wait(o) => format!("wait {}", operand(o)),
                        Rvalue::ParMap(f, o, a) => {
                            format!("par_map fn{} ({}) over {}", f.0, ops(o), operand(a))
                        }
                        Rvalue::Array(_, o) => format!("[{}]", ops(o)),
                        Rvalue::Index(a, i, n, f) => {
                            format!(
                                "{}[{}]{}{}",
                                operand(a),
                                operand(i),
                                f.map_or(String::new(), |f| format!(".{f}")),
                                if *n { "?" } else { "" }
                            )
                        }
                    };
                    format!("{} = {r}", place(pl))
                }
                Statement::Puts(o) => format!("puts {}", operand(o)),
                Statement::Assert(o) => format!("assert {}", operand(o)),
                Statement::Panic(o) => format!("panic {}", operand(o)),
                Statement::Contract(c, m) => format!("contract {} {}", operand(c), operand(m)),
                Statement::Drop(pl, _, _) => format!("drop {}", place(pl)),
                Statement::CheckIndex(a, i) => {
                    format!("check_index {}[{}]", operand(a), operand(i))
                }
                Statement::CheckKey(i) => format!("check_key {}", operand(i)),
                Statement::ArenaEnter(a) => match a {
                    Some(a) => format!("arena_enter {}", operand(a)),
                    None => "arena_enter".into(),
                },
                Statement::ArenaLeave => "arena_leave".into(),
                Statement::AllocAt(d) => format!("alloc_at {d}"),
                Statement::ScopeEnter(pl, t, par) => {
                    let par = if *par { " parallel" } else { "" };
                    match t {
                        Some(t) => {
                            format!("{} = scope_enter{par} timeout {}", place(pl), operand(t))
                        }
                        None => format!("{} = scope_enter{par}", place(pl)),
                    }
                }
                Statement::ScopeCancel(o) => format!("scope_cancel {}", operand(o)),
                Statement::ScopeLeave {
                    scope,
                    status,
                    failed,
                } => format!(
                    "{} = scope_leave {} ({})",
                    place(status),
                    operand(scope),
                    failed
                        .iter()
                        .map(|f| f.as_ref().map_or("_".to_string(), place))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                Statement::FiberFail => "fiber_fail".into(),
                Statement::Detach(f, o) => format!("detach fn{} ({})", f.0, ops(o)),
                Statement::Hold(o) => format!("hold ({})", ops(o)),
                Statement::HandOut {
                    id, ops: o, lent, ..
                } => format!(
                    "hand_out {id} ({}) lent ({})",
                    ops(o),
                    lent.iter().map(place).collect::<Vec<_>>().join(", ")
                ),
                Statement::HandBack(id) => format!("hand_back {id}"),
                Statement::AssertEq {
                    cond,
                    actual,
                    expected,
                    ..
                } => {
                    format!(
                        "assert_eq {} ({} vs {})",
                        operand(cond),
                        operand(actual),
                        operand(expected)
                    )
                }
            };
            let _ = writeln!(s, "    {line}");
        }
        let t = match &b.term {
            Terminator::Goto(b) => format!("goto bb{}", b.0),
            Terminator::If(c, a, b) => format!("if {} then bb{} else bb{}", operand(c), a.0, b.0),
            Terminator::Return(o) => format!("return {}", operand(o)),
            Terminator::Unreachable => "unreachable".into(),
        };
        let _ = writeln!(s, "    {t}");
    }
    s
}
