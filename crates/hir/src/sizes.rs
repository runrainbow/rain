//! Types that can't be laid out: a struct or enum that holds itself inline
//! (E0422), and a generic type whose fields use it with ever bigger
//! arguments (E0423). Both made later stages recurse without end: layout
//! overflowed the compiler's stack, and monomorphizing never finished.
//! Also value types over 2 GiB (E0516): no stack holds one, and nested
//! `StaticArray`s could pass what a 64-bit size counts.

use crate::collect::Checker;
use crate::program::*;
use rain_diagnostics::codes::{E0422, E0423, E0516};
use rain_diagnostics::{Diagnostic, Span};
use std::collections::{BTreeMap, BTreeSet};

/// How many struct levels the inline search follows before giving up on a
/// path; only types that grow without end (already E0423) get that deep.
const MAX_PATH: usize = 256;

/// One field on a path from a type to the types it holds inline.
#[derive(Clone)]
struct Step {
    /// The field, as `Owner.name : Type`.
    field: String,
    span: Span,
    /// The struct-like type the field holds inline.
    part: Ty,
}

/// A generic parameter as a node of the instantiation graph: a type and
/// the index of one of its parameters.
type Node = (TypeId, usize);

impl<'a> Checker<'a> {
    /// Reports E0423, then E0422, for every type declared in the program.
    pub(crate) fn check_type_sizes(&mut self) {
        let endless = self.check_endless_types();
        self.check_infinite_types(&endless);
        self.check_struct_sizes(&endless);
        self.check_value_sizes();
    }

    /// E0423: a field of generic type `G` that uses a generic type with an
    /// argument built from one of `G`'s parameters (`W(Array(X))` in
    /// `W(X)`) on a cycle back to that parameter. Each such instance needs
    /// a bigger one. Returns the types on those cycles.
    fn check_endless_types(&mut self) -> BTreeSet<TypeId> {
        // Edges from a parameter to the parameters its uses pass it to,
        // marked when the argument only contains it (grows).
        let mut edges: BTreeMap<Node, Vec<(Node, bool, Span, Ty)>> = BTreeMap::new();
        for i in 0..self.prog.types.len() {
            let t = TypeId(i as u32);
            let td = self.prog.ty(t);
            if td.params.is_empty() || td.kind != TypeKind::Struct {
                continue;
            }
            let params = td.params.clone();
            let fields: Vec<(Ty, Span)> = td.fields.iter().map(|f| (f.ty, f.span)).collect();
            for (fty, span) in fields {
                let mut uses = Vec::new();
                self.apps_in(fty, &mut uses);
                for (h, args) in uses {
                    if self.prog.ty(h).params.is_empty() {
                        continue;
                    }
                    for (j, arg) in args.iter().enumerate() {
                        for (k, p) in params.iter().enumerate() {
                            if self.prog.mentions(*arg, Ty::Param(*p)) {
                                let grows = *arg != Ty::Param(*p);
                                let used = self.prog.app(h, args.clone());
                                edges
                                    .entry((t, k))
                                    .or_default()
                                    .push(((h, j), grows, span, used));
                            }
                        }
                    }
                }
            }
        }
        let mut endless = BTreeSet::new();
        let mut reported: BTreeSet<Span> = BTreeSet::new();
        for (from, outs) in &edges {
            for (to, grows, span, used) in outs {
                if !grows || reported.contains(span) || !reaches(&edges, *to, *from) {
                    continue;
                }
                reported.insert(*span);
                let owner = from.0;
                let own = self.generic_self(owner);
                endless.insert(owner);
                endless.insert(to.0);
                let d = Diagnostic::new(
                    &E0423,
                    format!(
                        "`{}` needs `{}`, which needs a bigger one, without end",
                        self.prog.ty_name(own),
                        self.prog.ty_name(*used),
                    ),
                )
                .at(*span)
                .label("an instance with a bigger type argument")
                .note(
                    "generic types are compiled once per set of arguments, and these never repeat",
                )
                .help(format!(
                    "use `{}` with the parameters it was given, or with fixed types",
                    self.prog.ty(to.0).name
                ));
                self.err(d);
            }
        }
        endless
    }

