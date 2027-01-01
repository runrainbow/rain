//! `rain doc --brief`: every public signature of a drop, without bodies,
//! as Rain source or JSON, so an agent can learn what exists without reading
//! whole files. `rain context` (context.rs)
//! prints with the same pieces.

use rain_diagnostics::FileId;
use rain_hir::{ConstId, FuncBody, FuncDef, FuncId, Owner, ParamId, Program, TypeId, TypeKind};
use rain_syntax::ast::{AccessorKind, Mode};
use serde_json::{Value, json};

/// A method or function as its declaration line, without the body.
pub(crate) fn signature(p: &Program, f: &FuncDef, from: Option<usize>) -> String {
    let mut s = String::new();
    if matches!(f.body, FuncBody::Abstract) {
        s.push_str("abstract ");
    }
    s.push_str("def ");
    if matches!(f.owner, Owner::Class(_)) {
        s.push_str("self.");
    }
    s.push_str(&f.name);
    let mut params: Vec<String> = f
        .params
        .iter()
        .map(|a| {
            let mode = match a.mode {
                Mode::Own => "own ",
                Mode::Mut => "mut ",
                Mode::Borrow => "",
            };
            let default = if a.default.is_some() { " = …" } else { "" };
            format!("{mode}{} : {}{default}", a.name, p.ty_name_from(a.ty, from))
        })
        .collect();
    if let Some(b) = &f.block {
        params.push(format!(
            "& : {}",
            p.proc_name(&b.params, &b.muts, b.ret, from)
        ));
    }
    if !params.is_empty() {
        s.push_str(&format!("({})", params.join(", ")));
    }
    if f.ret != p.prim(rain_hir::Prim::Nil) {
        s.push_str(&format!(" : {}", p.ty_name_from(f.ret, from)));
    }
    if !f.type_params.is_empty() {
        s.push_str(&format!(
            " forall {}",
            generic_params(p, &f.type_params, from)
        ));
    }
    s
}

/// A contract clause as written (`dev expects x > 0, "why"`).
fn clause_line(e: &rain_syntax::ast::Expr) -> Option<String> {
    let rain_syntax::ast::ExprKind::Contract(c) = &e.kind else {
        return None;
    };
    let mut s = format!(
        "{}{} {}",
        if c.dev { "dev " } else { "" },
        c.kind.text(),
        c.text.split_whitespace().collect::<Vec<_>>().join(" ")
    );
    if let Some(m) = &c.message {
        s.push_str(&format!(", {}", rain_syntax::print::expr(m)));
    }
    Some(s)
}

/// Function `f`'s contract clauses (SPEC §3, "Contracts"): its own as
/// written, then those it inherits from the methods it overrides or
/// implements, each marked with where it's from. For a type's hidden
/// invariant method, the type's `invariant`s.
pub(crate) fn clauses(p: &Program, f: FuncId) -> Vec<String> {
    let mut out: Vec<String> = p
        .contracts
        .get(&f)
        .into_iter()
        .flatten()
        .filter_map(clause_line)
        .collect();
    let mut seen = vec![f];
    let mut todo: Vec<FuncId> = p.contract_parents.get(&f).cloned().unwrap_or_default();
    while let Some(g) = todo.pop() {
        if seen.contains(&g) || seen.len() > 256 {
            continue;
        }
        seen.push(g);
        let gf = p.func(g);
        let from = match gf.owner {
            Owner::Instance(t) | Owner::Class(t) => p.ty(t).name.clone(),
            Owner::Free => String::new(),
        };
        // Its parameters read as this function's in the same places.
        let renamed: Vec<String> = gf
            .params
            .iter()
            .zip(&p.func(f).params)
            .filter(|(a, b)| a.name != b.name)
            .map(|(a, b)| format!("{} is {}", a.name, b.name))
            .collect();
        let names = if renamed.is_empty() {
            String::new()
        } else {
            format!(" ({})", renamed.join(", "))
        };
        for e in p.contracts.get(&g).into_iter().flatten() {
            if let Some(l) = clause_line(e) {
                if gf.name == "(invariant)" {
                    out.push(format!("{l}  # from {from}"));
                } else {
                    out.push(format!("{l}  # from {from}#{}{names}", gf.name));
                }
            }
        }
        todo.extend(p.contract_parents.get(&g).cloned().unwrap_or_default());
    }
    out
}

