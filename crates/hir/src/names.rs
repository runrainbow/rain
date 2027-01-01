//! Which declaration each type name in the source means, for renaming a
//! type (docs/edit.md): recorded while the checker resolves names, only
//! when [`crate::check_with_names`] asks for it.

use crate::TypeId;
use crate::collect::{Checker, Item, Scope};
use rain_diagnostics::Span;

/// Every type name a check resolved, and what's declared.
#[derive(Clone, Debug, Default)]
pub struct Names {
    /// Names as written, each once, in source order.
    pub uses: Vec<NameUse>,
    /// What every namespace declares: types, aliases and constants.
    pub declared: Vec<Declared>,
}

/// A name in the source: one segment of a path (`Point` in `Geo::Point`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameUse {
    /// The name.
    pub at: Span,
    /// The name in the declaration it means (a reopened type's first
    /// declaration); `None` for a drop's namespace.
    pub to: Option<Span>,
    /// The drop it's written in.
    pub drop: usize,
    /// The namespace it's looked up from, as a prefix: `""`, `"Geo::"`.
    pub scope: String,
    /// The first segment of its path: found by looking outward from
    /// `scope` (after `::`, in the drop's top level). The others are looked
    /// up in the segment before.
    pub first: bool,
    /// It declares the type (or declares it again).
    pub declares: bool,
}

/// What a declared name is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclaredKind {
    /// A struct, class, module, enum or lib.
    Type,
    /// A member of an enum.
    Variant,
    /// An alias of a type.
    Alias,
    /// A constant.
    Const,
}

/// A name a namespace declares.
#[derive(Clone, Debug)]
pub struct Declared {
    /// The name in its (first) declaration.
    pub at: Span,
    /// The name, without its namespace.
    pub name: String,
    /// Its namespace as a prefix: `""`, `"Geo::"`.
    pub scope: String,
    /// The drop that declares it.
    pub drop: usize,
    /// What it is.
    pub kind: DeclaredKind,
}

/// What [`Checker`] records while it checks.
#[derive(Default)]
pub(crate) struct Recorder {
    uses: Vec<NameUse>,
    /// Names of a drop's main type that stand for the drop
    /// (`Log::Severity`, `Log.setup`): they mean the drop's namespace,
    /// whatever its main type is called.
    through_drop: Vec<Span>,
}

impl Checker<'_> {
    /// Records that the name at `at`, written in `scope`, means `item`.
    pub(crate) fn saw(&mut self, at: Span, item: Item, scope: Scope, first: bool) {
        if self.recorder.is_none() {
            return;
        }
        let to = self.declared_at(item);
        self.saw_span(at, to, scope, first, false);
    }

    /// Records that a declaration of `item` names it at `at`.
    pub(crate) fn saw_declared(&mut self, at: Span, item: Item, scope: Scope) {
        if self.recorder.is_none() {
            return;
        }
        let to = self.declared_at(item);
        self.saw_span(at, to, scope, true, true);
    }

    /// [`Self::saw`], for a type parameter or whatever is declared at `to`.
    pub(crate) fn saw_span(
        &mut self,
        at: Span,
        to: Option<Span>,
        scope: Scope,
        first: bool,
        declares: bool,
    ) {
        if let Some(r) = &mut self.recorder {
            r.uses.push(NameUse {
                at,
                to,
                drop: scope.drop,
                scope: self.ns[scope.ns.0 as usize].prefix.clone(),
                first,
                declares,
            });
        }
    }

    /// Records that the main type's name at `at` reaches what its drop
    /// declares, not the type.
    pub(crate) fn saw_through_drop(&mut self, at: Span) {
        if let Some(r) = &mut self.recorder {
            r.through_drop.push(at);
        }
    }

    /// How many names are recorded, for [`Self::forget_names`].
    pub(crate) fn names_mark(&self) -> usize {
        self.recorder.as_ref().map_or(0, |r| r.uses.len())
    }

    /// Forgets the names recorded since `mark`: what was tried didn't hold.
    pub(crate) fn forget_names(&mut self, mark: usize) {
        if let Some(r) = &mut self.recorder {
            r.uses.truncate(mark);
        }
    }

    /// Whether type `t` itself (not the drop it's the main type of)
    /// declares `name`.
    pub(crate) fn declares_itself(&self, t: TypeId, name: &str) -> bool {
        self.ns[self.type_ns[t.0 as usize].0 as usize]
            .entries
            .contains_key(name)
    }

    fn declared_at(&self, item: Item) -> Option<Span> {
        match item {
            Item::Type(t) => Some(self.prog.ty(t).span),
            Item::Alias(a) => Some(self.aliases[a].name),
            Item::Const(c) => Some(self.prog.consts[c.0 as usize].span),
            Item::Drop(_) => None,
        }
    }

    /// The names recorded, and everything declared.
    pub(crate) fn take_names(&mut self) -> Names {
        let Some(mut r) = self.recorder.take() else {
            return Names::default();
        };
        let key = |s: &Span| (s.file, s.start, s.end);
        let through: std::collections::BTreeSet<_> = r.through_drop.iter().map(key).collect();
        for u in &mut r.uses {
            if through.contains(&key(&u.at)) {
                u.to = None;
            }
        }
        r.uses.sort_by_key(|u| key(&u.at));
        r.uses.dedup();
        let mut declared = Vec::new();
        for ns in &self.ns {
            for (name, e) in &ns.entries {
                let Some(at) = self.declared_at(e.item) else {
                    continue;
                };
                let kind = match e.item {
                    Item::Type(t) if self.prog.ty(t).variant_of.is_some() => DeclaredKind::Variant,
                    Item::Type(_) => DeclaredKind::Type,
                    Item::Alias(_) => DeclaredKind::Alias,
                    _ => DeclaredKind::Const,
                };
                declared.push(Declared {
                    at,
                    name: name.clone(),
                    scope: ns.prefix.clone(),
                    drop: ns.drop,
                    kind,
                });
            }
        }
        Names {
            uses: r.uses,
            declared,
        }
    }
}