    /// Every generic instance `ty` mentions, nested ones too.
    fn apps_in(&self, ty: Ty, out: &mut Vec<(TypeId, Vec<Ty>)>) {
        match ty {
            Ty::App(a) => {
                let (h, args) = self.prog.apps[a.0 as usize].clone();
                for x in &args {
                    self.apps_in(*x, out);
                }
                out.push((h, args));
            }
            Ty::Union(u) => {
                for m in self.prog.unions[u.0 as usize].clone() {
                    self.apps_in(m, out);
                }
            }
            Ty::Proc(p) => {
                let t = self.prog.procs[p.0 as usize].clone();
                for x in t.types() {
                    self.apps_in(*x, out);
                }
            }
            _ => {}
        }
    }

    /// A type as its own code names it: `W(X)` for a generic `W`.
    fn generic_self(&mut self, t: TypeId) -> Ty {
        let params = self.prog.ty(t).params.clone();
        if params.is_empty() {
            Ty::Named(t)
        } else {
            self.prog
                .app(t, params.into_iter().map(Ty::Param).collect())
        }
    }

    /// E0422: a struct or enum that holds itself inline, directly or
    /// through other structs, enums, unions, tuples and generic structs.
    /// Each cycle is reported once, at the first type on it that the
    /// search starts from.
    fn check_infinite_types(&mut self, endless: &BTreeSet<TypeId>) {
        let mut reported: BTreeSet<BTreeSet<Ty>> = BTreeSet::new();
        for i in 0..self.prog.types.len() {
            let t = TypeId(i as u32);
            let td = self.prog.ty(t);
            let start = (td.kind == TypeKind::Struct && !td.class && td.variant_of.is_none())
                || td.kind == TypeKind::Enum;
            if !start || endless.contains(&t) {
                continue;
            }
            let start = self.generic_self(t);
            let mut path = Vec::new();
            let mut seen = BTreeSet::new();
            if !self.inline_cycle(start, start, endless, &mut path, &mut seen) {
                continue;
            }
            let parts: BTreeSet<Ty> = path.iter().map(|s| s.part).collect();
            if !reported.insert(parts) {
                continue;
            }
            self.report_infinite(start, &path);
        }
    }

    /// Whether `cur`'s inline parts reach `start`; `path` then holds the
    /// fields from `start` to it.
    fn inline_cycle(
        &mut self,
        cur: Ty,
        start: Ty,
        endless: &BTreeSet<TypeId>,
        path: &mut Vec<Step>,
        seen: &mut BTreeSet<Ty>,
    ) -> bool {
        if path.len() > MAX_PATH {
            return false;
        }
        for (field, span, fty) in self.inline_fields(cur, endless) {
            let mut parts = Vec::new();
            self.inline_parts(fty, &mut parts);
            for part in parts {
                path.push(Step {
                    field: field.clone(),
                    span,
                    part,
                });
                if part == start {
                    return true;
                }
                if seen.insert(part) && self.inline_cycle(part, start, endless, path, seen) {
                    return true;
                }
                path.pop();
            }
        }
        false
    }

    /// The fields a struct-like type is laid out from, with their types as
    /// this instance has them: a struct's own, an enum's variants'.
    fn inline_fields(&mut self, ty: Ty, endless: &BTreeSet<TypeId>) -> Vec<(String, Span, Ty)> {
        let Some((t, args)) = self.prog.head(ty) else {
            return Vec::new();
        };
        if endless.contains(&t) {
            return Vec::new();
        }
        let td = self.prog.ty(t);
        let holders: Vec<TypeId> = if td.kind == TypeKind::Enum {
            td.variants.clone()
        } else {
            vec![t]
        };
        let map: BTreeMap<ParamId, Ty> = td.params.iter().copied().zip(args).collect();
        let owner = self.prog.ty_name(ty);
        let mut out = Vec::new();
        for h in holders {
            let hd = self.prog.ty(h);
            let name = if h == t {
                owner.clone()
            } else {
                hd.name.clone()
            };
            let fields: Vec<(String, Span, Ty)> = hd
                .fields
                .iter()
                .map(|f| (f.name.clone(), f.span, f.ty))
                .collect();
            for (fname, span, fty) in fields {
                let fty = self.prog.subst(fty, &map);
                let label = format!("{name}.{fname} : {}", self.prog.ty_name(fty));
                out.push((label, span, fty));
            }
        }
        out
    }

