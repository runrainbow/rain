//! `@[Derive(Eq, Hash, Clone, Debug, Compare)]` on an enum (SPEC §6, §11):
//! each method is a `case` over the variants, written as source and checked
//! like a written method, so a payload type without what a derive needs is
//! reported at the derive. A union payload (`Int64?`) is narrowed with
//! another `case` before it's compared, hashed, cloned or shown.

use crate::collect::{Checker, Scope};
use crate::program::*;
use rain_diagnostics::codes::E0418;
use rain_diagnostics::{Diagnostic, Span};
use rain_syntax::ast;
use rain_syntax::ast::ExprKind as AK;
use std::fmt::Write;

/// A payload field: its type, whether it's copied, and its members when
/// it's a union that has to be narrowed first.
struct Field {
    name: String,
    copy: bool,
    ty: String,
    /// (member as source, copied, is `nil`).
    members: Option<Vec<(String, bool, bool)>>,
}

struct Variant {
    name: String,
    fields: Vec<Field>,
}

/// `in Circle(a0, a1)` (or `in Empty`) binding the payload as `{p}0...`.
fn pattern(v: &Variant, p: &str) -> String {
    if v.fields.is_empty() {
        return v.name.clone();
    }
    let names: Vec<String> = (0..v.fields.len()).map(|i| format!("{p}{i}")).collect();
    format!("{}({})", v.name, names.join(", "))
}

/// Indents every line of `s` by `n` spaces.
fn indent(s: &str, n: usize) -> String {
    let pad = " ".repeat(n);
    s.lines()
        .map(|l| {
            if l.is_empty() {
                String::new()
            } else {
                format!("{pad}{l}\n")
            }
        })
        .collect()
}

/// `def ==(other : Self) : Bool`: the same variant with equal payloads.
fn eq(vs: &[Variant]) -> String {
    let mut s = String::from("def ==(other : Self) : Bool\n  case self\n");
    for v in vs {
        let mut inner = String::new();
        for (i, f) in v.fields.iter().enumerate() {
            match &f.members {
                None => writeln!(inner, "return false unless a{i} == b{i}").unwrap(),
                Some(ms) => {
                    writeln!(inner, "case a{i}").unwrap();
                    for (m, _, nil) in ms {
                        if *nil {
                            writeln!(inner, "in Nil then return false unless b{i}.nil?").unwrap();
                        } else {
                            writeln!(inner, "in {m} then return false unless b{i} == a{i}")
                                .unwrap();
                        }
                    }
                    inner.push_str("end\n");
                }
            }
        }
        inner.push_str("true\n");
        writeln!(s, "  in {}", pattern(v, "a")).unwrap();
        s.push_str("    case other\n");
        writeln!(s, "    in {}", pattern(v, "b")).unwrap();
        s.push_str(&indent(&inner, 6));
        if vs.len() > 1 {
            s.push_str("    else\n      false\n");
        }
        s.push_str("    end\n");
    }
    s.push_str("  end\nend\n\ndef !=(other : Self) : Bool = !(self == other)\n");
    s
}

/// `def hash(mut h : Hasher)`: the variant's index, then its payload.
fn hash(vs: &[Variant]) -> String {
    let mut s = String::from("def hash(mut h : Hasher)\n  case self\n");
    for (k, v) in vs.iter().enumerate() {
        writeln!(s, "  in {}", pattern(v, "a")).unwrap();
        writeln!(s, "    h.add!({k})").unwrap();
        for (i, f) in v.fields.iter().enumerate() {
            match &f.members {
                None => writeln!(s, "    h.add!(a{i})").unwrap(),
                Some(ms) => {
                    writeln!(s, "    case a{i}").unwrap();
                    for (j, (m, _, nil)) in ms.iter().enumerate() {
                        writeln!(s, "    in {m}").unwrap();
                        writeln!(s, "      h.add!({j})").unwrap();
                        if !nil {
                            writeln!(s, "      h.add!(a{i})").unwrap();
                        }
                    }
                    s.push_str("    end\n");
                }
            }
        }
    }
    s.push_str("  end\nend\n");
    s
}

/// `def clone : Self`: the same variant with each payload copied or cloned.
fn clone(enum_name: &str, vs: &[Variant]) -> String {
    let mut s = String::from("def clone : Self\n  case self\n");
    for v in vs {
        writeln!(s, "  in {}", pattern(v, "a")).unwrap();
        let mut args = Vec::new();
        for (i, f) in v.fields.iter().enumerate() {
            match &f.members {
                None => args.push(if f.copy {
                    format!("a{i}")
                } else {
                    format!("a{i}.clone")
                }),
                Some(ms) => {
                    writeln!(s, "    c{i} : {} = case a{i}", f.ty).unwrap();
                    for (m, copy, nil) in ms {
                        let val = if *nil {
                            "nil".to_string()
                        } else if *copy {
                            format!("a{i}")
                        } else {
                            format!("a{i}.clone")
                        };
                        writeln!(s, "    in {m} then {val}").unwrap();
                    }
                    s.push_str("    end\n");
                    args.push(format!("c{i}"));
                }
            }
        }
        if args.is_empty() {
            writeln!(s, "    {enum_name}::{}", v.name).unwrap();
        } else {
            writeln!(s, "    {enum_name}::{}({})", v.name, args.join(", ")).unwrap();
        }
    }
    s.push_str("  end\nend\n");
    s
}