/// A type's invariants, its parent classes' included.
pub(crate) fn invariants(p: &Program, t: TypeId) -> Vec<String> {
    p.invariants
        .get(&t)
        .map(|f| clauses(p, *f))
        .unwrap_or_default()
}

/// A declaration with its clauses on the lines below, indented by
/// `indent`.
pub(crate) fn with_clauses(decl: String, clauses: &[String], indent: &str) -> String {
    let mut s = decl;
    for c in clauses {
        s.push_str(&format!("\n{indent}{c}"));
    }
    s
}

/// Generic parameters as written: `K : Hashable, V`.
fn generic_params(p: &Program, params: &[ParamId], from: Option<usize>) -> String {
    let ps: Vec<String> = params
        .iter()
        .map(|x| {
            let gp = &p.params[x.0 as usize];
            if gp.int {
                // An integer parameter (SPEC §5).
                format!("{} : Int64", gp.name)
            } else if gp.constraints.is_empty() {
                gp.name.clone()
            } else {
                let cs: Vec<String> = gp
                    .constraints
                    .iter()
                    .map(|c| p.ty_name_from(*c, from))
                    .collect();
                format!("{} : {}", gp.name, cs.join(" & "))
            }
        })
        .collect();
    ps.join(", ")
}

/// What each function touches, for the printers ([`crate::touches`]):
/// `None` for a function it doesn't know.
pub(crate) type TouchesOf<'a> = &'a dyn Fn(FuncId) -> Option<crate::touches::Bits>;

/// The comment line under a declaration saying what it touches
/// (`# touches: fs.read, net`), when it touches something.
pub(crate) fn touches_line(bits: crate::touches::Bits) -> Option<String> {
    (bits != 0).then(|| format!("# touches: {}", crate::touches::names(bits)))
}

/// What function `f` touches, as names; empty when nothing (or unknown).
pub(crate) fn touches_list(t: TouchesOf, f: FuncId) -> Vec<&'static str> {
    crate::touches::caps_of(t(f).unwrap_or(0))
        .into_iter()
        .map(|c| c.name())
        .collect()
}

/// A function's declaration, its `# touches:` line (with `touches`) and
/// its clauses, the lines below it indented by `indent`.
fn declaration(p: &Program, f: FuncId, touches: Option<TouchesOf>, indent: &str) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(t) = touches
        && let Some(l) = t(f).and_then(touches_line)
    {
        lines.push(l);
    }
    lines.extend(clauses(p, f));
    with_clauses(
        noted(signature(p, p.func(f), None), keeps_block(p, f)),
        &lines,
        indent,
    )
}

/// The methods a type declares, public and with bodies of their own (not
/// accessors or the generated `new`), in declaration order.
fn methods(p: &Program, t: TypeId, touches: Option<TouchesOf>) -> Vec<String> {
    method_ids(p, t)
        .into_iter()
        .map(|f| declaration(p, f, touches, "    "))
        .collect()
}

/// The parameter a block given to a call of `f` with no other arguments
/// becomes the proc for, if there's one: the method keeps that block
/// (SPEC §8). `handler` for `Http::Server.new`.
pub(crate) fn keeps_block(p: &Program, f: FuncId) -> Option<String> {
    p.kept_block_param(f).map(str::to_string)
}

/// A signature with the note that it keeps a block, as a comment:
/// `def self.new(handler : ...) : Http::Server  # keeps a block: handler`.
pub(crate) fn noted(signature: String, keeps: Option<String>) -> String {
    match keeps {
        Some(param) => format!("{signature}  # keeps a block: {param}"),
        None => signature,
    }
}