    /// The struct-like types a value of `ty` is stored as inline: a struct
    /// (not a class) or enum, or a generic struct's instance, also as a
    /// union's member. Classes, interface values, procs, `Array`, `Shared`
    /// and the other primitives keep what they hold elsewhere.
    fn inline_parts(&self, ty: Ty, out: &mut Vec<Ty>) {
        match ty {
            Ty::Named(_) | Ty::App(_) => {
                let Some((t, _)) = self.prog.head(ty) else {
                    return;
                };
                let td = self.prog.ty(t);
                if (td.kind == TypeKind::Struct && !td.class) || td.kind == TypeKind::Enum {
                    out.push(ty);
                }
            }
            Ty::Union(u) => {
                for m in &self.prog.unions[u.0 as usize] {
                    self.inline_parts(*m, out);
                }
            }
            _ => {}
        }
    }

    fn report_infinite(&mut self, start: Ty, path: &[Step]) {
        let name = self.prog.ty_name(start);
        let (t, _) = self.prog.head(start).expect("a named type");
        let is_enum = self.prog.ty(t).kind == TypeKind::Enum;
        let through: Vec<String> = path[..path.len() - 1]
            .iter()
            .map(|s| format!("`{}`", self.prog.ty_name(s.part)))
            .collect();
        let msg = if through.is_empty() {
            format!("`{name}` holds itself, so its size would be infinite")
        } else {
            format!(
                "`{name}` holds itself through {}, so its size would be infinite",
                through.join(" and ")
            )
        };
        let cycle: Vec<String> = path
            .iter()
            .map(|s| format!("`{}` holds `{}`", s.field, self.prog.ty_name(s.part)))
            .collect();
        let help = if is_enum {
            format!(
                "put it on the heap: hold a `Box({name})` (one value) or an `Array({name})` (any number); an enum's data is stored inline"
            )
        } else {
            format!(
                "put it on the heap: hold a `Box({name})` (one value) or an `Array({name})` (any number), or make `{name}` a class (its objects live on the heap, so it may hold `{name}?`)"
            )
        };
        let mut d = Diagnostic::new(&E0422, msg)
            .at(path[0].span)
            .label(format!("stored inline in `{name}`"))
            .note(format!("the cycle: {}", cycle.join(", then ")));
        for s in &path[1..] {
            d = d.secondary(s.span, format!("`{}` holds it here", s.field));
        }
        self.err(d.help(help));
    }
}

/// The largest a value type may be, in bytes (E0516): 2 GiB. A value lives
/// on the stack or inline in another value, and no stack holds more.
pub const MAX_VALUE_SIZE: u64 = 1 << 31;

/// How many types deep [`Checker::size_align`] looks before giving up
/// (only types that grow without end, already E0423, get that deep).
const MAX_SIZE_DEPTH: usize = 256;

/// Sizes worked out so far: `None` while a type is being sized (it holds
/// itself, E0422) or when it can't be (a parameter, an error).
type SizeMemo = BTreeMap<Ty, Option<(u64, u64)>>;

impl<'a> Checker<'a> {
    /// E0516 for each struct or enum variant (not generic, not a class)
    /// whose fields add up to over [`MAX_VALUE_SIZE`] when none of them is
    /// over it alone (that one is reported where its type is written).
    fn check_struct_sizes(&mut self, endless: &BTreeSet<TypeId>) {
        let mut memo = SizeMemo::new();
        for i in 0..self.prog.types.len() {
            let t = TypeId(i as u32);
            let td = self.prog.ty(t);
            if td.kind != TypeKind::Struct
                || td.class
                || !td.params.is_empty()
                || endless.contains(&t)
                || td
                    .variant_of
                    .is_some_and(|(e, _)| !self.prog.ty(e).params.is_empty())
            {
                continue;
            }
            let (name, span) = (td.name.clone(), td.span);
            let fields: Vec<Ty> = td.fields.iter().map(|f| f.ty).collect();
            let Some(size) = self.too_big(Ty::Named(t), &mut memo) else {
                continue;
            };
            if fields.iter().any(|f| self.too_big(*f, &mut memo).is_some()) {
                continue;
            }
            let d = Diagnostic::new(
                &E0516,
                format!(
                    "`{name}` would be {}, over the 2 GiB a value may be",
                    show_bytes(size)
                ),
            )
            .at(span)
            .label("its fields add up to more than 2 GiB")
            .note("a value lives on the stack or inside another value, and no stack holds more than 2 GiB")
            .help(format!(
                "keep the big parts on the heap: an `Array` of their elements, a `Box(...)` of one, or make `{name}` a class"
            ));
            self.err(d);
        }
    }