/// `def inspect : String`: `Circle(r: 1.0)`, as a struct's derived
/// `inspect` shows it, or the member's name for one without a payload.
fn inspect(vs: &[Variant]) -> String {
    let mut s = String::from("def inspect : String\n  case self\n");
    for v in vs {
        writeln!(s, "  in {}", pattern(v, "a")).unwrap();
        let mut parts = Vec::new();
        for (i, f) in v.fields.iter().enumerate() {
            match &f.members {
                None => parts.push(format!("{}: #{{a{i}.inspect}}", f.name)),
                Some(ms) => {
                    writeln!(s, "    d{i} = case a{i}").unwrap();
                    for (m, _, nil) in ms {
                        if *nil {
                            s.push_str("    in Nil then \"nil\"\n");
                        } else {
                            writeln!(s, "    in {m} then a{i}.inspect").unwrap();
                        }
                    }
                    s.push_str("    end\n");
                    parts.push(format!("{}: #{{d{i}}}", f.name));
                }
            }
        }
        if parts.is_empty() {
            writeln!(s, "    \"{}\"", v.name).unwrap();
        } else {
            writeln!(s, "    \"{}({})\"", v.name, parts.join(", ")).unwrap();
        }
    }
    s.push_str("  end\nend\n");
    s
}

/// `def <=>(other : Self) : Int32`: variants in the order they're declared,
/// then the payloads in order, as Rust's derived `Ord` does.
fn compare(vs: &[Variant]) -> String {
    let mut s = String::from("def <=>(other : Self) : Int32\n");
    for side in ["self", "other"] {
        let var = if side == "self" { "di" } else { "dj" };
        writeln!(s, "  {var} = case {side}").unwrap();
        for (k, v) in vs.iter().enumerate() {
            writeln!(s, "  in {} then {k}", v.name).unwrap();
        }
        s.push_str("  end\n");
    }
    s.push_str("  return di <=> dj if di != dj\n  case self\n");
    for v in vs {
        writeln!(s, "  in {}", pattern(v, "a")).unwrap();
        if v.fields.is_empty() {
            s.push_str("    0\n");
            continue;
        }
        s.push_str("    case other\n");
        writeln!(s, "    in {}", pattern(v, "b")).unwrap();
        let n = v.fields.len();
        for i in 0..n {
            if i + 1 == n {
                writeln!(s, "      a{i} <=> b{i}").unwrap();
            } else {
                writeln!(s, "      c{i} = a{i} <=> b{i}").unwrap();
                writeln!(s, "      return c{i} if c{i} != 0").unwrap();
            }
        }
        if vs.len() > 1 {
            s.push_str("    else\n      0\n");
        }
        s.push_str("    end\n");
    }
    s.push_str("  end\nend\n");
    s
}

