//! Property tests (SPEC §13): the Rain statements that draw a property's
//! inputs from a `TestGen` named `__rain_gen`, one generator per type.

use crate::collect::Checker;
use crate::program::{Prim, Ty, TypeKind};
use std::fmt::Write;

impl Checker<'_> {
    /// Statements (indented by `pad`) that draw a value of `ty` into the
    /// variable `var`; `Err` names the type that has no generator.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn gen_stmts(
        &self,
        ty: Ty,
        var: &str,
        from: usize,
        pad: &str,
        out: &mut String,
        n: &mut usize,
        depth: usize,
    ) -> Result<(), String> {
        let name = self.source_ty_name(ty, from);
        if depth > 6 {
            return Err(format!("{name} (nested more than 6 levels deep)"));
        }
        let nil = self.prog.prim(Prim::Nil);
        if self.prog.is_union(ty) && self.prog.enum_of(ty).is_none() {
            let members = self.prog.union_members(ty);
            let others: Vec<Ty> = members.iter().copied().filter(|m| *m != nil).collect();
            if members.len() == 2 && others.len() == 1 {
                *n += 1;
                let x = format!("__rain_v{n}");
                let _ = writeln!(out, "{pad}{var} : {name} = nil");
                let _ = writeln!(out, "{pad}if __rain_gen.bool!");
                self.gen_stmts(others[0], &x, from, &format!("{pad}  "), out, n, depth + 1)?;
                let _ = writeln!(out, "{pad}  {var} = {x}");
                let _ = writeln!(out, "{pad}end");
                return Ok(());
            }
            return Err(name);
        }
        if let Some(p) = self.prog.prim_of(ty) {
            let int = |lo: &str, hi: &str, conv: &str| format!("__rain_gen.int!({lo}, {hi}){conv}");
            let expr = match p {
                Prim::Int64 => int("-9223372036854775807 - 1", "9223372036854775807", ""),
                Prim::Int32 => int("-2147483648", "2147483647", ".to_i32"),
                Prim::Int16 => int("-32768", "32767", ".to_i16"),
                Prim::Int8 => int("-128", "127", ".to_i8"),
                Prim::UInt64 => int("0", "9223372036854775807", ".to_u64"),
                Prim::UInt32 => int("0", "4294967295", ".to_u32"),
                Prim::UInt16 => int("0", "65535", ".to_u16"),
                Prim::UInt8 => int("0", "255", ".to_u8"),
                Prim::Float64 => "__rain_gen.float!".to_string(),
                Prim::Float32 => "__rain_gen.float!.to_f32".to_string(),
                Prim::Bool => "__rain_gen.bool!".to_string(),
                Prim::Char => "__rain_gen.char!".to_string(),
                Prim::String => "__rain_gen.string!".to_string(),
                _ => return Err(name),
            };
            let _ = writeln!(out, "{pad}{var} = {expr}");
            return Ok(());
        }
        if let Some((t, args)) = self.prog.head(ty) {
            if self.prog.ty(t).kind == TypeKind::Primitive(Prim::Array) {
                let inner = self.source_ty_name(args[0], from);
                *n += 1;
                let x = format!("__rain_v{n}");
                let _ = writeln!(out, "{pad}{var} = [] of {inner}");
                let _ = writeln!(out, "{pad}__rain_gen.size!.times do |_|");
                self.gen_stmts(args[0], &x, from, &format!("{pad}  "), out, n, depth + 1)?;
                let _ = writeln!(out, "{pad}  {var} << {x}");
                let _ = writeln!(out, "{pad}end");
                return Ok(());
            }
            if self.prog.ty(t).name == "Hash" && args.len() == 2 {
                let (kn, vn) = (
                    self.source_ty_name(args[0], from),
                    self.source_ty_name(args[1], from),
                );
                *n += 1;
                let (k, v) = (format!("__rain_k{n}"), format!("__rain_v{n}"));
                let _ = writeln!(out, "{pad}{var} = {{}} of {kn} => {vn}");
                let _ = writeln!(out, "{pad}__rain_gen.size!.times do |_|");
                self.gen_stmts(args[0], &k, from, &format!("{pad}  "), out, n, depth + 1)?;
                self.gen_stmts(args[1], &v, from, &format!("{pad}  "), out, n, depth + 1)?;
                let _ = writeln!(out, "{pad}  {var}[{k}] = {v}");
                let _ = writeln!(out, "{pad}end");
                return Ok(());
            }
        }
        if let Some(e) = self.prog.enum_of(ty) {
            let vs = self.prog.ty(e).variants.clone();
            if vs.is_empty() || vs.iter().any(|v| !self.prog.ty(*v).fields.is_empty()) {
                return Err(format!("{name} (only enums whose members carry no data)"));
            }
            let _ = writeln!(out, "{pad}{var} = case __rain_gen.below!({})", vs.len());
            for (i, v) in vs.iter().enumerate() {
                let full = &self.prog.ty(*v).name;
                let member = full.rsplit("::").next().unwrap_or(full);
                if i + 1 == vs.len() {
                    let _ = writeln!(out, "{pad}  else {name}::{member}");
                } else {
                    let _ = writeln!(out, "{pad}  when {i} then {name}::{member}");
                }
            }
            let _ = writeln!(out, "{pad}end");
            return Ok(());
        }
        if let Ty::Named(t) = ty
            && self.prog.ty(t).kind == TypeKind::Struct
            && self.prog.ty(t).params.is_empty()
            && !self.prog.ty(t).is_abstract
            && !self.prog.ty(t).private_new
            && !self.prog.ty(t).methods.contains_key("finalize")
        {
            // A struct whose fields lead back to it would be drawn
            // without end (the generator is unrolled, one level per type).
            if self.generated_from_itself(t) {
                return Err(format!("{name} (it contains itself)"));
            }
            let fields = self.prog.ty(t).fields.clone();
            let mut args = Vec::new();
            for f in &fields {
                if f.default.is_some() {
                    continue;
                }
                *n += 1;
                let x = format!("__rain_f{n}");
                self.gen_stmts(f.ty, &x, from, pad, out, n, depth + 1)
                    .map_err(|w| format!("{w} (in {name}'s field `{}`)", f.name))?;
                args.push(format!("{}: {x}", f.name));
            }
            let _ = writeln!(out, "{pad}{var} = {name}.new({})", args.join(", "));
            return Ok(());
        }
        Err(name)
    }
    /// Whether drawing struct `t` would draw another `t`: one of the
    /// fields `new` needs (those without defaults) holds it, through
    /// nilable types, arrays, hashes or other structs.
    fn generated_from_itself(&self, t: crate::program::TypeId) -> bool {
        let mut seen = std::collections::BTreeSet::new();
        let mut work: Vec<Ty> = self
            .prog
            .ty(t)
            .fields
            .iter()
            .filter(|f| f.default.is_none())
            .map(|f| f.ty)
            .collect();
        while let Some(ty) = work.pop() {
            if !seen.insert(ty) {
                continue;
            }
            match ty {
                Ty::Named(u) if u == t => return true,
                Ty::Named(u) if self.prog.ty(u).kind == TypeKind::Struct => work.extend(
                    self.prog
                        .ty(u)
                        .fields
                        .iter()
                        .filter(|f| f.default.is_none())
                        .map(|f| f.ty),
                ),
                Ty::Union(_) => work.extend(self.prog.union_members(ty)),
                Ty::App(a) => work.extend(self.prog.apps[a.0 as usize].1.iter().copied()),
                _ => {}
            }
        }
        false
    }
}
