//! A drop's public interface, as written into its library's metadata file:
//! types (with every field, since layout and copying depend on them),
//! public functions and constants, with the symbols native code uses.

use rain_hir::{FuncBody, Owner, Program, Ty, TypeKind};
use serde_json::{Value, json};

fn ty(p: &Program, t: Ty) -> String {
    p.ty_name(t)
}

/// The public interface of drop `d`.
pub fn public_api(p: &Program, _mir: &rain_mir::Program, d: usize) -> Value {
    let drop_name = &p.drops[d];
    let mut types = Vec::new();
    for t in p.types.iter().filter(|t| t.drop == d) {
        let kind = match t.kind {
            TypeKind::Primitive(_) => "primitive",
            TypeKind::Struct => "struct",
            TypeKind::Module => "module",
            TypeKind::Lib => "lib",
            TypeKind::Enum => "enum",
            TypeKind::Unsupported => continue,
        };
        let fields: Vec<Value> = t
            .fields
            .iter()
            .map(|f| {
                json!({
                    "name": f.name,
                    "type": ty(p, f.ty),
                    "accessor": f.accessor.map(|a| format!("{a:?}").to_lowercase()),
                    "default": f.default.is_some(),
                })
            })
            .collect();
        types.push(json!({
            "name": t.name,
            "kind": kind,
            "copy": t.is_copy,
            "fields": fields,
        }));
    }
    let mut functions = Vec::new();
    for f in p.funcs.iter().filter(|f| f.drop == d && !f.private) {
        let owner_name = match f.owner {
            Owner::Free => None,
            Owner::Instance(t) | Owner::Class(t) => Some(p.ty(t).name.clone()),
        };
        let full = match (f.owner, &owner_name) {
            (Owner::Instance(_), Some(o)) => format!("{o}#{}", f.name),
            (Owner::Class(_), Some(o)) => format!("{o}.{}", f.name),
            _ => f.name.clone(),
        };
        let arity = f.params.len() + usize::from(matches!(f.owner, Owner::Instance(_)));
        let (kind, symbol) = match &f.body {
            FuncBody::Code(_) => (
                "code",
                Some(rain_mir::lower::symbol(drop_name, &full, arity)),
            ),
            FuncBody::Intrinsic => ("intrinsic", None),
            FuncBody::Abstract => ("abstract", None),
            FuncBody::Constructor(_) => ("constructor", None),
            FuncBody::Getter(_) => ("getter", None),
            FuncBody::Setter(_) => ("setter", None),
            FuncBody::Extern(e) => ("c", Some(p.externs[*e].c_name.clone())),
            FuncBody::Missing => continue,
        };
        let params: Vec<Value> = f
            .params
            .iter()
            .map(|a| {
                json!({
                    "name": a.name,
                    "type": ty(p, a.ty),
                    "mode": format!("{:?}", a.mode).to_lowercase(),
                    "default": a.default.is_some(),
                })
            })
            .collect();
        functions.push(json!({
            "name": full,
            "kind": kind,
            "params": params,
            "returns": ty(p, f.ret),
            "symbol": symbol,
        }));
    }
    let constants: Vec<Value> = p
        .consts
        .iter()
        .filter(|c| !c.hidden && c.drop == d && c.value.is_some())
        .map(|c| {
            json!({
                "name": c.name,
                "type": ty(p, c.ty),
                "symbol": rain_mir::lower::symbol(drop_name, &format!("const {}", c.name), 0),
            })
        })
        .collect();
    json!({ "types": types, "functions": functions, "constants": constants })
}