impl Checker<'_> {
    /// `@[Derive(...)]` on enum `t`: `names` are the derives listed.
    pub(crate) fn derive_enum(&mut self, t: TypeId, names: &[(String, Span)], scope: Scope) {
        let from = self.prog.ty(t).drop;
        let me = self.self_type(t);
        let enum_name = self.source_ty_name(me, from);
        let tn = self.prog.ty(t).name.clone();
        let nil = self.prog.prim(Prim::Nil);
        let variants: Vec<Variant> = self
            .prog
            .ty(t)
            .variants
            .clone()
            .into_iter()
            .map(|vt| {
                let vd = self.prog.ty(vt);
                let name = vd.name.rsplit("::").next().unwrap_or(&vd.name).to_string();
                let fields = vd
                    .fields
                    .clone()
                    .into_iter()
                    .map(|f| {
                        let copy = matches!(f.ty, Ty::Named(id) if self.prog.ty(id).is_copy);
                        let members = (self.prog.is_union(f.ty)
                            && self.prog.enum_of(f.ty).is_none())
                        .then(|| {
                            self.prog
                                .union_members(f.ty)
                                .into_iter()
                                .map(|m| {
                                    let mc = matches!(m, Ty::Named(id) if self.prog.ty(id).is_copy);
                                    (self.source_ty_name(m, from), mc, m == nil)
                                })
                                .collect()
                        });
                        Field {
                            name: f.name.clone(),
                            copy,
                            ty: self.source_ty_name(f.ty, from),
                            members,
                        }
                    })
                    .collect();
                Variant { name, fields }
            })
            .collect();
        let plain = variants.iter().all(|v| v.fields.is_empty());
        let wants: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
        let bool_ty = self.prog.prim(Prim::Bool);
        let string = self.prog.prim(Prim::String);
        let int32 = self.prog.prim(Prim::Int32);
        let other = || {
            vec![ParamDef {
                name: "other".into(),
                ty: me,
                mode: ast::Mode::Borrow,
                default: None,
            }]
        };
        let mut eq_done = false;
        for (n, span) in names {
            let span = *span;
            let (text, params, ret, iface): (String, Vec<ParamDef>, Ty, Option<Ty>) = match n
                .as_str()
            {
                // `Hash` brings `==` too, as on a struct.
                "Eq" | "Hash" if !eq_done && (n == "Eq" || !wants.contains(&"Eq")) => {
                    eq_done = true;
                    self.add_enum_methods(t, &eq(&variants), other(), bool_ty, scope, span);
                    self.include_core(t, "Equatable", None, span);
                    if n == "Eq" {
                        continue;
                    }
                    let Some(h) = self.core_type_named("Hasher") else {
                        continue;
                    };
                    (
                        hash(&variants),
                        hasher_param(h),
                        nil,
                        self.core_type_named("Hashable").map(Ty::Named),
                    )
                }
                "Eq" => continue,
                "Hash" => {
                    let Some(h) = self.core_type_named("Hasher") else {
                        continue;
                    };
                    (
                        hash(&variants),
                        hasher_param(h),
                        nil,
                        self.core_type_named("Hashable").map(Ty::Named),
                    )
                }
                "Clone" => (
                    clone(&enum_name, &variants),
                    Vec::new(),
                    me,
                    self.core_type_named("Clone").map(Ty::Named),
                ),
                // An enum without data already shows its member's name.
                "Debug" if plain => continue,
                "Debug" => (
                    inspect(&variants),
                    Vec::new(),
                    string,
                    self.core_type_named("Inspectable").map(Ty::Named),
                ),
                "Compare" => {
                    let c = self
                        .core_type_named("Comparable")
                        .map(|c| self.prog.app(c, vec![me]));
                    (compare(&variants), other(), int32, c)
                }
                "Json" | "Yaml" => {
                    let help = if plain {
                        format!(
                            "an enum without data converts to an underscored string without a derive; remove `{n}`"
                        )
                    } else {
                        "convert the enum by hand, for example with a `case` over its variants"
                            .to_string()
                    };
                    self.err(
                        Diagnostic::new(
                            &E0418,
                            format!("`@[Derive({n})]` on the enum {tn} isn't supported yet"),
                        )
                        .at(span)
                        .help(help),
                    );
                    continue;
                }
                other => {
                    self.err(
                        Diagnostic::new(&E0418, format!("there's no `{other}` derive"))
                            .at(span)
                            .help(
                                "derives on enums are `Eq`, `Hash`, `Debug`, `Clone` and `Compare`",
                            ),
                    );
                    continue;
                }
            };
            self.add_enum_methods(t, &text, params, ret, scope, span);
            if let Some(i) = iface {
                self.include_core(t, "", Some(i), span);
            }
        }
    }

    /// Parses generated `text` and adds each method in it to `t`: the
    /// first takes `params` and returns `ret`; a one-line `!=` after `==`
    /// takes the same.
    fn add_enum_methods(
        &mut self,
        t: TypeId,
        text: &str,
        params: Vec<ParamDef>,
        ret: Ty,
        scope: Scope,
        span: Span,
    ) {
        let parsed = rain_syntax::parse_at(text, span);
        if let Some(d) = parsed.errors.first() {
            self.err(
                Diagnostic::new(
                    &E0418,
                    format!("an enum derive generated invalid code: {}", d.message),
                )
                .at(span),
            );
            return;
        }
        let before = self.prog.derived.len();
        for item in parsed.file.items {
            if let AK::Def(d) = item.kind {
                self.add_derived(t, *d, params.clone(), ret, scope, span);
            }
        }
        self.prog.derived.truncate(before);
        self.prog.derived.push((t, text.to_string()));
    }

    /// Makes `t` include the core interface `name`, or `iface` when given.
    fn include_core(&mut self, t: TypeId, name: &str, iface: Option<Ty>, span: Span) {
        let Some(iface) = iface.or_else(|| self.core_type_named(name).map(Ty::Named)) else {
            return;
        };
        if !self.prog.types[t.0 as usize].includes.contains(&iface) {
            self.prog.types[t.0 as usize].includes.push(iface);
            self.include_spans.push((t, iface, span));
        }
    }
}

fn hasher_param(h: TypeId) -> Vec<ParamDef> {
    vec![ParamDef {
        name: "h".into(),
        ty: Ty::Named(h),
        mode: ast::Mode::Mut,
        default: None,
    }]
}