    /// E0516 for each type written so far ([`Checker::pending_sizes`])
    /// that is over [`MAX_VALUE_SIZE`] when none of its type arguments or
    /// members is (those are reported where they're written).
    pub(crate) fn check_value_sizes(&mut self) {
        let pending = std::mem::take(&mut self.pending_sizes);
        if pending.is_empty() {
            return;
        }
        let mut memo = SizeMemo::new();
        let mut reported: BTreeSet<Span> = BTreeSet::new();
        for (ty, span) in pending {
            if reported.contains(&span) {
                continue;
            }
            let Some(size) = self.too_big(ty, &mut memo) else {
                continue;
            };
            let args = self.prog.head(ty).map(|(_, a)| a).unwrap_or_default();
            if args.iter().any(|a| self.too_big(*a, &mut memo).is_some()) {
                continue;
            }
            reported.insert(span);
            let name = self.prog.ty_name(ty);
            let shown = if name.chars().count() > 100 {
                format!("{}...", name.chars().take(80).collect::<String>())
            } else {
                name
            };
            let is_static = self.prog.static_array_parts(ty).is_some();
            let help = if is_static {
                "keep the elements on the heap: an `Array` of them, or an `Array` of smaller `StaticArray`s"
            } else {
                "keep the big parts on the heap: an `Array` of their elements, or a `Box(...)` of one"
            };
            let d = Diagnostic::new(
                &E0516,
                format!(
                    "`{shown}` would be {}, over the 2 GiB a value may be",
                    show_bytes(size)
                ),
            )
            .at(span)
            .label("a value type over 2 GiB")
            .note("a value lives on the stack or inside another value (an `Array`'s elements too), and no stack holds more than 2 GiB")
            .help(help);
            self.err(d);
        }
    }

    /// The size of `ty` when it's a value type over [`MAX_VALUE_SIZE`].
    fn too_big(&mut self, ty: Ty, memo: &mut SizeMemo) -> Option<u64> {
        self.size_align(ty, memo, 0)
            .map(|(s, _)| s)
            .filter(|s| *s > MAX_VALUE_SIZE)
    }

    /// Size and alignment of a value of `ty` as the backend lays it out on
    /// a 64-bit target (`rain_mir::layout::size_align`), saturating at
    /// `u64::MAX`. `None` for a type with parameters or errors in it, or
    /// one that holds itself.
    fn size_align(&mut self, ty: Ty, memo: &mut SizeMemo, depth: usize) -> Option<(u64, u64)> {
        if depth > MAX_SIZE_DEPTH {
            return None;
        }
        if let Some(known) = memo.get(&ty) {
            return *known;
        }
        memo.insert(ty, None);
        let found = self.size_align_uncached(ty, memo, depth);
        memo.insert(ty, found);
        found
    }