/// A type's generated `new`.
pub(crate) fn constructor_id(p: &Program, t: TypeId) -> Option<FuncId> {
    p.ty(t)
        .class_methods
        .get("new")?
        .iter()
        .copied()
        .find(|&f| matches!(p.func(f).body, FuncBody::Constructor(_)))
}

/// [`methods`], as function ids.
pub(crate) fn method_ids(p: &Program, t: TypeId) -> Vec<FuncId> {
    method_ids_in(p, t, false)
}

/// A type's methods as [`method_ids`] lists them, and with `drop_private`
/// its `private(drop)` ones too (for code in its own drop).
pub(crate) fn method_ids_in(p: &Program, t: TypeId, drop_private: bool) -> Vec<FuncId> {
    let td = p.ty(t);
    let mut ids: Vec<FuncId> = td
        .class_methods
        .values()
        .chain(td.methods.values())
        .flatten()
        .copied()
        .collect();
    ids.sort();
    ids.retain(|&id| {
        let f = p.func(id);
        (!f.private || (drop_private && f.private_drop))
            && !matches!(
                f.body,
                FuncBody::Getter(_) | FuncBody::Setter(_) | FuncBody::Constructor(_)
            )
    });
    ids
}

/// A type's first line: `struct Box(T)`, `module Comparable(T)`, `enum
/// Color` (classes print as `struct`).
pub(crate) fn type_header(p: &Program, t: TypeId, from: Option<usize>) -> String {
    let td = p.ty(t);
    let kw = match td.kind {
        TypeKind::Module => "module",
        TypeKind::Enum => "enum",
        TypeKind::Lib => "lib",
        _ => "struct",
    };
    let name = type_name(p, t, from);
    if td.params.is_empty() {
        format!("{kw} {name}")
    } else {
        format!("{kw} {name}({})", generic_params(p, &td.params, from))
    }
}

/// Type `t`'s name: as declared, or as drop `from` writes it.
pub(crate) fn type_name(p: &Program, t: TypeId, from: Option<usize>) -> String {
    match from {
        Some(d) => p.qualified_name(t, d),
        None => p.ty(t).name.clone(),
    }
}

pub(crate) fn accessor(a: AccessorKind) -> &'static str {
    match a {
        AccessorKind::Getter => "getter",
        AccessorKind::Setter => "setter",
        AccessorKind::Property => "property",
    }
}

/// The types of drop `d` worth listing: not primitives, not enum variants.
pub(crate) fn types(p: &Program, d: usize, file: Option<FileId>) -> Vec<TypeId> {
    types_in(p, d, file, false)
}

/// Drop `d`'s types as [`types`] lists them, and with `private` its
/// drop-private ones too.
pub(crate) fn types_in(p: &Program, d: usize, file: Option<FileId>, private: bool) -> Vec<TypeId> {
    (0..p.types.len())
        .map(|i| TypeId(i as u32))
        .filter(|t| {
            let td = p.ty(*t);
            td.drop == d
                && (private || !td.private)
                && file.is_none_or(|f| td.span.file == f)
                && td.variant_of.is_none()
                && matches!(
                    td.kind,
                    TypeKind::Struct | TypeKind::Module | TypeKind::Enum
                )
        })
        .collect()
}

/// An enum variant as written: `Circle(radius : Float64)`.
pub(crate) fn variant(p: &Program, v: TypeId, from: Option<usize>) -> String {
    let vd = p.ty(v);
    let short = vd.name.rsplit("::").next().unwrap_or(&vd.name).to_string();
    if vd.fields.is_empty() {
        short
    } else {
        let fs: Vec<String> = vd
            .fields
            .iter()
            .map(|f| format!("{} : {}", f.name, p.ty_name_from(f.ty, from)))
            .collect();
        format!("{short}({})", fs.join(", "))
    }
}

fn free_functions(
    p: &Program,
    d: usize,
    file: Option<FileId>,
    touches: Option<TouchesOf>,
) -> Vec<String> {
    free_function_ids(p, d, file, false)
        .into_iter()
        .map(|f| declaration(p, f, touches, "  "))
        .collect()
}

/// Drop `d`'s top-level functions (in `file`, if given): the public ones,
/// and with `private`, the drop-private ones too.
pub(crate) fn free_function_ids(
    p: &Program,
    d: usize,
    file: Option<FileId>,
    private: bool,
) -> Vec<FuncId> {
    (0..p.funcs.len())
        .map(|i| FuncId(i as u32))
        .filter(|&id| {
            let f = p.func(id);
            // `<constant A>` and the like: generated, and not nameable.
            f.drop == d
                && (private || !f.private)
                && matches!(f.owner, Owner::Free)
                && !f.name.starts_with('<')
                && file.is_none_or(|x| f.file == x)
                && !matches!(f.body, FuncBody::Extern(_))
                && (!matches!(f.body, FuncBody::Missing) || p.skipped.contains(&id))
        })
        .collect()
}

/// Drop `d`'s constants (in `file`, if given), not the compiler's own:
/// public ones, and with `private`, drop-private ones too.
pub(crate) fn constant_ids(
    p: &Program,
    d: usize,
    file: Option<FileId>,
    private: bool,
) -> Vec<ConstId> {
    (0..p.consts.len())
        .map(|i| ConstId(i as u32))
        .filter(|&id| {
            let c = &p.consts[id.0 as usize];
            !c.hidden
                && (private || !c.private)
                && c.drop == d
                && file.is_none_or(|f| c.span.file == f)
        })
        .collect()
}

/// The generated `new`, unless the type declares `private new` (or
/// `private(drop) new`, unless `drop_private`: for its own drop).
pub(crate) fn constructor(p: &Program, t: TypeId, from: Option<usize>) -> Option<String> {
    constructor_in(p, t, from, false)
}

/// [`constructor`], with `drop_private` for code in the type's drop.
pub(crate) fn constructor_in(
    p: &Program,
    t: TypeId,
    from: Option<usize>,
    drop_private: bool,
) -> Option<String> {
    let td = p.ty(t);
    if td.kind != TypeKind::Struct
        || (td.private_new && !(drop_private && td.new_drop))
        || td.fields.is_empty()
    {
        return None;
    }
    let ps: Vec<String> = td
        .fields
        .iter()
        .map(|f| {
            let default = if f.default.is_some() { " = …" } else { "" };
            format!("{} : {}{default}", f.name, p.ty_name_from(f.ty, from))
        })
        .collect();
    let me = if td.params.is_empty() {
        type_name(p, t, from)
    } else {
        let names: Vec<String> = td
            .params
            .iter()
            .map(|x| p.params[x.0 as usize].name.clone())
            .collect();
        format!("{}({})", type_name(p, t, from), names.join(", "))
    };
    let vis = if td.new_drop { "private(drop) " } else { "" };
    Some(format!("{vis}def self.new({}) : {me}", ps.join(", ")))
}

/// [`constructor`], with the note that it keeps a block if it does.
fn constructor_noted(p: &Program, t: TypeId, from: Option<usize>) -> Option<String> {
    let keeps = constructor_id(p, t).and_then(|f| keeps_block(p, f));
    constructor(p, t, from).map(|c| noted(c, keeps))
}

/// The first line of the text output when it shows what functions touch.
pub(crate) const TOUCHES_NOTE: &str = "# a function with no `# touches:` line touches no capability (fs.read, fs.write, net, env, exec, ffi); `rain query touches NAME` shows the calls that do\n";