    fn size_align_uncached(
        &mut self,
        ty: Ty,
        memo: &mut SizeMemo,
        depth: usize,
    ) -> Option<(u64, u64)> {
        const PTR: (u64, u64) = (8, 8);
        const FAT: (u64, u64) = (16, 8);
        match ty {
            Ty::Named(_) | Ty::App(_) => {
                let (t, args) = self.prog.head(ty)?;
                let td = self.prog.ty(t);
                match td.kind {
                    TypeKind::Primitive(p) => Some(match p {
                        Prim::Int32 | Prim::Char | Prim::UInt32 | Prim::Float32 => (4, 4),
                        Prim::Int64 | Prim::Float64 | Prim::UInt64 => (8, 8),
                        Prim::Int8 | Prim::UInt8 | Prim::Bool => (1, 1),
                        Prim::Int16 | Prim::UInt16 => (2, 2),
                        Prim::Nil | Prim::Void | Prim::Scheduler | Prim::Net | Prim::Os => (0, 1),
                        Prim::String | Prim::Array => (24, 8),
                        Prim::Shared
                        | Prim::Weak
                        | Prim::Arena
                        | Prim::Fiber
                        | Prim::Scope
                        | Prim::Lock
                        | Prim::Pointer => PTR,
                        Prim::Atomic => match args.first() {
                            Some(a) if self.prog.prim_of(*a) == Some(Prim::Bool) => (1, 1),
                            Some(a) => self.size_align(*a, memo, depth + 1)?,
                            None => return None,
                        },
                        Prim::StaticArray => {
                            let (e, n) = (args.first()?, args.get(1)?);
                            let Ty::Int(n) = n else { return None };
                            let (size, align) = self.size_align(*e, memo, depth + 1)?;
                            (size.saturating_mul(*n as u64), align)
                        }
                    }),
                    TypeKind::Struct if td.is_abstract => Some(FAT),
                    TypeKind::Struct if td.class => Some(PTR),
                    TypeKind::Struct => {
                        let fields = self.instance_fields(ty)?;
                        self.fields_size_align(&fields, memo, depth)
                    }
                    TypeKind::Module => Some(FAT),
                    TypeKind::Enum => {
                        let variants = td.variants.clone();
                        let map: BTreeMap<ParamId, Ty> =
                            td.params.iter().copied().zip(args).collect();
                        let mut words = 0u64;
                        for v in variants {
                            let fields: Vec<Ty> =
                                self.prog.ty(v).fields.iter().map(|f| f.ty).collect();
                            let fields: Vec<Ty> = fields
                                .into_iter()
                                .map(|f| self.prog.subst(f, &map))
                                .collect();
                            let size = self.fields_size_align(&fields, memo, depth)?.0;
                            words = words.max(size.div_ceil(8));
                        }
                        Some((words.saturating_mul(8).saturating_add(8), 8))
                    }
                    TypeKind::Lib | TypeKind::Unsupported => None,
                }
            }
            Ty::Union(_) => {
                let mut words = 0u64;
                for m in self.prog.union_members(ty) {
                    words = words.max(self.size_align(m, memo, depth + 1)?.0.div_ceil(8));
                }
                Some((words.saturating_mul(8).saturating_add(8), 8))
            }
            Ty::Proc(_) => Some(FAT),
            Ty::Param(_) | Ty::Error | Ty::Never | Ty::Int(_) => None,
        }
    }

    /// A struct's (or its instance's) fields, as this instance has them.
    fn instance_fields(&mut self, ty: Ty) -> Option<Vec<Ty>> {
        let (t, args) = self.prog.head(ty)?;
        let td = self.prog.ty(t);
        let map: BTreeMap<ParamId, Ty> = td.params.iter().copied().zip(args).collect();
        let fields: Vec<Ty> = td.fields.iter().map(|f| f.ty).collect();
        Some(
            fields
                .into_iter()
                .map(|f| self.prog.subst(f, &map))
                .collect(),
        )
    }

    /// Fields laid out in order, each at a multiple of its alignment, as
    /// `rain_mir::layout::body_size_align` does (without the "alive" byte
    /// of a value with `finalize`).
    fn fields_size_align(
        &mut self,
        fields: &[Ty],
        memo: &mut SizeMemo,
        depth: usize,
    ) -> Option<(u64, u64)> {
        let (mut size, mut align) = (0u64, 1u64);
        for f in fields {
            let (sz, a) = self.size_align(*f, memo, depth + 1)?;
            size = round_up(size, a).saturating_add(sz);
            align = align.max(a);
        }
        Some((round_up(size, align), align))
    }
}

/// `x` rounded up to a multiple of `a`, saturating.
fn round_up(x: u64, a: u64) -> u64 {
    x.checked_next_multiple_of(a.max(1)).unwrap_or(u64::MAX)
}

/// A size in bytes for messages: `4,294,967,296 bytes`, or "more bytes
/// than 64 bits count" when the size saturated.
fn show_bytes(n: u64) -> String {
    if n == u64::MAX {
        return "more bytes than a 64-bit size can count".to_string();
    }
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    format!("{out} bytes")
}

/// Whether `to` is reachable from `from` along `edges` (or is `from`).
fn reaches(edges: &BTreeMap<Node, Vec<(Node, bool, Span, Ty)>>, from: Node, to: Node) -> bool {
    let mut seen = BTreeSet::new();
    let mut work = vec![from];
    while let Some(n) = work.pop() {
        if n == to {
            return true;
        }
        if !seen.insert(n) {
            continue;
        }
        if let Some(outs) = edges.get(&n) {
            work.extend(outs.iter().map(|(m, ..)| *m));
        }
    }
    false
}