/// Drop `d`'s public API as Rain declarations without bodies; only what's
/// declared in `file`, if given. With `touches`, a `# touches:` line under
/// each function that touches something.
pub fn text(p: &Program, d: usize, file: Option<FileId>, touches: Option<TouchesOf>) -> String {
    let mut out = String::new();
    if touches.is_some() {
        out.push_str(TOUCHES_NOTE);
    }
    for c in constant_ids(p, d, file, false) {
        let c = &p.consts[c.0 as usize];
        out.push_str(&format!("{} : {}\n", c.name, p.ty_name(c.ty)));
    }
    for t in types(p, d, file) {
        let td = p.ty(t);
        out.push_str(&type_header(p, t, None));
        out.push('\n');
        for i in &td.includes {
            out.push_str(&format!("  include {}\n", p.ty_name(*i)));
        }
        for v in &td.variants {
            out.push_str(&format!("  {}\n", variant(p, *v, None)));
        }
        for c in invariants(p, t) {
            out.push_str(&format!("  {c}\n"));
        }
        for f in td.fields.iter().filter(|f| !f.accessor_drop) {
            if let Some(a) = f.accessor {
                out.push_str(&format!(
                    "  {} {} : {}\n",
                    accessor(a),
                    f.name,
                    p.ty_name(f.ty)
                ));
            }
        }
        if let Some(c) = constructor_noted(p, t, None) {
            out.push_str(&format!("  {c}\n"));
            if let (Some(tf), Some(id)) = (touches, constructor_id(p, t))
                && let Some(l) = tf(id).and_then(touches_line)
            {
                out.push_str(&format!("    {l}\n"));
            }
        }
        for m in methods(p, t, touches) {
            out.push_str(&format!("  {m}\n"));
        }
        out.push_str("end\n");
    }
    for f in free_functions(p, d, file, touches) {
        out.push_str(&f);
        out.push('\n');
    }
    out
}

/// Drop `d`'s public API as JSON: the same declarations, as strings. With
/// `touches`, what each function touches, in lists beside them
/// (`methods_touches`, `constructor_touches`, `functions_touches`).
pub fn json(p: &Program, d: usize, file: Option<FileId>, touches: Option<TouchesOf>) -> Value {
    let types: Vec<Value> = types(p, d, file)
        .into_iter()
        .map(|t| {
            let td = p.ty(t);
            let fields: Vec<Value> = td
                .fields
                .iter()
                .filter(|f| !f.accessor_drop)
                .filter_map(|f| {
                    f.accessor.map(|a| {
                        json!({ "name": f.name, "type": p.ty_name(f.ty), "accessor": accessor(a) })
                    })
                })
                .collect();
            let mut v = json!({
                "declaration": type_header(p, t, None),
                "includes": td.includes.iter().map(|i| p.ty_name(*i)).collect::<Vec<_>>(),
                "variants": td.variants.iter().map(|v| variant(p, *v, None)).collect::<Vec<_>>(),
                "invariants": invariants(p, t),
                "fields": fields,
                "constructor": constructor_noted(p, t, None),
                "methods": methods(p, t, None),
            });
            if let Some(tf) = touches {
                v["methods_touches"] = method_ids(p, t)
                    .into_iter()
                    .map(|f| json!(touches_list(tf, f)))
                    .collect();
                v["constructor_touches"] =
                    match (constructor_noted(p, t, None), constructor_id(p, t)) {
                        (Some(_), Some(id)) => json!(touches_list(tf, id)),
                        (Some(_), None) => json!([]),
                        _ => Value::Null,
                    };
            }
            v
        })
        .collect();
    let constants: Vec<Value> = constant_ids(p, d, file, false)
        .into_iter()
        .map(|c| {
            let c = &p.consts[c.0 as usize];
            json!({ "name": c.name, "type": p.ty_name(c.ty) })
        })
        .collect();
    let mut v = json!({
        "drop": p.drops[d],
        "constants": constants,
        "types": types,
        "functions": free_functions(p, d, file, None),
    });
    if let Some(tf) = touches {
        v["functions_touches"] = free_function_ids(p, d, file, false)
            .into_iter()
            .map(|f| json!(touches_list(tf, f)))
            .collect();
    }
    v
}
