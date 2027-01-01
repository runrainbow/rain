//! Collecting declarations into namespaces, name lookup, and resolving
//! signatures.

use crate::program::*;
use crate::{Input, InputFile};
use rain_diagnostics::codes::{
    E0002, E0216, E0402, E0405, E0406, E0407, E0410, E0412, E0413, E0418, E0504, E0506, E0507,
    E0509, E0512, E0513, E0601, E0603, E0605, E0607, E0903, E0905, E0909, L0008,
};
use rain_diagnostics::suggest::closest;
use rain_diagnostics::{Applicability, Diagnostic, FileId, Span};
use rain_syntax::ast::{self, ExprKind as AK};
use std::collections::BTreeMap;

/// Index of a namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NsId(pub u32);

/// Something a name can refer to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Type(TypeId),
    Const(ConstId),
    Alias(usize),
    /// A required drop's namespace.
    Drop(usize),
}

pub(crate) struct Entry {
    pub item: Item,
    /// Files (indices within the drop) that declare it.
    pub files: Vec<usize>,
    pub private: bool,
}

pub(crate) struct Ns {
    pub parent: Option<NsId>,
    pub drop: usize,
    /// Prefix for full names: `""` at a drop's root, `"Geometry::"` inside a module.
    pub prefix: String,
    pub entries: BTreeMap<String, Entry>,
    /// Top-level functions (only used at a drop's root).
    pub funcs: BTreeMap<String, Vec<FuncId>>,
}

/// Where code is: its namespace, drop and file.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Scope {
    pub ns: NsId,
    pub drop: usize,
    pub file: usize,
    /// The type whose body this is in, if any.
    pub owner: Option<TypeId>,
}

/// Generic parameter names in scope, innermost last.
pub type GenericEnv = Vec<(String, ParamId)>;

pub(crate) struct PendingFn {
    pub id: FuncId,
    pub scope: Scope,
    /// The whole definition, `def` through `end`.
    pub span: Span,
    /// The name in the definition: where to find the syntax again after a
    /// [`crate::Session`] resumes.
    pub name: Span,
    /// Written by a derive (its syntax is in `derived_defs`).
    pub derived: bool,
}

/// A function's syntax: in a source file, or written by a derive.
#[derive(Clone)]
pub(crate) enum DefRef<'a> {
    Source(&'a ast::Def),
    /// The checker's state owns it, so it goes when the session does.
    /// It was leaked before (`Box::leak`), once for every derived method
    /// at every check: `rain dev` makes a new session at each full build,
    /// so it grew by ~24 MB a build on a large web app.
    Derived(std::rc::Rc<ast::Def>),
}

impl std::ops::Deref for DefRef<'_> {
    type Target = ast::Def;
    fn deref(&self) -> &ast::Def {
        match self {
            DefRef::Source(d) => d,
            DefRef::Derived(d) => d,
        }
    }
}

pub(crate) struct AliasDef {
    /// Its name in the declaration.
    pub name: Span,
    pub ty: std::rc::Rc<ast::Type>,
    pub scope: Scope,
    pub resolved: Option<Ty>,
    pub resolving: bool,
    /// The module or drop namespace it names (`alias Objects = ShelfObjects`,
    /// SPEC §3, Q25a), once resolved; then it isn't a type.
    pub target: Option<Item>,
}

/// Return-type inference state of private methods without a return type.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetState {
    Known,
    Pending,
    InProgress,
}

/// Result of looking up a name.
pub(crate) enum Lookup {
    Found(Item),
    /// Defined in this drop, in a file that isn't required directly.
    NotRequired {
        file: usize,
    },
    /// A dependency's namespace that this file doesn't require.
    DropNotRequired(usize),
    NotFound,
}

/// A test block waiting to be checked: its name, span, body and scope,
/// what kind of test it is, and a property's or fuzz test's inputs.
pub(crate) type PendingTest<'a> = (
    &'a str,
    Span,
    &'a [ast::Expr],
    Scope,
    ast::TestKind,
    &'a [ast::Param],
);

pub(crate) struct Checker<'a> {
    pub input: &'a Input<'a>,
    pub prog: Program,
    pub diags: Vec<Diagnostic>,
    pub ns: Vec<Ns>,
    pub roots: Vec<NsId>,
    pub type_ns: Vec<NsId>,
    pub core: Option<usize>,
    pub pending_fns: Vec<PendingFn>,
    /// Each pending function's syntax, once known (`pending_def`).
    pub pending_defs: Vec<Option<DefRef<'a>>>,
    /// C functions from `lib` blocks, with their declarations.
    pub pending_funs: Vec<(FuncId, &'a ast::Fun, Scope)>,
    /// `@[Export]` functions, checked once signatures are known: the
    /// function, its C name and the annotation's span.
    pub pending_exports: Vec<(FuncId, String, Span)>,
    pub pending_fields: Vec<(TypeId, &'a ast::Field, Scope)>,
    pub pending_field_defaults: Vec<(TypeId, usize, &'a ast::Field, Scope)>,
    /// Functions whose bodies have been checked (or are being checked).
    pub done_fns: Vec<FuncId>,
    pub pending_consts: Vec<(ConstId, &'a ast::Expr, Scope)>,
    /// The hidden constant for each distinct regex literal of a drop:
    /// `(drop, source, flags)`.
    pub regex_consts: BTreeMap<(usize, String, String), ConstId>,
    pub aliases: Vec<AliasDef>,
    pub main_stmts: Vec<(&'a ast::Expr, Scope)>,
    /// `test` blocks: name, block span, body.
    pub pending_tests: Vec<PendingTest<'a>>,
    /// Indexed by FuncId: whether the return type is known yet.
    pub ret_state: Vec<RetState>,
    /// Indexed by FuncId: index into `pending_fns`, for bodies.
    pub fn_source: Vec<Option<usize>>,
    /// Indexed by ConstId: checked yet / being checked.
    pub const_state: Vec<RetState>,
    /// Generic parameters whose constraints are still to resolve, with the
    /// generic names in scope there.
    pub pending_params: Vec<(ParamId, &'a [ast::Type], Scope, GenericEnv)>,
    /// Enum variants' payload fields still to resolve.
    pub pending_variant_fields: Vec<(TypeId, &'a ast::Param, Scope)>,
    /// Interfaces used as value types, checked once their methods'
    /// signatures are known (E0509).
    pub pending_dyn: Vec<(TypeId, Span)>,
    /// Concrete generic types as written (`StaticArray(T, N)`, a generic
    /// struct's instance, a tuple), checked against the largest value size
    /// once every field is known (E0516).
    pub pending_sizes: Vec<(Ty, Span)>,
    /// `include`s still to resolve.
    pub pending_includes: Vec<(TypeId, &'a ast::Type, Scope)>,
    /// Each class's parent (`class Circle < Shape`), resolved with the
    /// includes.
    pub pending_parents: Vec<(TypeId, &'a ast::Type, Scope)>,
    /// `@[Derive(...)]` on a type: its methods are generated once fields and
    /// copy-ness are known.
    pub pending_derives: Vec<(TypeId, &'a ast::Annotation, Scope)>,
    /// Enums that may get generated `to_s` and `inspect` (their members'
    /// names), with the scope of their body.
    pub pending_enum_names: Vec<(TypeId, Scope)>,
    /// `delegate size, empty?, to: @items`: generated once signatures are
    /// known.
    pub pending_delegates: Vec<(TypeId, &'a Vec<ast::Name>, &'a ast::Expr, Scope)>,
    /// Generic parameter names in scope for `resolve_ty`.
    pub generic_env: Vec<(String, ParamId)>,
    /// While a method's body is checked: what it requires of its owner's
    /// parameters ([`Program::requires`]).
    pub requiring: Vec<(ParamId, ParamId)>,
    /// Each resolved parent: the class and where it's written.
    pub parent_spans: Vec<(TypeId, Span)>,
    /// Each resolved `include`: the type, the interface, where it's written.
    pub include_spans: Vec<(TypeId, Ty, Span)>,
    /// Private methods that yield without a declared block type: it comes
    /// from their first `yield`.
    pub infer_block: std::collections::BTreeSet<FuncId>,
    /// Functions whose parameter defaults are checked.
    pub defaults_done: std::collections::BTreeSet<FuncId>,
    /// Methods derives wrote, and their syntax.
    pub derived_defs: BTreeMap<FuncId, std::rc::Rc<ast::Def>>,
    /// Field annotations (`@[Json::Field(key: "x")]`) and defaults as text,
    /// by type and field index, for the `Json` and `Yaml` derives.
    pub field_opts: BTreeMap<(TypeId, usize), FieldOpts>,
    /// Each type and the derives written on it, by name.
    pub serial_derives: std::collections::BTreeSet<(TypeId, String)>,
    /// Each field annotation: its type, its derive (`Json`, `Yaml`) and span,
    /// checked against the type's derives.
    pub field_anns: Vec<(TypeId, String, Span)>,
    /// Private methods whose return type comes from their body.
    pub inferred_ret: std::collections::BTreeSet<FuncId>,
    /// Whether bodies a [`crate::BodyCache`] says are unchanged are left
    /// out (or loaded); otherwise they're checked and only listed in
    /// [`Program::unchanged`] (`rain dev`'s sessions).
    pub leave_out: bool,
    /// Set by `saved_body` when the cache said the body it asked about
    /// is unchanged: the function made for it goes in
    /// [`Program::unchanged`].
    pub saw_unchanged: bool,
    /// Names for loading bodies saved in interface files.
    pub names: crate::codec::NameIndex,
    /// Each struct's and class's body scope, and its `invariant` clauses
    /// (SPEC §3, "Contracts"), for its hidden invariant method.
    pub type_scopes: BTreeMap<TypeId, Scope>,
    pub invariant_clauses: BTreeMap<TypeId, Vec<ast::Expr>>,
    /// What each type name means, when [`crate::check_with_names`] asks.
    pub recorder: Option<crate::names::Recorder>,
}

/// The name of a type's hidden invariant method: no call can name it.
pub(crate) const INVARIANT: &str = "(invariant)";

/// A checker's state without references to the syntax: what a
/// [`crate::Session`] keeps between edits.
#[derive(Default)]
pub(crate) struct State {
    pub prog: Program,
    pub ns: Vec<Ns>,
    pub roots: Vec<NsId>,
    pub type_ns: Vec<NsId>,
    pub core: Option<usize>,
    pub pending: Vec<PendingFn>,
    pub derived_defs: BTreeMap<FuncId, std::rc::Rc<ast::Def>>,
    pub done_fns: Vec<FuncId>,
    pub aliases: Vec<AliasDef>,
    pub ret_state: Vec<RetState>,
    pub fn_source: Vec<Option<usize>>,
    pub const_state: Vec<RetState>,
    pub infer_block: std::collections::BTreeSet<FuncId>,
    pub defaults_done: std::collections::BTreeSet<FuncId>,
    pub inferred_ret: std::collections::BTreeSet<FuncId>,
}

impl<'a> Checker<'a> {
    /// Ends a check, keeping what checking more needs.
    pub fn suspend(mut self) -> (State, Vec<Diagnostic>) {
        self.check_value_sizes();
        (
            State {
                prog: self.prog,
                ns: self.ns,
                roots: self.roots,
                type_ns: self.type_ns,
                core: self.core,
                pending: self.pending_fns,
                derived_defs: self.derived_defs,
                done_fns: self.done_fns,
                aliases: self.aliases,
                ret_state: self.ret_state,
                fn_source: self.fn_source,
                const_state: self.const_state,
                infer_block: self.infer_block,
                defaults_done: self.defaults_done,
                inferred_ret: self.inferred_ret,
            },
            self.diags,
        )
    }

    /// A checker for `input` (the same files as before) that goes on from
    /// `st`. Functions' syntax is found again when it's needed.
    pub fn resume(input: &'a Input<'a>, st: State) -> Checker<'a> {
        let mut ck = Checker::new(input);
        ck.pending_defs = vec![None; st.pending.len()];
        ck.pending_fns = st.pending;
        ck.prog = st.prog;
        ck.ns = st.ns;
        ck.roots = st.roots;
        ck.type_ns = st.type_ns;
        ck.core = st.core;
        ck.derived_defs = st.derived_defs;
        ck.done_fns = st.done_fns;
        ck.aliases = st.aliases;
        ck.ret_state = st.ret_state;
        ck.fn_source = st.fn_source;
        ck.const_state = st.const_state;
        ck.infer_block = st.infer_block;
        ck.defaults_done = st.defaults_done;
        ck.inferred_ret = st.inferred_ret;
        ck
    }

    /// Readies function `pending_fns[i]` to be checked again: its body is
    /// dropped, and its syntax found again in today's files.
    pub fn reset_body(&mut self, i: usize) {
        let id = self.pending_fns[i].id;
        self.prog.funcs[id.0 as usize].body = FuncBody::Missing;
        self.done_fns.retain(|f| *f != id);
        if self.inferred_ret.contains(&id) {
            self.ret_state[id.0 as usize] = RetState::Pending;
        }
        self.pending_defs[i] = None;
    }

    /// Checks the entry file's statements again as a new `main`; the old
    /// one is dropped.
    pub fn recheck_main(&mut self, old: FuncId, stmts: Vec<(&'a ast::Expr, Scope)>) {
        self.retire(old);
        self.prog.main = None;
        self.main_stmts = stmts;
        self.check_main(None);
    }

    /// Checks test `old` (named `name`, at `span`) again as a new function;
    /// its id.
    pub fn recheck_test(&mut self, old: FuncId, name: &str, span: Span) -> Option<FuncId> {
        let input = self.input;
        let (d, fi) = input.drops.iter().enumerate().find_map(|(d, drop)| {
            drop.files
                .iter()
                .position(|f| f.id == span.file)
                .map(|fi| (d, fi))
        })?;
        let item = input.drops[d].files[fi]
            .ast
            .items
            .iter()
            .find(|e| e.span.start == span.start && matches!(e.kind, AK::Test { .. }))?;
        let AK::Test {
            name: tname,
            body,
            kind,
            params,
            ..
        } = &item.kind
        else {
            return None;
        };
        if tname != name {
            return None;
        }
        self.retire(old);
        self.prog.tests.retain(|t| t.func != old);
        let scope = Scope {
            ns: self.roots[d],
            drop: d,
            file: fi,
            owner: None,
        };
        self.pending_tests
            .push((tname, item.span, body, scope, *kind, params));
        let before = self.prog.funcs.len();
        self.check_tests(None);
        (self.prog.funcs.len() > before).then_some(FuncId(before as u32))
    }

    /// Drops a function that was replaced: no body, no definition.
    fn retire(&mut self, id: FuncId) {
        self.prog.funcs[id.0 as usize].body = FuncBody::Missing;
        if let Some(s) = self.prog.def_spans.get_mut(id.0 as usize) {
            *s = None;
        }
    }
}

impl<'a> Checker<'a> {
    pub fn new(input: &'a Input<'a>) -> Checker<'a> {
        let core = input.drops.iter().position(|d| d.core);
        Checker {
            input,
            prog: Program {
                embeds: input.embeds.clone(),
                drops: input.drops.iter().map(|d| d.name.clone()).collect(),
                drop_files: input
                    .drops
                    .iter()
                    .map(|d| d.files.iter().map(|f| f.id).collect())
                    .collect(),
                drop_deps: input
                    .drops
                    .iter()
                    .map(|d| {
                        let mut deps: Vec<usize> = d
                            .files
                            .iter()
                            .flat_map(|f| f.drop_requires.iter().copied())
                            .collect();
                        deps.sort_unstable();
                        deps.dedup();
                        deps
                    })
                    .collect(),
                core_drop: core,
                namespaces: input.drops.iter().map(|d| d.namespace.clone()).collect(),
                main_drop: input.main_drop,
                contracts_dev_only: input
                    .drops
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.contracts_dev_only)
                    .map(|(i, _)| i)
                    .collect(),
                ..Program::default()
            },
            diags: Vec::new(),
            ns: Vec::new(),
            roots: Vec::new(),
            type_ns: Vec::new(),
            core,
            pending_fns: Vec::new(),
            pending_defs: Vec::new(),
            pending_funs: Vec::new(),
            pending_exports: Vec::new(),
            pending_fields: Vec::new(),
            pending_field_defaults: Vec::new(),
            done_fns: Vec::new(),
            pending_consts: Vec::new(),
            regex_consts: BTreeMap::new(),
            aliases: Vec::new(),
            main_stmts: Vec::new(),
            pending_tests: Vec::new(),
            ret_state: Vec::new(),
            fn_source: Vec::new(),
            const_state: Vec::new(),
            pending_params: Vec::new(),
            pending_includes: Vec::new(),
            parent_spans: Vec::new(),
            pending_delegates: Vec::new(),
            pending_derives: Vec::new(),
            pending_enum_names: Vec::new(),
            pending_parents: Vec::new(),
            pending_variant_fields: Vec::new(),
            pending_dyn: Vec::new(),
            pending_sizes: Vec::new(),
            generic_env: Vec::new(),
            requiring: Vec::new(),
            include_spans: Vec::new(),
            infer_block: Default::default(),
            defaults_done: Default::default(),
            derived_defs: BTreeMap::new(),
            field_opts: BTreeMap::new(),
            serial_derives: Default::default(),
            field_anns: Vec::new(),
            inferred_ret: Default::default(),
            leave_out: true,
            saw_unchanged: false,
            names: Default::default(),
            type_scopes: BTreeMap::new(),
            invariant_clauses: BTreeMap::new(),
            recorder: None,
        }
    }

    /// Function `pending_fns[i]`'s syntax; after a session resumed, found
    /// again in today's files by its name's position.
    pub fn pending_def(&mut self, i: usize) -> DefRef<'a> {
        if let Some(d) = &self.pending_defs[i] {
            return d.clone();
        }
        let p = &self.pending_fns[i];
        let found = if p.derived {
            DefRef::Derived(self.derived_defs[&p.id].clone())
        } else {
            let file = &self.input.drops[p.scope.drop].files[p.scope.file];
            DefRef::Source(
                find_def(&file.ast.items, p.name.start)
                    .expect("a resumed function's definition is where its name is"),
            )
        };
        self.pending_defs[i] = Some(found.clone());
        found
    }

    /// The `end` keyword that closes the construct spanning `span`, or the
    /// whole span if it doesn't end with one.
    pub fn end_keyword(&self, span: Span) -> Span {
        let text = &self.input.map.file(span.file).text;
        let end = span.end as usize;
        if end >= 3 && text.get(end - 3..end) == Some("end") {
            Span::new(span.file, end - 3, end)
        } else {
            span
        }
    }

    pub fn finish(mut self) -> (Program, Vec<Diagnostic>) {
        self.check_value_sizes();
        (self.prog, self.diags)
    }

    pub fn err(&mut self, d: Diagnostic) {
        self.diags.push(d);
    }

    pub fn file_id(&self, scope: Scope) -> FileId {
        self.input.drops[scope.drop].files[scope.file].id
    }

    fn input_file(&self, scope: Scope) -> &'a InputFile<'a> {
        &self.input.drops[scope.drop].files[scope.file]
    }

    fn new_ns(&mut self, parent: Option<NsId>, drop: usize, prefix: String) -> NsId {
        let id = NsId(self.ns.len() as u32);
        self.ns.push(Ns {
            parent,
            drop,
            prefix,
            entries: BTreeMap::new(),
            funcs: BTreeMap::new(),
        });
        id
    }

    pub fn new_func(&mut self, f: FuncDef, known_ret: bool) -> FuncId {
        let id = FuncId(self.prog.funcs.len() as u32);
        self.prog.funcs.push(f);
        if !known_ret {
            self.inferred_ret.insert(id);
        }
        self.ret_state.push(if known_ret {
            RetState::Known
        } else {
            RetState::Pending
        });
        self.fn_source.push(None);
        id
    }

    fn new_type(
        &mut self,
        name: String,
        kind: TypeKind,
        drop: usize,
        span: Span,
        ns: NsId,
    ) -> TypeId {
        let id = TypeId(self.prog.types.len() as u32);
        self.prog.types.push(TypeDef {
            name,
            kind,
            fields: Vec::new(),
            methods: BTreeMap::new(),
            class_methods: BTreeMap::new(),
            private_new: false,
            new_drop: false,
            private: false,
            params: Vec::new(),
            self_param: None,
            includes: Vec::new(),
            variants: Vec::new(),
            variant_of: None,
            is_copy: false,
            class: false,
            is_abstract: false,
            c_struct: false,
            parent: None,
            drop,
            span,
        });
        self.type_ns.push(ns);
        id
    }

    fn new_param(&mut self, name: &str, span: Span) -> ParamId {
        let id = ParamId(self.prog.params.len() as u32);
        self.prog.params.push(GenericParam {
            name: name.to_string(),
            constraints: Vec::new(),
            int: false,
            span,
        });
        id
    }

    /// A declared generic parameter: an integer one when it's written
    /// `N : Int64` (SPEC §5), whose constraints aren't interfaces.
    fn new_type_param(&mut self, tp: &ast::TypeParam) -> ParamId {
        let p = self.new_param(&tp.name.text, tp.name.span);
        self.prog.params[p.0 as usize].int = tp.constraints.iter().any(is_int64);
        p
    }

    /// The generic names a type's body sees: an interface's `Self`, then
    /// its parameters.
    pub fn type_env(&self, t: TypeId) -> Vec<(String, ParamId)> {
        let td = self.prog.ty(t);
        td.self_param
            .iter()
            .chain(td.params.iter())
            .map(|p| (self.prog.params[p.0 as usize].name.clone(), *p))
            .collect()
    }

    /// The generic names a function's signature and body see.
    pub fn func_env(&self, f: FuncId) -> Vec<(String, ParamId)> {
        self.prog
            .generic_params(f)
            .into_iter()
            .map(|p| (self.prog.params[p.0 as usize].name.clone(), p))
            .collect()
    }

    /// The type `self` has in a type's instance methods: the type itself,
    /// a generic struct applied to its own parameters (`Box(T)`), or an
    /// interface's `Self`.
    pub fn self_type(&mut self, t: TypeId) -> Ty {
        let td = self.prog.ty(t);
        if let Some(s) = td.self_param {
            return Ty::Param(s);
        }
        if td.params.is_empty() {
            return Ty::Named(t);
        }
        let args = td.params.iter().map(|p| Ty::Param(*p)).collect();
        self.prog.app(t, args)
    }

    /// The interfaces a type includes (for a generic instance, with its
    /// arguments substituted), or a parameter's constraints.
    pub fn interfaces_of(&mut self, ty: Ty) -> Vec<Ty> {
        match ty {
            Ty::Param(p) => {
                let mut cs = self.prog.params[p.0 as usize].constraints.clone();
                // What the method being checked requires of its owner's
                // parameter.
                for (o, r) in &self.requiring {
                    if *o == p {
                        cs.extend(self.prog.params[r.0 as usize].constraints.iter().copied());
                    }
                }
                cs
            }
            _ => {
                let Some((t, args)) = self.prog.head(ty) else {
                    return Vec::new();
                };
                let map: BTreeMap<ParamId, Ty> =
                    self.prog.ty(t).params.iter().copied().zip(args).collect();
                let incs = self.prog.ty(t).includes.clone();
                incs.into_iter().map(|i| self.prog.subst(i, &map)).collect()
            }
        }
    }

    /// Whether `ty` includes interface `iface` (or, for a parameter, is
    /// constrained by it).
    pub fn satisfies(&mut self, ty: Ty, iface: Ty) -> bool {
        matches!(ty, Ty::Error)
            // An interface value has its interface's methods.
            || (ty == iface && self.prog.interface_of(ty).is_some())
            || self.interfaces_of(ty).contains(&iface)
            || self.conforms(ty, iface, 0)
            || self.union_satisfies(ty, iface)
    }

    /// A union is `Clone`, `Equatable`, `Hashable` or `Inspectable` when
    /// every member is: the operation runs on the member it holds (SPEC §5,
    /// decided 2026-10-30). Other interfaces stay strict.
    pub fn union_satisfies(&mut self, ty: Ty, iface: Ty) -> bool {
        if !matches!(ty, Ty::Union(_)) || !self.union_interface(iface) {
            return false;
        }
        self.prog
            .union_members(ty)
            .into_iter()
            .all(|m| self.satisfies(m, iface))
    }

    /// Whether `iface` is one of the core interfaces a union can have
    /// (`Clone`, `Equatable`, `Hashable`, `Inspectable`).
    pub fn union_interface(&self, iface: Ty) -> bool {
        let Ty::Named(id) = iface else {
            return false;
        };
        let td = self.prog.ty(id);
        Some(td.drop) == self.core
            && td.kind == TypeKind::Module
            && matches!(
                td.name.as_str(),
                "Clone" | "Equatable" | "Hashable" | "Inspectable"
            )
    }

    /// Whether an instance of a generic type has the interface's methods
    /// itself, with what they require of its arguments met: `Array(Path)`
    /// is `Inspectable` because `Array#inspect` needs only `T :
    /// Inspectable` (SPEC §5, method requirements).
    fn conforms(&mut self, ty: Ty, iface: Ty, depth: usize) -> bool {
        if depth > 8 {
            return false;
        }
        let (Some((t, args)), Some((it, _))) = (self.prog.head(ty), self.prog.head(iface)) else {
            return false;
        };
        let td = self.prog.ty(t);
        if td.params.is_empty() || self.prog.ty(it).kind != TypeKind::Module {
            return false;
        }
        let map: BTreeMap<ParamId, Ty> = td.params.iter().copied().zip(args).collect();
        let wanted: Vec<(String, usize)> = self
            .prog
            .ty(it)
            .methods
            .iter()
            .flat_map(|(n, fs)| fs.iter().map(move |f| (n.clone(), *f)))
            .filter(|(_, f)| matches!(self.prog.func(*f).body, FuncBody::Abstract))
            .map(|(n, f)| (n, self.prog.func(f).params.len()))
            .collect();
        if wanted.is_empty() {
            return false;
        }
        for (name, arity) in wanted {
            let Some(f) = self.prog.ty(t).methods.get(&name).and_then(|fs| {
                fs.iter()
                    .copied()
                    .find(|f| self.prog.func(*f).params.len() == arity)
            }) else {
                return false;
            };
            for (o, r) in self.prog.requires.get(&f).cloned().unwrap_or_default() {
                let Some(&arg) = map.get(&o) else {
                    return false;
                };
                for c in self.prog.params[r.0 as usize].constraints.clone() {
                    let c = self.prog.subst(c, &map);
                    let ok = matches!(arg, Ty::Error)
                        || self.interfaces_of(arg).contains(&c)
                        || self.conforms(arg, c, depth + 1)
                        || self.union_satisfies(arg, c);
                    if !ok {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Checks each argument of a generic instance against its parameter's
    /// constraints, reporting E0506 at `span`.
    pub fn check_constraints(&mut self, params: &[ParamId], args: &[Ty], span: Span, what: &str) {
        let map: BTreeMap<ParamId, Ty> = params.iter().copied().zip(args.iter().copied()).collect();
        for (&p, &a) in params.iter().zip(args) {
            let cs = self.prog.params[p.0 as usize].constraints.clone();
            for c in cs {
                let need = self.prog.subst(c, &map);
                if !self.satisfies(a, need) {
                    let (an, nn) = (self.prog.ty_name(a), self.prog.ty_name(need));
                    let pn = self.prog.params[p.0 as usize].name.clone();
                    let help = if !matches!(a, Ty::Union(_)) {
                        format!(
                            "add `include {nn}` to {an} and define its methods, or use a type that has it"
                        )
                    } else if self.union_interface(need) {
                        let m = self
                            .prog
                            .union_members(a)
                            .into_iter()
                            .find(|m| !self.satisfies(*m, need))
                            .map(|m| self.prog.ty_name(m))
                            .unwrap_or_default();
                        format!("a union is {nn} only when every member is, and {m} isn't")
                    } else {
                        format!(
                            "a union is never {nn} (only Clone, Equatable, Hashable and Inspectable hold for unions); narrow it first"
                        )
                    };
                    self.err(
                        Diagnostic::new(
                            &E0506,
                            format!(
                                "{an} can't be used for `{pn}` in {what}: it doesn't include {nn}"
                            ),
                        )
                        .at(span)
                        .help(help),
                    );
                }
            }
        }
    }

    // ----- collection -----

    pub fn collect(&mut self) {
        for d in 0..self.input.drops.len() {
            let root = self.new_ns(None, d, String::new());
            self.roots.push(root);
            self.prog.free_funcs.push(BTreeMap::new());
        }
        // Core first, so its names exist when other drops collide with them.
        let mut order: Vec<usize> = (0..self.input.drops.len()).collect();
        order.sort_by_key(|&d| !self.input.drops[d].core);
        for d in order {
            let drop = &self.input.drops[d];
            for (fi, file) in drop.files.iter().enumerate() {
                let scope = Scope {
                    ns: self.roots[d],
                    drop: d,
                    file: fi,
                    owner: None,
                };
                let is_main = self.input.main_drop == Some(d) && fi == 0;
                for item in &file.ast.items {
                    self.collect_item(item, scope, is_main);
                }
                for item in &file.ast.items {
                    self.collect_regexes(item, scope);
                }
            }
        }
        // A drop's function and its main type's class method can't share a
        // name: `Log.stdout` must mean one thing.
        for d in 0..self.input.drops.len() {
            let Some(t) = self.main_type(d) else { continue };
            let clashes: Vec<String> = self.prog.free_funcs[d]
                .keys()
                .filter(|n| self.prog.ty(t).class_methods.contains_key(*n))
                .cloned()
                .collect();
            for n in clashes {
                let span = self.prog.ty(t).span;
                let ns = self.input.drops[d].namespace.clone();
                self.err(
                    Diagnostic::new(
                        &E0410,
                        format!("`{ns}.{n}` is both a function of the drop and a class method of its type `{ns}`"),
                    )
                    .at(span)
                    .help("rename one of them"),
                );
            }
        }
        for p in Prim::ALL {
            if !self.prog.prims.contains_key(&p) {
                // The core library is missing a primitive; fall back so checking can continue.
                let ns = self.roots[0];
                let id = self.new_type(
                    p.name().to_string(),
                    TypeKind::Primitive(p),
                    0,
                    Span::at(FileId(0), 0),
                    ns,
                );
                self.prog.prims.insert(p, id);
            }
        }
    }

    /// A hidden constant for each distinct regex literal in `e`, so each is
    /// compiled once, the first time it's evaluated (SPEC §15).
    fn collect_regexes(&mut self, e: &'a ast::Expr, scope: Scope) {
        if let AK::Regex { source, flags } = &e.kind {
            let key = (scope.drop, source.clone(), flags.clone());
            if !self.regex_consts.contains_key(&key) {
                let id = ConstId(self.prog.consts.len() as u32);
                self.prog.consts.push(ConstDef {
                    name: format!("/{source}/{flags}"),
                    ty: Ty::Error,
                    value: None,
                    drop: scope.drop,
                    span: e.span,
                    hidden: true,
                    private: true,
                    keep_by: None,
                });
                self.const_state.push(RetState::Pending);
                self.pending_consts.push((id, e, scope));
                self.regex_consts.insert(key, id);
            }
            return;
        }
        for c in e.children() {
            self.collect_regexes(c, scope);
        }
    }

    fn unsupported(&mut self, span: Span, what: &str, milestone: &str) {
        self.err(
            Diagnostic::new(&E0002, format!("{what} arrive in {milestone}"))
                .at(span)
                .note("Rain doesn't have this yet"),
        );
    }

    fn collect_item(&mut self, item: &'a ast::Expr, scope: Scope, is_main: bool) {
        let in_type = scope.owner.is_some();
        match &item.kind {
            AK::Require { .. } => {}
            AK::Def(def) => self.collect_def(def, item.span, scope),
            AK::TypeDecl(decl) => self.collect_type(decl, item.span, scope),
            AK::Enum(e) => self.collect_enum(e, scope),
            AK::Lib {
                annotations,
                name,
                funs,
                items,
            } => self.collect_lib(annotations, name, funs, items, scope),
            AK::Alias { name, ty, private } => {
                let idx = self.aliases.len();
                self.aliases.push(AliasDef {
                    name: name.span,
                    ty: std::rc::Rc::new(ty.clone()),
                    scope,
                    resolved: None,
                    resolving: false,
                    target: None,
                });
                self.declare(name, Item::Alias(idx), scope, *private);
            }
            AK::Assign { target, value } if matches!(target.kind, AK::Path(_)) => {
                self.collect_const(target, value, scope, false)
            }
            AK::PrivateConst(inner) => {
                if let AK::Assign { target, value } = &inner.kind
                    && matches!(target.kind, AK::Path(_))
                {
                    self.collect_const(target, value, scope, true)
                }
            }
            AK::FieldDecl(f) => match scope.owner {
                Some(t) if self.prog.ty(t).kind == TypeKind::Struct => {
                    self.pending_fields.push((t, f, scope))
                }
                Some(t) if self.prog.ty(t).kind == TypeKind::Unsupported => {}
                _ => self.err(
                    Diagnostic::new(&E0418, "fields belong in a struct")
                        .at(f.name.span)
                        .help("modules hold functions (`def self.name`) and types, not fields"),
                ),
            },
            AK::PrivateNew { drop } => {
                if let Some(t) = scope.owner {
                    self.prog.types[t.0 as usize].private_new = true;
                    self.prog.types[t.0 as usize].new_drop = *drop;
                }
            }
            AK::Include(t) => match scope.owner {
                Some(o)
                    if matches!(
                        self.prog.ty(o).kind,
                        TypeKind::Struct
                            | TypeKind::Module
                            | TypeKind::Primitive(_)
                            | TypeKind::Enum
                    ) =>
                {
                    self.pending_includes.push((o, t, scope))
                }
                Some(o) if self.prog.ty(o).kind == TypeKind::Unsupported => {}
                _ => self.err(
                    Diagnostic::new(&E0418, "`include` belongs in a struct, enum or module")
                        .at(t.span),
                ),
            },
            AK::Delegate { methods, to } => match scope.owner {
                Some(t) if self.prog.ty(t).kind == TypeKind::Struct => {
                    self.pending_delegates.push((t, methods, to, scope));
                }
                _ => self.err(
                    Diagnostic::new(&E0418, "`delegate` belongs in a struct or class body")
                        .at(methods[0].span),
                ),
            },
            AK::Contract(c) => match scope.owner {
                Some(t) if self.prog.ty(t).kind == TypeKind::Struct => self
                    .invariant_clauses
                    .entry(t)
                    .or_default()
                    .push(item.clone()),
                Some(t) if self.prog.ty(t).kind == TypeKind::Unsupported => {}
                _ => {
                    let what = if scope.owner.is_some() {
                        "a module"
                    } else {
                        "this place"
                    };
                    self.err(crate::body::misplaced_invariant(what, c.cond.span));
                }
            },
            AK::EnumMember(_) => {}
            AK::Test {
                name,
                body,
                kind,
                params,
                ..
            } => self
                .pending_tests
                .push((name, item.span, body, scope, *kind, params)),
            _ if in_type => {}
            _ => {
                if is_main {
                    self.main_stmts.push((item, scope));
                }
            }
        }
    }

    /// A constant, `private` (drop-private) or not (SPEC §3).
    fn collect_const(
        &mut self,
        target: &'a ast::Expr,
        value: &'a ast::Expr,
        scope: Scope,
        private: bool,
    ) {
        let AK::Path(p) = &target.kind else {
            unreachable!("a constant's target is a path")
        };
        let name = &p.names[0];
        let id = ConstId(self.prog.consts.len() as u32);
        let full = format!("{}{}", self.ns[scope.ns.0 as usize].prefix, name.text);
        self.prog.consts.push(ConstDef {
            name: full,
            ty: Ty::Error,
            value: None,
            drop: scope.drop,
            span: name.span,
            hidden: false,
            private,
            keep_by: None,
        });
        self.const_state.push(RetState::Pending);
        self.pending_consts.push((id, value, scope));
        self.declare(name, Item::Const(id), scope, private);
    }

    /// Adds a name to the scope's namespace, reporting duplicates.
    fn declare(&mut self, name: &ast::Name, item: Item, scope: Scope, private: bool) {
        self.saw_declared(name.span, item, scope);
        let ns = &mut self.ns[scope.ns.0 as usize];
        if let Some(existing) = ns.entries.get_mut(&name.text) {
            if existing.item == item {
                if !existing.files.contains(&scope.file) {
                    existing.files.push(scope.file);
                }
                return;
            }
            let d = Diagnostic::new(&E0410, format!("`{}` is defined twice", name.text))
                .at(name.span)
                .label("defined again here");
            self.err(d);
            return;
        }
        ns.entries.insert(
            name.text.clone(),
            Entry {
                item,
                files: vec![scope.file],
                private,
            },
        );
    }

    fn collect_type(&mut self, decl: &'a ast::TypeDecl, span: Span, scope: Scope) {
        let name = &decl.name;
        // Reopening?
        let existing = self.ns[scope.ns.0 as usize]
            .entries
            .get(&name.text)
            .map(|e| e.item);
        let core_clash = scope.owner.is_none()
            && Some(scope.drop) != self.core
            && self.core.is_some_and(|c| {
                self.ns[self.roots[c].0 as usize]
                    .entries
                    .contains_key(&name.text)
            });
        // A type named like an `os`-layer core type is the drop's own
        // (SPEC §3, Q13), noted once at its first definition; `core` and
        // `alloc` names stay E0413.
        if core_clash && self.core_type_in_os(&name.text) {
            if existing.is_none() {
                let ns = &self.input.drops[scope.drop].namespace;
                self.err(
                    Diagnostic::new(
                        &L0008,
                        format!("`{}` hides the core type `{}` in this drop", name.text, name.text),
                    )
                    .at(name.span)
                    .note(format!(
                        "inside this drop `{}` is this type, and the core `{}` can't be reached; other drops see it as `{ns}::{}`",
                        name.text, name.text, name.text
                    )),
                );
            }
        } else if core_clash {
            // Reported once: the drop's uses of the name (and other files'
            // definitions of it) then mean a type that stands for an error,
            // so they add none.
            if let Some(Item::Type(t)) = existing
                && self.prog.ty(t).drop == scope.drop
                && self.prog.ty(t).kind == TypeKind::Unsupported
            {
                return;
            }
            let free = self.free_type_name(&name.text, scope);
            self.err(
                Diagnostic::new(&E0413, format!("`{}` is a core type and can't be reopened", name.text))
                    .at(name.span)
                    .help(format!("types can be reopened only inside the drop that defines them; to define your own, pick another name, such as `{free}`")),
            );
            let prefix = self.ns[scope.ns.0 as usize].prefix.clone();
            let ns = self.new_ns(
                Some(scope.ns),
                scope.drop,
                format!("{prefix}{}::", name.text),
            );
            let t = self.new_type(
                format!("{prefix}{}", name.text),
                TypeKind::Unsupported,
                scope.drop,
                name.span,
                ns,
            );
            self.declare(name, Item::Type(t), scope, decl.private);
            self.declare_unsupported_body(decl, scope);
            return;
        }
        let tid = match existing {
            Some(Item::Type(t)) if self.prog.ty(t).drop == scope.drop => {
                let entry = self.ns[scope.ns.0 as usize]
                    .entries
                    .get_mut(&name.text)
                    .expect("exists");
                if !entry.files.contains(&scope.file) {
                    entry.files.push(scope.file);
                }
                self.saw_declared(name.span, Item::Type(t), scope);
                let expected = match decl.keyword {
                    ast::TypeKeyword::Module => TypeKind::Module,
                    _ => TypeKind::Struct,
                };
                let kind = self.prog.ty(t).kind;
                if kind != expected
                    && kind != TypeKind::Unsupported
                    && !matches!(kind, TypeKind::Primitive(_))
                {
                    self.err(
                        Diagnostic::new(
                            &E0410,
                            format!(
                                "`{}` is already declared as a different kind of type",
                                name.text
                            ),
                        )
                        .at(name.span),
                    );
                }
                t
            }
            Some(_) => {
                self.err(
                    Diagnostic::new(&E0410, format!("`{}` is defined twice", name.text))
                        .at(name.span)
                        .label("defined again here"),
                );
                return;
            }
            None => {
                let prefix = self.ns[scope.ns.0 as usize].prefix.clone();
                let full = format!("{prefix}{}", name.text);
                let ns = self.new_ns(Some(scope.ns), scope.drop, format!("{full}::"));
                let mut kind = match decl.keyword {
                    ast::TypeKeyword::Struct => TypeKind::Struct,
                    ast::TypeKeyword::Module => TypeKind::Module,
                    ast::TypeKeyword::Class => TypeKind::Struct,
                };
                for a in &decl.annotations {
                    match a.path.text().as_str() {
                        "Primitive" if Some(scope.drop) == self.core => {
                            match Prim::from_name(&name.text) {
                                Some(p) => kind = TypeKind::Primitive(p),
                                None => self.err(
                                    Diagnostic::new(
                                        &E0418,
                                        format!("`{}` isn't a primitive type", name.text),
                                    )
                                    .at(a.span),
                                ),
                            }
                        }
                        "Primitive" => self.err(
                            Diagnostic::new(&E0418, "`@[Primitive]` is only for the core library")
                                .at(a.span),
                        ),
                        "Derive" => {}
                        "Json" | "Yaml" => {
                            self.unsupported(a.span, "serialization annotations", "M11")
                        }
                        _ => self.unsupported(a.span, "this annotation", "a later milestone"),
                    }
                }
                if decl.is_abstract && decl.keyword != ast::TypeKeyword::Class {
                    self.err(
                        Diagnostic::new(&E0418, "only classes can be abstract")
                            .at(span)
                            .help("an abstract set of methods for structs is a module with `abstract def`s (an interface)"),
                    );
                    kind = TypeKind::Unsupported;
                }
                let t = self.new_type(full, kind, scope.drop, name.span, ns);
                if decl.keyword == ast::TypeKeyword::Class {
                    self.prog.types[t.0 as usize].class = true;
                    self.prog.types[t.0 as usize].is_abstract = decl.is_abstract;
                }
                if let TypeKind::Primitive(p) = kind {
                    self.prog.prims.insert(p, t);
                }
                // Generic parameters, and an interface's (or abstract
                // class's) `Self`: its methods are compiled for each type
                // that includes (or inherits) it.
                if kind == TypeKind::Module
                    || (decl.keyword == ast::TypeKeyword::Class && decl.is_abstract)
                {
                    let s = self.new_param("Self", name.span);
                    self.prog.types[t.0 as usize].self_param = Some(s);
                }
                let mut params = Vec::new();
                for tp in &decl.params {
                    params.push(self.new_type_param(tp));
                }
                self.prog.types[t.0 as usize].params = params.clone();
                let env = self.type_env(t);
                for (tp, p) in decl.params.iter().zip(params) {
                    self.pending_params
                        .push((p, &tp.constraints, scope, env.clone()));
                }
                self.declare(name, Item::Type(t), scope, decl.private);
                self.prog.types[t.0 as usize].private = decl.private;
                t
            }
        };
        if let Some(parent) = &decl.parent
            && decl.keyword == ast::TypeKeyword::Class
        {
            self.pending_parents.push((tid, parent, scope));
        }
        if let Some(parent) = &decl.parent
            && decl.keyword == ast::TypeKeyword::Struct
        {
            self.err(
                    Diagnostic::new(&E0418, "structs can't inherit")
                        .at(parent.span)
                        .help("share behavior between structs with an interface (a module included in each), from M6"),
                );
        }
        let inner = Scope {
            ns: self.type_ns[tid.0 as usize],
            drop: scope.drop,
            file: scope.file,
            owner: Some(tid),
        };
        if self.prog.ty(tid).kind == TypeKind::Unsupported {
            return;
        }
        for a in &decl.annotations {
            if a.path.text() == "Derive" {
                self.pending_derives.push((tid, a, inner));
            }
        }
        if self.prog.ty(tid).kind == TypeKind::Struct {
            self.type_scopes.entry(tid).or_insert(inner);
        }
        for member in &decl.body {
            self.collect_item(member, inner, false);
        }
    }

    /// Whether core type `name` is in the standard library's `os` layer
    /// (`std/os/`), which a drop's own type may hide (SPEC §3).
    fn core_type_in_os(&self, name: &str) -> bool {
        let Some(c) = self.core else { return false };
        match self.ns[self.roots[c].0 as usize].entries.get(name) {
            Some(Entry {
                item: Item::Type(t),
                ..
            }) => self
                .input
                .map
                .file(self.prog.ty(*t).span.file)
                .name
                .starts_with("std/os/"),
            _ => false,
        }
    }

    /// A name for a drop's own type in place of core type `name`: the
    /// drop's namespace and the name (`ShopChannel`), unless that's
    /// taken too.
    fn free_type_name(&self, name: &str, scope: Scope) -> String {
        let ns = &self.input.drops[scope.drop].namespace;
        let mut free = format!("{ns}{name}");
        let taken = |n: &str| {
            self.ns[scope.ns.0 as usize].entries.contains_key(n)
                || self
                    .core
                    .is_some_and(|c| self.ns[self.roots[c].0 as usize].entries.contains_key(n))
        };
        while taken(&free) {
            free.push('2');
        }
        free
    }

    fn declare_unsupported_body(&mut self, _decl: &ast::TypeDecl, _scope: Scope) {}

    /// An enum (SPEC §6): a type whose values are one of its variants. Each
    /// variant is a struct of its payload (`Shape::Circle` with `r`),
    /// declared in the enum's namespace; the enum's own methods are
    /// collected as usual.
    fn collect_enum(&mut self, e: &'a ast::EnumDecl, scope: Scope) {
        // An enum may be nested in a module, struct or class
        // (`Time::DayOfWeek`), but not in another enum.
        if scope
            .owner
            .is_some_and(|o| self.prog.ty(o).kind == TypeKind::Enum)
        {
            self.err(
                Diagnostic::new(&E0418, "an enum can't be declared inside another enum")
                    .at(e.name.span),
            );
            return;
        }
        let mut derives = Vec::new();
        for a in &e.annotations {
            if a.path.text() == "Derive" {
                derives.push(a);
            } else {
                self.unsupported(
                    a.span,
                    "annotations on enums other than `@[Derive]`",
                    "a later milestone",
                );
            }
        }
        if let Some(b) = &e.base {
            self.unsupported(
                b.span,
                "an enum's backing type (`enum Color : UInt8`)",
                "a later milestone",
            );
        }
        let prefix = self.ns[scope.ns.0 as usize].prefix.clone();
        let full = format!("{prefix}{}", e.name.text);
        let ns = self.new_ns(Some(scope.ns), scope.drop, format!("{full}::"));
        let t = self.new_type(full.clone(), TypeKind::Enum, scope.drop, e.name.span, ns);
        self.declare(&e.name, Item::Type(t), scope, e.private);
        self.prog.types[t.0 as usize].private = e.private;
        let inner = Scope {
            ns,
            drop: scope.drop,
            file: scope.file,
            owner: Some(t),
        };
        for member in &e.body {
            match &member.kind {
                AK::EnumMember(m) => {
                    if let Some(v) = &m.value {
                        self.unsupported(
                            v.span,
                            "enum member values (`Red = 1`)",
                            "a later milestone",
                        );
                    }
                    let vns =
                        self.new_ns(Some(ns), scope.drop, format!("{full}::{}::", m.name.text));
                    let vt = self.new_type(
                        format!("{full}::{}", m.name.text),
                        TypeKind::Struct,
                        scope.drop,
                        m.name.span,
                        vns,
                    );
                    let idx = self.prog.types[t.0 as usize].variants.len();
                    self.prog.types[vt.0 as usize].variant_of = Some((t, idx));
                    self.prog.types[t.0 as usize].variants.push(vt);
                    self.declare(&m.name, Item::Type(vt), inner, false);
                    for p in m.fields.iter().flatten() {
                        self.pending_variant_fields.push((vt, p, scope));
                    }
                }
                _ => self.collect_item(member, inner, false),
            }
        }
        self.pending_enum_names.push((t, inner));
        for a in derives {
            self.pending_derives.push((t, a, inner));
        }
        if self.prog.ty(t).variants.is_empty() {
            self.err(
                Diagnostic::new(&E0418, format!("enum `{}` has no members", e.name.text))
                    .at(e.name.span),
            );
        }
    }

    /// A `lib` block: a namespace of C functions (SPEC §12).
    fn collect_lib(
        &mut self,
        annotations: &[ast::Annotation],
        name: &ast::Name,
        funs: &'a [ast::Fun],
        items: &'a [ast::Expr],
        scope: Scope,
    ) {
        if scope.owner.is_some() {
            self.err(Diagnostic::new(&E0418, "`lib` blocks belong at the top level").at(name.span));
            return;
        }
        // A plain string, with no interpolation.
        let text = |e: &ast::Expr| match &e.kind {
            AK::Str(lit) => match lit.parts.as_slice() {
                [ast::StrPart::Text(t)] => Some(t.clone()),
                [] => Some(String::new()),
                _ => None,
            },
            _ => None,
        };
        for a in annotations {
            // `@[Link("LLVM")]`, or `@[Link("LLVM", ldflags: "-L/dir")]`.
            let link = match (a.path.text().as_str(), a.args.as_deref()) {
                ("Link", Some([ast::Arg::Pos(e)])) => text(e).map(|l| (l, String::new())),
                ("Link", Some([ast::Arg::Pos(e), ast::Arg::Named(n, f)]))
                    if n.text == "ldflags" =>
                {
                    text(e).zip(text(f))
                }
                _ => None,
            };
            // Only a library's name and the folders to look for it in, so a
            // drop can't pass the linker options that run programs or write
            // files (`-fuse-ld=...`, `-B`, `-o`, `@file`); security review
            // 2026-10-30.
            if let Some((l, flags)) = &link {
                let bad = if !valid_link_name(l) {
                    Some(format!("`{l}` isn't a library name"))
                } else {
                    flags
                        .split_whitespace()
                        .find(|w| !valid_link_flag(w))
                        .map(|w| format!("`{w}` isn't allowed in `ldflags`"))
                };
                if let Some(msg) = bad {
                    self.err(
                        Diagnostic::new(&E0905, msg)
                            .at(a.span)
                            .help("`@[Link]` takes a library name (letters, digits, `_`, `-`, `+`, `.`) and `ldflags` of `-L/absolute/dir` and `-lname` only"),
                    );
                    continue;
                }
            }
            match link {
                Some((l, flags)) if !l.is_empty() => {
                    self.prog.link_uses.push((scope.drop, a.span, l.clone()));
                    if !self.prog.links.contains(&l) {
                        self.prog.links.push(l);
                    }
                    if !flags.trim().is_empty() && !self.prog.link_flags.contains(&flags) {
                        self.prog.link_flags.push(flags);
                    }
                }
                _ => self.err(
                    Diagnostic::new(
                        &E0905,
                        "a `lib` block takes only `@[Link(\"library\")]` or `@[Link(\"library\", ldflags: \"...\")]`",
                    )
                    .at(a.span)
                    .help("name the C library as a string: `@[Link(\"m\")]` links `-lm`; add `ldflags: \"-L/dir\"` where it isn't in a system directory"),
                ),
            }
        }
        let prefix = self.ns[scope.ns.0 as usize].prefix.clone();
        let full = format!("{prefix}{}", name.text);
        let ns = self.new_ns(Some(scope.ns), scope.drop, format!("{full}::"));
        let t = self.new_type(full, TypeKind::Lib, scope.drop, name.span, ns);
        self.declare(name, Item::Type(t), scope, false);
        // C structs and aliases, in the lib's namespace.
        let inner = Scope {
            ns,
            drop: scope.drop,
            file: scope.file,
            owner: None,
        };
        for item in items {
            match &item.kind {
                AK::TypeDecl(decl) => {
                    let before = self.prog.types.len();
                    self.collect_type(decl, item.span, inner);
                    for ty in &mut self.prog.types[before..] {
                        if ty.kind == TypeKind::Struct {
                            ty.c_struct = true;
                        }
                    }
                }
                _ => self.collect_item(item, inner, false),
            }
        }
        // A program's own `lib LibC` also gets the core platform names
        // (`LibC::SizeT`) it doesn't declare itself.
        if name.text == "LibC" && Some(scope.drop) != self.core {
            let core_names: Vec<(String, Item)> = self
                .core
                .and_then(
                    |c| match self.ns[self.roots[c].0 as usize].entries.get("LibC") {
                        Some(Entry {
                            item: Item::Type(lt),
                            ..
                        }) => Some(self.type_ns[lt.0 as usize]),
                        _ => None,
                    },
                )
                .map(|cns| {
                    self.ns[cns.0 as usize]
                        .entries
                        .iter()
                        .filter(|(_, e)| matches!(e.item, Item::Alias(_)))
                        .map(|(k, e)| (k.clone(), e.item))
                        .collect()
                })
                .unwrap_or_default();
            for (k, item) in core_names {
                self.ns[ns.0 as usize].entries.entry(k).or_insert(Entry {
                    item,
                    files: vec![scope.file],
                    private: false,
                });
            }
        }
        for fun in funs {
            let mut no_outside = false;
            for a in &fun.annotations {
                // `@[NoOutside]`: calling it doesn't reach the world outside
                // the program (SPEC §12, "C names and library paths").
                if a.path.text() == "NoOutside" && a.args.is_none() {
                    no_outside = true;
                    continue;
                }
                self.err(
                    Diagnostic::new(
                        &E0905,
                        "`fun` declarations take no annotations but `@[NoOutside]`",
                    )
                    .at(a.span),
                );
            }
            let ext = self.prog.externs.len();
            self.prog.externs.push(ExternDef {
                c_name: fun.c_name.as_ref().unwrap_or(&fun.name).text.clone(),
                variadic: fun.variadic,
                no_outside,
            });
            let id = self.new_func(
                FuncDef {
                    name: fun.name.text.clone(),
                    owner: Owner::Class(t),
                    type_params: Vec::new(),
                    block: None,
                    params: Vec::new(),
                    ret: Ty::Error,
                    body: FuncBody::Extern(ext),
                    private: false,
                    private_drop: false,
                    drop: scope.drop,
                    file: self.file_id(scope),
                    span: fun.name.span,
                },
                true,
            );
            let existing = self.prog.types[t.0 as usize]
                .class_methods
                .entry(fun.name.text.clone())
                .or_default();
            if !existing.is_empty() {
                self.err(
                    Diagnostic::new(&E0410, format!("`{}` is declared twice", fun.name.text))
                        .at(fun.name.span),
                );
                continue;
            }
            existing.push(id);
            // Signatures see the lib's own structs and aliases.
            self.pending_funs.push((id, fun, inner));
        }
    }

    /// Whether a C signature may use this type: a number, `Bool` or a
    /// pointer (a `lib` struct only behind a pointer, for now).
    fn c_scalar(&self, t: Ty) -> bool {
        self.is_c_type(t, false)
            && !self
                .prog
                .head(t)
                .is_some_and(|(id, _)| self.prog.ty(id).c_struct)
    }

    /// Resolves a C function's signature: numbers, `Bool`, pointers, and
    /// `String` parameters (a NUL-terminated copy for the call); `Nil` (or
    /// nothing) for a `void` return (SPEC §12).
    fn resolve_fun(&mut self, id: FuncId, fun: &ast::Fun, scope: Scope) {
        let string = self.prog.prim(Prim::String);
        let mut params = Vec::new();
        for (i, (pname, ty)) in fun.params.iter().enumerate() {
            let t = self.resolve_ty(ty, scope);
            let ok = self.c_scalar(t) || t == string;
            if !ok && t != Ty::Error {
                self.err(
                    Diagnostic::new(&E0903, format!("C functions can't take `{}`", self.prog.ty_name(t)))
                        .at(ty.span)
                        .help("C signatures take numbers, Bool, pointers and String; pass a `lib` struct by pointer (SPEC §12)"),
                );
            }
            params.push(ParamDef {
                name: pname.as_ref().map_or(format!("arg{i}"), |n| n.text.clone()),
                ty: if ok { t } else { Ty::Error },
                mode: ast::Mode::Borrow,
                default: None,
            });
        }
        let ret = match &fun.ret {
            None => self.prog.prim(Prim::Nil),
            Some(ty) => {
                let t = self.resolve_ty(ty, scope);
                let ok = self.c_scalar(t) || self.prog.prim_of(t) == Some(Prim::Nil);
                if !ok && t != Ty::Error {
                    self.err(
                        Diagnostic::new(&E0903, format!("C functions can't return `{}`", self.prog.ty_name(t)))
                            .at(ty.span)
                            .help("C functions return numbers, Bool or pointers; read a C string with `String.from_c`, and leave out the return type for `void` (SPEC §12)"),
                    );
                }
                if ok { t } else { Ty::Error }
            }
        };
        let f = &mut self.prog.funcs[id.0 as usize];
        f.params = params;
        f.ret = ret;
    }

    fn collect_def(&mut self, def: &'a ast::Def, span: Span, scope: Scope) {
        let owner = match scope.owner {
            None => Owner::Free,
            Some(t) => match self.prog.ty(t).kind {
                TypeKind::Unsupported => return,

                _ if def.class_method => Owner::Class(t),
                _ => Owner::Instance(t),
            },
        };
        if def.class_method && scope.owner.is_none() {
            self.err(
                Diagnostic::new(&E0418, "`def self.` needs a struct or module to belong to")
                    .at(def.name.span)
                    .help("top-level functions are written `def name`"),
            );
            return;
        }
        let in_module = scope.owner.is_some_and(|t| {
            self.prog.ty(t).kind == TypeKind::Module || self.prog.ty(t).is_abstract
        });
        if def.is_abstract && !(in_module && !def.class_method) {
            self.err(
                Diagnostic::new(
                    &E0418,
                    "`abstract def` belongs in a module (an interface) or an abstract class",
                )
                .at(def.name.span)
                .help("mark the class `abstract class`, or give the method a body"),
            );
            return;
        }
        if def.name.text == "finalize" && !def.class_method {
            let in_struct = scope
                .owner
                .is_some_and(|t| self.prog.ty(t).kind == TypeKind::Struct);
            let problem = if !in_struct {
                Some("`finalize` belongs in a struct")
            } else if !def.params.is_empty() || def.block_param.is_some() {
                Some("`finalize` takes no parameters")
            } else if def.ret.as_ref().is_some_and(
                |t| !matches!(&t.kind, ast::TypeKind::Named { path, .. } if path.text() == "Nil"),
            ) {
                Some("`finalize` returns nothing")
            } else {
                None
            };
            if let Some(msg) = problem {
                self.err(
                    Diagnostic::new(&rain_diagnostics::codes::E0310, msg)
                        .at(def.name.span)
                        .help("write `def finalize` with no parameters or return type; it runs when the value's owner goes away"),
                );
                return;
            }
        }
        let mut intrinsic = false;
        let mut export: Option<(String, Span)> = None;
        for a in &def.annotations {
            match a.path.text().as_str() {
                "Intrinsic" if Some(scope.drop) == self.core => intrinsic = true,
                "Intrinsic" => self.err(
                    Diagnostic::new(&E0418, "`@[Intrinsic]` is only for the core library")
                        .at(a.span),
                ),
                "Export" => {
                    let name = match a.args.as_deref() {
                        None | Some([]) => Some(def.name.text.clone()),
                        Some([ast::Arg::Pos(e)]) => match &e.kind {
                            AK::Str(lit) => match lit.parts.as_slice() {
                                [ast::StrPart::Text(t)] => Some(t.clone()),
                                _ => None,
                            },
                            _ => None,
                        },
                        _ => None,
                    };
                    let problem = if owner != Owner::Free {
                        Some("only a function at the top level can be exported, not a method")
                    } else if scope.drop != 0 {
                        Some("only the drop being built exports functions")
                    } else if !def.forall.is_empty() {
                        Some("a generic function can't be exported: C needs one signature")
                    } else if name.is_none() {
                        Some(
                            "`@[Export]` takes nothing, or the C name as a string: `@[Export(\"rain_add\")]`",
                        )
                    } else {
                        None
                    };
                    match (problem, name) {
                        (Some(p), _) => self.err(Diagnostic::new(&E0909, p).at(a.span)),
                        (None, Some(n)) => export = Some((n, a.span)),
                        (None, None) => {}
                    }
                }
                _ => self.unsupported(a.span, "annotations on methods", "a later milestone"),
            }
        }
        let known_ret = def.ret.is_some() || !def.private || intrinsic;
        let id = self.new_func(
            FuncDef {
                name: def.name.text.clone(),
                owner,
                type_params: Vec::new(),
                block: None,
                params: Vec::new(),
                ret: Ty::Error,
                body: if intrinsic {
                    FuncBody::Intrinsic
                } else if def.is_abstract {
                    FuncBody::Abstract
                } else {
                    FuncBody::Missing
                },
                private: def.private,
                private_drop: def.private_drop,
                drop: scope.drop,
                file: self.file_id(scope),
                span: def.name.span,
            },
            known_ret,
        );
        if let Some((name, span)) = export {
            self.pending_exports.push((id, name, span));
        }
        if !def.contracts.is_empty() {
            self.prog.contracts.insert(id, def.contracts.clone());
        }
        // `forall T : Printable` naming the owner's own `T` is a
        // requirement of this method, not a new parameter.
        let owner_params: Vec<ParamId> = match owner {
            Owner::Instance(t) | Owner::Class(t) => self.prog.ty(t).params.clone(),
            Owner::Free => Vec::new(),
        };
        let mut own = Vec::new();
        let mut all = Vec::new();
        let mut requires = Vec::new();
        for tp in &def.forall {
            let p = self.new_type_param(tp);
            match owner_params
                .iter()
                .find(|o| self.prog.params[o.0 as usize].name == tp.name.text)
            {
                Some(&o) => requires.push((o, p)),
                None => own.push(p),
            }
            all.push(p);
        }
        if !requires.is_empty() {
            self.prog.requires.insert(id, requires);
        }
        self.prog.funcs[id.0 as usize].type_params = own;
        let env = self.func_env(id);
        for (tp, p) in def.forall.iter().zip(all) {
            self.pending_params
                .push((p, &tp.constraints, scope, env.clone()));
        }
        self.fn_source[id.0 as usize] = Some(self.pending_fns.len());
        self.pending_fns.push(PendingFn {
            id,
            scope,
            span,
            name: def.name.span,
            derived: false,
        });
        self.pending_defs.push(Some(DefRef::Source(def)));
        match owner {
            Owner::Free => {
                self.prog.free_funcs[scope.drop]
                    .entry(def.name.text.clone())
                    .or_default()
                    .push(id);
                self.ns[scope.ns.0 as usize]
                    .funcs
                    .entry(def.name.text.clone())
                    .or_default()
                    .push(id);
            }
            Owner::Instance(t) => self.prog.types[t.0 as usize]
                .methods
                .entry(def.name.text.clone())
                .or_default()
                .push(id),
            Owner::Class(t) => self.prog.types[t.0 as usize]
                .class_methods
                .entry(def.name.text.clone())
                .or_default()
                .push(id),
        }
    }

    // ----- lookup -----

    /// Whether file `file` of drop `drop` may see a name declared in `files`.
    fn visible_from(&self, drop: usize, file: usize, files: &[usize]) -> Result<(), usize> {
        let req = &self.input.drops[drop].files[file].requires;
        if files.contains(&file) || files.iter().any(|f| req.contains(f)) {
            Ok(())
        } else {
            Err(files[0])
        }
    }

    /// Looks up a simple name from `scope`.
    pub fn lookup(&self, scope: Scope, name: &str) -> Lookup {
        let root = self.roots[scope.drop];
        let mut cur = Some(scope.ns);
        while let Some(n) = cur {
            let ns = &self.ns[n.0 as usize];
            if let Some(e) = ns.entries.get(name) {
                if n == root
                    && Some(scope.drop) != self.core
                    && let Err(file) = self.visible_from(scope.drop, scope.file, &e.files)
                {
                    // A core type's name the drop failed to define (E0413)
                    // still means the core type where it isn't required.
                    if let Item::Type(t) = e.item
                        && self.prog.ty(t).kind == TypeKind::Unsupported
                        && let Some(c) = self.core
                        && let Some(ce) = self.ns[self.roots[c].0 as usize].entries.get(name)
                    {
                        return Lookup::Found(ce.item);
                    }
                    return Lookup::NotRequired { file };
                }
                return Lookup::Found(e.item);
            }
            cur = ns.parent;
        }
        if let Some(c) = self.core
            && c != scope.drop
            && let Some(e) = self.ns[self.roots[c].0 as usize].entries.get(name)
        {
            return Lookup::Found(e.item);
        }
        // A drop names itself as other drops do (`Reflect.run` inside the
        // `reflect` drop), so a function a method hides stays reachable.
        let own = &self.input.drops[scope.drop];
        if !own.core && own.namespace == name {
            return Lookup::Found(match self.main_type(scope.drop) {
                Some(t) => Item::Type(t),
                None => Item::Drop(scope.drop),
            });
        }
        let file = self.input_file(scope);
        for &d in &file.drop_requires {
            if self.input.drops[d].namespace == name {
                // A drop whose main type has its namespace's name: `Log`
                // is that type, and `Log::Severity` still reaches the drop.
                return Lookup::Found(match self.main_type(d) {
                    Some(t) => Item::Type(t),
                    None => Item::Drop(d),
                });
            }
        }
        for (d, drop) in self.input.drops.iter().enumerate() {
            if d != scope.drop && !drop.core && drop.namespace == name {
                return Lookup::DropNotRequired(d);
            }
        }
        Lookup::NotFound
    }

    /// Looks up a member of a type's or drop's namespace (`A::B`).
    pub fn lookup_in(&self, container: Item, name: &str, from_drop: usize) -> Result<Item, bool> {
        let ns = match container {
            Item::Type(t) => self.type_ns[t.0 as usize],
            Item::Drop(d) => self.roots[d],
            _ => return Err(false),
        };
        match self.ns[ns.0 as usize].entries.get(name) {
            Some(e) if e.private && self.ns[ns.0 as usize].drop != from_drop => Err(true),
            Some(e) => Ok(e.item),
            None => match container {
                // A drop's main type stands for the drop: what the type
                // doesn't hold, the drop's top level does.
                Item::Type(t) if let Some(d) = self.main_type_drop(t) => {
                    self.lookup_in(Item::Drop(d), name, from_drop)
                }
                _ => Err(false),
            },
        }
    }

    /// The main type of drop `d`: a type at its top level named like its
    /// namespace (`struct Log` in the `log` drop).
    pub fn main_type(&self, d: usize) -> Option<TypeId> {
        if self.input.drops[d].core {
            return None;
        }
        let ns = &self.input.drops[d].namespace;
        match self.ns[self.roots[d].0 as usize].entries.get(ns) {
            Some(Entry {
                item: Item::Type(t),
                private: false,
                ..
            }) => Some(*t),
            _ => None,
        }
    }

    /// The drop `t` is the main type of, if it is one.
    pub fn main_type_drop(&self, t: TypeId) -> Option<usize> {
        let d = self.prog.ty(t).drop;
        (self.main_type(d) == Some(t)).then_some(d)
    }

    /// The require to add so `scope`'s file can see file `target` of the same drop.
    pub fn require_fix(&self, scope: Scope, target: usize, span: Span, what: &str) -> Diagnostic {
        let map = self.input.map;
        let from = map.file(self.file_id(scope)).name.clone();
        let to = map
            .file(self.input.drops[scope.drop].files[target].id)
            .name
            .clone();
        let rel = relative_require(&from, &to);
        let in_tests = |n: &str| n.starts_with("test/") || n.contains("/test/");
        let file = self.input_file(scope);
        let insert_at = file
            .ast
            .items
            .iter()
            .filter(|i| matches!(i.kind, AK::Require { .. }))
            .map(|i| i.span.end as usize + 1)
            .max()
            .unwrap_or(0);
        let mut d = Diagnostic::new(
            &E0216,
            format!("{what} is defined in `{to}`, which this file doesn't require"),
        )
        .at(span)
        .label("not required here");
        if in_tests(&from) && in_tests(&to) {
            // A test file requiring another works, but what tests share
            // reads better in a file of its own.
            let dir = to.rfind('/').map_or("", |i| &to[..=i]);
            d = d.help(format!(
                "`{to}` is a test file: put what tests share in a helper file, such as `{dir}helper.rn`, and require that from each test"
            ));
        }
        d.fix(
            format!("add `require \"{rel}\"`"),
            Span::at(file.id, insert_at),
            format!("require \"{rel}\"\n"),
            Applicability::Auto,
        )
    }

    pub fn drop_require_diag(&self, scope: Scope, d: usize, span: Span) -> Diagnostic {
        let name = self.input.drops[d].name.clone();
        let file = self.input_file(scope);
        let insert_at = file
            .ast
            .items
            .iter()
            .filter(|i| matches!(i.kind, AK::Require { .. }))
            .map(|i| i.span.end as usize + 1)
            .max()
            .unwrap_or(0);
        Diagnostic::new(
            &E0216,
            format!(
                "`{}` is the namespace of drop `{name}`, which this file doesn't require",
                self.input.drops[d].namespace
            ),
        )
        .at(span)
        .label("not required here")
        .fix(
            format!("add `require \"{name}\"`"),
            Span::at(file.id, insert_at),
            format!("require \"{name}\"\n"),
            Applicability::Auto,
        )
    }

    /// Names visible from `scope`, for "did you mean" suggestions.
    pub fn visible_names(&self, scope: Scope, types: bool) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = Some(scope.ns);
        while let Some(n) = cur {
            let ns = &self.ns[n.0 as usize];
            for (k, e) in &ns.entries {
                if types == matches!(e.item, Item::Type(_) | Item::Alias(_)) {
                    out.push(k.clone());
                }
            }
            if !types {
                out.extend(ns.funcs.keys().cloned());
            }
            cur = ns.parent;
        }
        if let Some(c) = self.core {
            for (k, e) in &self.ns[self.roots[c].0 as usize].entries {
                if types == matches!(e.item, Item::Type(_) | Item::Alias(_)) {
                    out.push(k.clone());
                }
            }
        }
        out.sort();
        out.dedup();
        out
    }

    // ----- types in signatures -----

    pub fn resolve_ty(&mut self, t: &ast::Type, scope: Scope) -> Ty {
        let ty = self.resolve_ty_in(t, scope, false);
        if self.prog.is_int_arg(ty) {
            let what = match ty {
                Ty::Param(p) => format!(
                    "`{}` is an integer parameter, not a type",
                    self.prog.params[p.0 as usize].name
                ),
                _ => "a number isn't a type".to_string(),
            };
            self.err(
                Diagnostic::new(&E0512, what)
                    .at(t.span)
                    .help("integers are generic arguments, as in `StaticArray(UInt8, 16)`; in code, an integer parameter is an `Int64` value (SPEC §5)"),
            );
            return Ty::Error;
        }
        ty
    }

    /// A generic argument: a type, or an integer (`16`, or an integer
    /// parameter `N`; SPEC §5).
    pub fn resolve_ty_arg(&mut self, t: &ast::Type, scope: Scope) -> Ty {
        self.resolve_ty_in(t, scope, true)
    }

    /// [`Checker::resolve_ty`], or with `arg` [`Checker::resolve_ty_arg`].
    fn resolve_ty_in(&mut self, t: &ast::Type, scope: Scope, arg: bool) -> Ty {
        match &t.kind {
            ast::TypeKind::Int(text) => self.int_arg(text, t.span),
            ast::TypeKind::Named { path, args } => {
                // A generic parameter in scope.
                if path.names.len() == 1
                    && args.is_empty()
                    && let Some((_, p)) = self
                        .generic_env
                        .iter()
                        .rev()
                        .find(|(n, _)| *n == path.names[0].text)
                        .cloned()
                {
                    let to = self.prog.params[p.0 as usize].span;
                    self.saw_span(path.names[0].span, Some(to), scope, true, false);
                    return Ty::Param(p);
                }
                let args: Vec<Ty> = args.iter().map(|a| self.resolve_ty_arg(a, scope)).collect();
                // `Tuple(A, B)` is `{A, B}`.
                if path.names.len() == 1 && path.names[0].text == "Tuple" && !args.is_empty() {
                    return self.tuple_ty(args, t.span);
                }
                let item = self.resolve_path(path, scope);
                if let Some(Item::Type(id)) = item
                    && self.prog.ty(id).kind == TypeKind::Module
                    && self.is_interface(id)
                {
                    // An interface as a value type (SPEC §5).
                    self.pending_dyn.push((id, t.span));
                    return self.apply_type(id, args, t.span, path.text().as_str());
                }
                if let Some(Item::Type(id)) = item
                    && (self.prog.ty(id).kind == TypeKind::Struct
                        || !self.prog.ty(id).params.is_empty())
                {
                    return self.apply_type(id, args, t.span, path.text().as_str());
                }
                if !args.is_empty() && item.is_some() {
                    self.err(
                        Diagnostic::new(
                            &E0504,
                            format!(
                                "`{}` isn't generic, so it takes no type arguments",
                                path.text()
                            ),
                        )
                        .at(t.span),
                    );
                    return Ty::Error;
                }
                match item {
                    Some(Item::Type(id)) => match self.prog.ty(id).kind {
                        TypeKind::Unsupported => Ty::Error,
                        TypeKind::Module | TypeKind::Lib => {
                            let what = if self.prog.ty(id).kind == TypeKind::Lib {
                                "a C library (`lib` block)"
                            } else {
                                "a module"
                            };
                            let mut d = Diagnostic::new(
                                &E0402,
                                format!("`{}` is {what}, not a type", path.text()),
                            )
                            .at(t.span);
                            if what == "a module" {
                                d = d.help("a module is a type only when it's an interface, with at least one `abstract def`");
                            }
                            self.err(d);
                            Ty::Error
                        }
                        _ => Ty::Named(id),
                    },
                    Some(Item::Alias(a)) => {
                        let ty = self.resolve_alias(a, t.span);
                        if let Some(target) = self.aliases[a].target {
                            let what = match target {
                                Item::Drop(d) => {
                                    format!("the namespace of drop `{}`", self.input.drops[d].name)
                                }
                                _ => "a module".to_string(),
                            };
                            let named = match &self.aliases[a].ty.kind {
                                ast::TypeKind::Named { path, .. } => path.text(),
                                _ => String::new(),
                            };
                            self.err(
                                Diagnostic::new(
                                    &E0402,
                                    format!(
                                        "`{}` is an alias of {what} (`{named}`), not a type",
                                        path.text()
                                    ),
                                )
                                .at(t.span)
                                .help("an alias of a module or a drop's namespace stands for it in a path (`Objects::Store`) and as a receiver (`Objects.open(path)`); name a type there"),
                            );
                            return Ty::Error;
                        }
                        ty
                    }
                    Some(Item::Const(_)) if arg => {
                        self.err(
                            Diagnostic::new(
                                &E0513,
                                format!(
                                    "`{}` is a constant: an integer type argument is a number or an integer parameter",
                                    path.text()
                                ),
                            )
                            .at(t.span)
                            .help("write its value; constants as type arguments may come later (SPEC §5)"),
                        );
                        Ty::Error
                    }
                    Some(Item::Const(_)) => {
                        self.err(
                            Diagnostic::new(
                                &E0402,
                                format!("`{}` is a constant, not a type", path.text()),
                            )
                            .at(t.span),
                        );
                        Ty::Error
                    }
                    Some(Item::Drop(_)) => {
                        self.err(
                            Diagnostic::new(
                                &E0402,
                                format!("`{}` is a drop's namespace, not a type", path.text()),
                            )
                            .at(t.span),
                        );
                        Ty::Error
                    }
                    None => Ty::Error,
                }
            }
            ast::TypeKind::SelfType => match scope.owner {
                Some(o) => self.self_type(o),
                None => {
                    self.err(
                        Diagnostic::new(
                            &E0402,
                            "`self` as a type is only meaningful inside a type",
                        )
                        .at(t.span),
                    );
                    Ty::Error
                }
            },
            ast::TypeKind::Nilable(inner) => {
                let i = self.resolve_ty(inner, scope);
                let nil = self.prog.prim(Prim::Nil);
                self.prog.union_of([i, nil])
            }
            ast::TypeKind::Union(members) => {
                let ms: Vec<Ty> = members.iter().map(|m| self.resolve_ty(m, scope)).collect();
                self.prog.union_of(ms)
            }
            ast::TypeKind::Pointer(inner) => {
                let i = self.resolve_ty(inner, scope);
                match self.prog.prims.get(&Prim::Pointer).copied() {
                    Some(p) => self.apply_type(p, vec![i], t.span, "Pointer"),
                    None => Ty::Error,
                }
            }
            ast::TypeKind::Tuple(elems) => {
                let ts: Vec<Ty> = elems.iter().map(|e| self.resolve_ty(e, scope)).collect();
                self.tuple_ty(ts, t.span)
            }
            ast::TypeKind::Proc { params, muts, ret } => {
                let ps: Vec<Ty> = params.iter().map(|p| self.resolve_ty(p, scope)).collect();
                let r = match ret {
                    Some(r) => self.resolve_ty(r, scope),
                    None => self.prog.prim(Prim::Nil),
                };
                self.prog.proc_of(ProcTy {
                    params: ps,
                    muts: muts.clone(),
                    ret: r,
                })
            }
        }
    }

    /// An integer type argument as written: a literal without a suffix,
    /// 0 to `Int32::MAX` (SPEC §5); E0513 otherwise.
    fn int_arg(&mut self, text: &str, span: Span) -> Ty {
        let digits = text.replace('_', "");
        let value = digits.parse::<i64>().ok();
        let why = match value {
            Some(v) if (0..=i64::from(i32::MAX)).contains(&v) => return Ty::Int(v),
            Some(v) if v < 0 => "a size can't be negative".to_string(),
            Some(_) => "it's over 2,147,483,647, the largest size".to_string(),
            None if digits.chars().all(|c| c.is_ascii_digit() || c == '-') => {
                "it's over 2,147,483,647, the largest size".to_string()
            }
            None => "an integer type argument is written without a suffix or base".to_string(),
        };
        self.err(
            Diagnostic::new(
                &E0513,
                format!("`{text}` can't be an integer type argument: {why}"),
            )
            .at(span)
            .help("write a number from 0 to 2,147,483,647, like `16` (SPEC §5)"),
        );
        Ty::Error
    }

    /// The tuple type of `elems`: `Tuple2` to `Tuple8` in the core library
    /// (std/core/tuple.rn).
    pub fn tuple_ty(&mut self, elems: Vec<Ty>, span: Span) -> Ty {
        let n = elems.len();
        match self.core_type_named(&format!("Tuple{n}")) {
            Some(id) => self.apply_type(id, elems, span, "Tuple"),
            None => {
                self.err(
                    Diagnostic::new(&E0402, format!("a tuple holds 2 to 8 values, not {n}"))
                        .at(span)
                        .help("use a struct"),
                );
                Ty::Error
            }
        }
    }

    /// The number of values in a tuple type, or `None` if `ty` isn't one.
    pub fn tuple_arity(&self, ty: Ty) -> Option<usize> {
        let (t, args) = self.prog.head(ty)?;
        let core = self.core?;
        let def = self.prog.ty(t);
        (def.drop == core && def.name == format!("Tuple{}", args.len()) && args.len() >= 2)
            .then_some(args.len())
    }

    /// Resolves a constant path, reporting failures. `None` after an error.
    /// A named struct with type arguments: checks their number and the
    /// parameters' constraints (E0504, E0506).
    pub fn apply_type(&mut self, id: TypeId, args: Vec<Ty>, span: Span, written: &str) -> Ty {
        let params = self.prog.ty(id).params.clone();
        if params.is_empty() && args.is_empty() {
            return Ty::Named(id);
        }
        if params.len() != args.len() {
            let names: Vec<String> = params
                .iter()
                .map(|p| self.prog.params[p.0 as usize].name.clone())
                .collect();
            let msg = if params.is_empty() {
                format!("`{written}` isn't generic, so it takes no type arguments")
            } else if args.is_empty() {
                format!(
                    "`{written}` is generic: write its type arguments, `{written}({})`",
                    names.join(", ")
                )
            } else {
                format!(
                    "`{written}` takes {} type argument{}, not {}",
                    params.len(),
                    if params.len() == 1 { "" } else { "s" },
                    args.len()
                )
            };
            self.err(Diagnostic::new(&E0504, msg).at(span));
            return Ty::Error;
        }
        if args.contains(&Ty::Error) {
            return Ty::Error;
        }
        // Integer parameters take integers, type parameters types (E0512).
        for (p, a) in params.iter().zip(&args) {
            let pdef = &self.prog.params[p.0 as usize];
            let (pname, want_int) = (pdef.name.clone(), pdef.int);
            if want_int == self.prog.is_int_arg(*a) {
                continue;
            }
            let an = self.prog.ty_name(*a);
            let (msg, help) = if want_int {
                (
                    format!("`{written}`'s `{pname}` is an integer, but `{an}` is a type"),
                    format!(
                        "write a number such as `4`, or an integer parameter (`forall {pname} : Int64`)"
                    ),
                )
            } else {
                let what = match a {
                    Ty::Param(q) => format!(
                        "`{}`, an integer parameter",
                        self.prog.params[q.0 as usize].name
                    ),
                    _ => format!("the number `{an}`"),
                };
                (
                    format!("`{written}`'s `{pname}` is a type, not {what}"),
                    "write a type here; integer arguments go only where a parameter is declared `: Int64` (SPEC §5)".to_string(),
                )
            };
            self.err(Diagnostic::new(&E0512, msg).at(span).help(help));
            return Ty::Error;
        }
        if self.prog.ty(id).kind == TypeKind::Primitive(Prim::Atomic)
            && !self.prog.has_params(args[0])
            && !matches!(
                self.prog.prim_of(args[0]),
                Some(Prim::Int32 | Prim::Int64 | Prim::Bool)
            )
        {
            let an = self.prog.ty_name(args[0]);
            self.err(
                Diagnostic::new(
                    &E0506,
                    format!("`Atomic` holds an Int32, Int64 or Bool, not {an}"),
                )
                .at(span)
                .help("share other values with `Shared(T)`"),
            );
            return Ty::Error;
        }
        if self.prog.ty(id).kind == TypeKind::Primitive(Prim::Pointer)
            && !self.prog.has_params(args[0])
            && !self.is_c_type(args[0], true)
        {
            let an = self.prog.ty_name(args[0]);
            self.err(
                Diagnostic::new(&E0903, format!("a pointer can't point at {an}"))
                    .at(span)
                    .help("pointers point at numbers, Bool, pointers, `lib` structs, or Void (SPEC §12)"),
            );
            return Ty::Error;
        }
        self.check_constraints(&params, &args, span, &format!("`{written}`"));
        let ty = self.prog.app(id, args);
        if !self.prog.has_params(ty) {
            self.pending_sizes.push((ty, span));
        }
        ty
    }

    /// Whether C can see values of this type: a number, `Bool`, a pointer
    /// or a `lib` struct (and `Void`, behind a pointer, with `void_ok`).
    pub fn is_c_type(&self, t: Ty, void_ok: bool) -> bool {
        if let Some(p) = self.prog.prim_of(t) {
            return p.int_range().is_some()
                || p.is_float()
                || p == Prim::Bool
                || (void_ok && p == Prim::Void);
        }
        match self.prog.head(t) {
            Some((id, _)) => {
                self.prog.ty(id).c_struct
                    || self.prog.ty(id).kind == TypeKind::Primitive(Prim::Pointer)
            }
            None => false,
        }
    }

    /// Whether this is a pointer type.
    pub fn is_pointer(&self, t: Ty) -> bool {
        self.prog
            .head(t)
            .is_some_and(|(id, _)| self.prog.ty(id).kind == TypeKind::Primitive(Prim::Pointer))
    }

    /// An interface type, for a constraint or an `include`: a module,
    /// possibly generic (`Comparable(T)`).
    pub fn resolve_iface(&mut self, t: &ast::Type, scope: Scope) -> Ty {
        let ast::TypeKind::Named { path, args } = &t.kind else {
            self.err(
                Diagnostic::new(&E0402, "an interface is a module, like `Comparable(T)`")
                    .at(t.span),
            );
            return Ty::Error;
        };
        let args: Vec<Ty> = args.iter().map(|a| self.resolve_ty(a, scope)).collect();
        match self.resolve_path(path, scope) {
            Some(Item::Type(id)) if self.prog.ty(id).kind == TypeKind::Module => {
                let n = self.prog.ty(id).params.len();
                if n != args.len() {
                    self.err(
                        Diagnostic::new(
                            &E0504,
                            format!(
                                "`{}` takes {n} type argument{}, not {}",
                                path.text(),
                                if n == 1 { "" } else { "s" },
                                args.len()
                            ),
                        )
                        .at(t.span),
                    );
                    return Ty::Error;
                }
                if args.is_empty() {
                    Ty::Named(id)
                } else {
                    self.prog.app(id, args)
                }
            }
            Some(Item::Type(id)) if self.prog.ty(id).kind == TypeKind::Unsupported => Ty::Error,
            Some(_) => {
                self.err(
                    Diagnostic::new(&E0402, format!("`{}` isn't an interface", path.text()))
                        .at(t.span)
                        .help("constraints and `include` name modules with abstract methods, like `Comparable(T)`"),
                );
                Ty::Error
            }
            None => Ty::Error,
        }
    }

    pub fn resolve_path(&mut self, path: &ast::Path, scope: Scope) -> Option<Item> {
        self.resolve_path_as(path, scope, false)
    }

    /// Like [`Self::resolve_path`]; `as_value` words errors for a value position.
    pub fn resolve_path_as(
        &mut self,
        path: &ast::Path,
        scope: Scope,
        as_value: bool,
    ) -> Option<Item> {
        let first = &path.names[0];
        let mut item = if path.global {
            // `::String`: the drop's top level, then the
            // prelude's.
            let own = self.ns[self.roots[scope.drop].0 as usize]
                .entries
                .get(&first.text)
                .map(|e| e.item);
            let core = self
                .core
                .and_then(|c| self.ns[self.roots[c].0 as usize].entries.get(&first.text))
                .map(|e| e.item);
            match own.or(core) {
                Some(i) => i,
                None => {
                    self.unknown_type(first, scope, as_value);
                    return None;
                }
            }
        } else {
            match self.lookup(scope, &first.text) {
                Lookup::Found(i) => i,
                Lookup::NotRequired { file } => {
                    let d = self.require_fix(scope, file, first.span, &format!("`{}`", first.text));
                    self.err(d);
                    return None;
                }
                Lookup::DropNotRequired(d) => {
                    let diag = self.drop_require_diag(scope, d, first.span);
                    self.err(diag);
                    return None;
                }
                Lookup::NotFound => {
                    self.unknown_type(first, scope, as_value);
                    return None;
                }
            }
        };
        self.saw(first.span, item, scope, true);
        for (i, seg) in path.names.iter().enumerate().skip(1) {
            item = self.alias_as_type(item, seg.span);
            if let Item::Type(t) = item
                && self.prog.ty(t).kind == TypeKind::Unsupported
            {
                return None;
            }
            match self.lookup_in(item, &seg.text, scope.drop) {
                Ok(found) => {
                    if let Item::Type(t) = item
                        && !self.declares_itself(t, &seg.text)
                    {
                        self.saw_through_drop(path.names[i - 1].span);
                    }
                    item = found;
                    self.saw(seg.span, item, scope, false);
                }
                Err(true) => {
                    let d = match item {
                        Item::Drop(d) => d,
                        Item::Type(t) => self.prog.ty(t).drop,
                        _ => scope.drop,
                    };
                    let dn = self.input.drops[d].name.clone();
                    self.err(
                        Diagnostic::new(
                            &E0412,
                            format!("`{}` is private to drop `{dn}`", seg.text),
                        )
                        .at(seg.span)
                        .note(format!(
                            "it's declared `private`: only code in the `{dn}` drop uses it"
                        )),
                    );
                    return None;
                }
                Err(false) => {
                    let container = path
                        .names
                        .iter()
                        .take_while(|n| !std::ptr::eq(*n, seg))
                        .map(|n| n.text.as_str())
                        .collect::<Vec<_>>()
                        .join("::");
                    let mut d = Diagnostic::new(
                        &E0402,
                        format!("`{container}` has no type or constant `{}`", seg.text),
                    )
                    .at(seg.span);
                    // `String::Builder` and `IO::Memory` in other languages: a
                    // String grows in place with `<<`.
                    if matches!(
                        (container.as_str(), seg.text.as_str()),
                        ("String", "Builder") | ("IO", "Memory")
                    ) {
                        d = d.help(
                            "build a string by appending to one: `s = \"\"`, then `s << part`; `<<` grows it in place",
                        );
                    }
                    self.err(d);
                    return None;
                }
            }
        }
        if as_value {
            item = self.alias_as_type(item, path.span);
        }
        Some(item)
    }

    /// An alias of a struct or class (no type arguments) stands for the
    /// type in a path or as a receiver: `Http::Params.parse(...)`,
    /// `Http::Params::MAX_FIELDS`, `Http::Params::Builder` through
    /// `alias Params = Uri::Params`. Other aliases
    /// (unions, generic instances, procs, tuples) stay aliases.
    fn alias_as_type(&mut self, item: Item, span: Span) -> Item {
        let Item::Alias(a) = item else {
            return item;
        };
        let ty = self.resolve_alias(a, span);
        // An alias of a module or a drop's namespace stands for it (SPEC
        // §3, Q25a).
        if let Some(target) = self.aliases[a].target {
            return target;
        }
        match ty {
            Ty::Named(t) if self.prog.ty(t).params.is_empty() => Item::Type(t),
            _ => item,
        }
    }

    fn unknown_type(&mut self, name: &ast::Name, scope: Scope, as_value: bool) {
        let mut names = self.visible_names(scope, true);
        if as_value {
            names.extend(self.visible_names(scope, false));
        }
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut d = if as_value {
            Diagnostic::new(
                &rain_diagnostics::codes::E0401,
                format!("unknown name `{}`", name.text),
            )
            .at(name.span)
            .label("not a constant or type in scope")
        } else {
            Diagnostic::new(&E0402, format!("unknown type `{}`", name.text))
                .at(name.span)
                .label("not a type in scope")
        };
        let qualified = self.name_in_required_drops(&name.text, scope, as_value);
        if let [q] = qualified.as_slice() {
            d = d.fix(format!("use `{q}`"), name.span, q, Applicability::Auto);
        } else if !qualified.is_empty() {
            let shown: Vec<String> = qualified.iter().map(|q| format!("`{q}`")).collect();
            d = d.help(format!("the required drops define {}", shown.join(" and ")));
        } else if let Some(c) = closest(&name.text, &refs) {
            d = d.fix(
                format!("use `{c}`"),
                name.span,
                c,
                Applicability::Suggestion,
            );
        }
        self.err(d);
    }

    /// `Drop::Name` for each drop the file requires whose top level (or
    /// main type) defines `name` publicly: a type, or with `as_value` also
    /// a constant. In the file's order of requires.
    fn name_in_required_drops(&self, name: &str, scope: Scope, as_value: bool) -> Vec<String> {
        let mut out = Vec::new();
        for &d in &self.input_file(scope).drop_requires {
            let mut found = self.lookup_in(Item::Drop(d), name, scope.drop).ok();
            if found.is_none()
                && let Some(t) = self.main_type(d)
            {
                found = self.lookup_in(Item::Type(t), name, scope.drop).ok();
            }
            let fits = match found {
                Some(Item::Type(_) | Item::Alias(_)) => true,
                Some(_) => as_value,
                None => false,
            };
            if fits {
                out.push(format!("{}::{name}", self.input.drops[d].namespace));
            }
        }
        out
    }

    fn resolve_alias(&mut self, a: usize, use_span: Span) -> Ty {
        if let Some(t) = self.aliases[a].resolved {
            return t;
        }
        if self.aliases[a].resolving {
            self.err(Diagnostic::new(&E0418, "this alias refers to itself").at(use_span));
            return Ty::Error;
        }
        self.aliases[a].resolving = true;
        let (ty, scope) = (
            std::rc::Rc::clone(&self.aliases[a].ty),
            self.aliases[a].scope,
        );
        // `alias Objects = ShelfObjects`, `alias Store = Shelf::Objects`: a
        // module (not an interface, which is a type) or a drop's namespace, which the alias
        // then stands for; an alias of such an alias too (SPEC §3, Q25a).
        if let ast::TypeKind::Named { path, args } = &ty.kind
            && args.is_empty()
        {
            let target = match self.resolve_path(path, scope) {
                None => {
                    self.aliases[a].resolved = Some(Ty::Error);
                    self.aliases[a].resolving = false;
                    return Ty::Error;
                }
                Some(Item::Drop(d)) => Some(Item::Drop(d)),
                Some(Item::Type(id))
                    if self.prog.ty(id).kind == TypeKind::Module
                        && self.prog.ty(id).params.is_empty()
                        && !self.is_interface(id) =>
                {
                    Some(Item::Type(id))
                }
                Some(Item::Alias(b)) => {
                    self.resolve_alias(b, use_span);
                    self.aliases[b].target
                }
                Some(_) => None,
            };
            if target.is_some() {
                self.aliases[a].target = target;
                self.aliases[a].resolved = Some(Ty::Error);
                self.aliases[a].resolving = false;
                return Ty::Error;
            }
        }
        let t = self.resolve_ty(&ty, scope);
        self.aliases[a].resolved = Some(t);
        self.aliases[a].resolving = false;
        t
    }

    // ----- signatures -----

    pub fn resolve_signatures(&mut self) {
        // Constraints first: types used with generic parameters are checked
        // against them.
        for (p, cs, scope, env) in std::mem::take(&mut self.pending_params) {
            self.generic_env = env;
            if self.prog.params[p.0 as usize].int {
                // `N : Int64` declares an integer; it takes no interfaces.
                if cs.len() > 1 {
                    let name = self.prog.params[p.0 as usize].name.clone();
                    let span = cs
                        .iter()
                        .find(|c| !is_int64(c))
                        .map_or(cs[0].span, |c| c.span);
                    self.err(
                        Diagnostic::new(
                            &E0512,
                            format!("`{name}` is an integer parameter (`{name} : Int64`), so it takes no interfaces"),
                        )
                        .at(span)
                        .help(format!("write `{name} : Int64` alone")),
                    );
                }
                continue;
            }
            for c in cs {
                let i = self.resolve_iface(c, scope);
                if i != Ty::Error {
                    self.prog.params[p.0 as usize].constraints.push(i);
                }
            }
        }
        self.generic_env.clear();
        // Includes, then each interface's `Self`, constrained by it.
        for (t, inc, scope) in std::mem::take(&mut self.pending_includes) {
            self.generic_env = self.type_env(t);
            let i = self.resolve_iface(inc, scope);
            if i != Ty::Error {
                if self.prog.ty(t).includes.contains(&i) {
                    let n = self.prog.ty_name(i);
                    self.err(
                        Diagnostic::new(&E0410, format!("{n} is included twice")).at(inc.span),
                    );
                } else {
                    self.prog.types[t.0 as usize].includes.push(i);
                    self.include_spans.push((t, i, inc.span));
                }
            }
        }
        self.generic_env.clear();
        self.resolve_parents();
        for t in 0..self.prog.types.len() {
            let tid = TypeId(t as u32);
            if let Some(s) = self.prog.types[t].self_param {
                let args: Vec<Ty> = self.prog.types[t]
                    .params
                    .iter()
                    .map(|p| Ty::Param(*p))
                    .collect();
                let me = if args.is_empty() {
                    Ty::Named(tid)
                } else {
                    self.prog.app(tid, args)
                };
                let mut cs = vec![me];
                cs.extend(self.prog.types[t].includes.clone());
                self.prog.params[s.0 as usize].constraints = cs;
            }
        }
        for a in 0..self.aliases.len() {
            let span = self.aliases[a].ty.span;
            self.resolve_alias(a, span);
        }
        // Fields.
        for (t, f, scope) in std::mem::take(&mut self.pending_fields) {
            self.generic_env = self.type_env(t);
            let ty = self.resolve_ty(&f.ty, scope);
            let def = &self.prog.types[t.0 as usize];
            if def.fields.iter().any(|x| x.name == f.name.text) {
                self.err(
                    Diagnostic::new(
                        &E0410,
                        format!("field `@{}` is declared twice", f.name.text),
                    )
                    .at(f.name.span),
                );
                continue;
            }
            let idx = self.prog.types[t.0 as usize].fields.len();
            let mut opts = FieldOpts {
                default: f.default.as_ref().map(rain_syntax::print::expr),
                ..FieldOpts::default()
            };
            for a in &f.annotations {
                let name = a.path.text();
                if name != "Json::Field" && name != "Yaml::Field" {
                    self.err(
                        Diagnostic::new(&E0418, format!("there's no field annotation `{name}`"))
                            .at(a.span)
                            .help("field annotations are `@[Json::Field(...)]` and `@[Yaml::Field(...)]`"),
                    );
                    continue;
                }
                let format = name.trim_end_matches("::Field").to_string();
                self.field_anns.push((t, format, a.span));
                for arg in a.args.iter().flatten() {
                    match arg {
                        ast::Arg::Named(n, v) if n.text == "key" => match &v.kind {
                            AK::Str(lit) => match lit.parts.as_slice() {
                                [ast::StrPart::Text(k)] => opts.key = Some(k.clone()),
                                [] => opts.key = Some(String::new()),
                                _ => self.err(
                                    Diagnostic::new(&E0418, "`key:` takes a plain string")
                                        .at(v.span),
                                ),
                            },
                            _ => self
                                .err(Diagnostic::new(&E0418, "`key:` takes a string").at(v.span)),
                        },
                        ast::Arg::Named(n, v) if n.text == "ignore" => match &v.kind {
                            AK::Bool(b) => opts.ignore = *b,
                            _ => self.err(
                                Diagnostic::new(&E0418, "`ignore:` takes `true` or `false`")
                                    .at(v.span),
                            ),
                        },
                        ast::Arg::Named(n, _) => self.err(
                            Diagnostic::new(&E0418, format!("`{name}` has no option `{}`", n.text))
                                .at(n.span)
                                .help("the options are `key:` and `ignore:`"),
                        ),
                        _ => self.err(
                            Diagnostic::new(
                                &E0418,
                                format!("`{name}` takes named options: `key:`, `ignore:`"),
                            )
                            .at(a.span),
                        ),
                    }
                }
            }
            self.field_opts.insert((t, idx), opts);
            self.prog.types[t.0 as usize].fields.push(FieldDef {
                name: f.name.text.clone(),
                ty,
                default: None,
                accessor: f.accessor,
                accessor_drop: f.private_drop,
                span: f.name.span,
                default_span: f.default.as_ref().map(|d| d.span),
            });
            self.pending_field_defaults
                .push((t, self.prog.ty(t).fields.len() - 1, f, scope));
        }
        self.inherit_fields();
        // Enum variants' payloads: read through getters once narrowed.
        for (vt, p, scope) in std::mem::take(&mut self.pending_variant_fields) {
            let ty = match &p.ty {
                Some(t) => self.resolve_ty(t, scope),
                None => {
                    self.err(
                        Diagnostic::new(&E0406, format!("payload `{}` needs a type", p.name.text))
                            .at(p.name.span)
                            .help(format!("write `{} : Type`", p.name.text)),
                    );
                    Ty::Error
                }
            };
            self.prog.types[vt.0 as usize].fields.push(FieldDef {
                name: p.name.text.clone(),
                ty,
                default: None,
                accessor: Some(ast::AccessorKind::Getter),
                accessor_drop: false,
                span: p.name.span,
                default_span: None,
            });
        }
        // C functions.
        for (id, fun, scope) in std::mem::take(&mut self.pending_funs) {
            self.resolve_fun(id, fun, scope);
        }
        // Parameters and return types.
        for i in 0..self.pending_fns.len() {
            let (id, def, scope) = (
                self.pending_fns[i].id,
                self.pending_def(i),
                self.pending_fns[i].scope,
            );
            self.generic_env = self.func_env(id);
            // What the method requires of its owner's parameters
            // (`forall T : Hashable` in `Array(T)`) holds in its signature
            // too: `def tally : Hash(T, Int64) forall T : Hashable`.
            self.requiring = self.prog.requires.get(&id).cloned().unwrap_or_default();
            let mut params = Vec::new();
            for p in &def.params {
                let ty = match &p.ty {
                    Some(t) => self.resolve_ty(t, scope),
                    None => {
                        self.err(
                            Diagnostic::new(
                                &E0406,
                                format!("parameter `{}` needs a type", p.name.text),
                            )
                            .at(p.name.span)
                            .help(format!("write `{} : Type`", p.name.text)),
                        );
                        Ty::Error
                    }
                };
                // `*parts : String`: an `Array(String)` of the positional
                // arguments from here on, empty when there are none.
                let ty = if p.splat {
                    if self.prog.splats.contains_key(&id) {
                        self.err(
                            Diagnostic::new(&E0406, "a method takes at most one splat parameter")
                                .at(p.span),
                        );
                    }
                    self.prog.splats.insert(id, params.len());
                    if ty == Ty::Error {
                        ty
                    } else {
                        self.prog.array_of(ty)
                    }
                } else {
                    ty
                };
                params.push(ParamDef {
                    name: p.name.text.clone(),
                    ty,
                    mode: p.mode,
                    default: None,
                });
            }
            match &def.block_param {
                Some(bp) => match &bp.ty {
                    Some(t) => match &t.kind {
                        ast::TypeKind::Proc {
                            params: ps,
                            muts,
                            ret,
                        } => {
                            let params = ps.iter().map(|p| self.resolve_ty(p, scope)).collect();
                            let ret = match ret {
                                Some(r) => self.resolve_ty(r, scope),
                                None => self.prog.prim(Prim::Nil),
                            };
                            self.prog.funcs[id.0 as usize].block = Some(BlockSig {
                                params,
                                muts: muts.clone(),
                                ret,
                            });
                        }
                        _ => self.err(
                            Diagnostic::new(&E0406, "a block's type is written `T -> U`")
                                .at(t.span)
                                .help("for example `& : String -> Nil`, or `& : (K, V) -> Bool`"),
                        ),
                    },
                    None if def.private => {
                        self.infer_block.insert(id);
                    }
                    None => self.err(
                        Diagnostic::new(
                            &E0406,
                            format!("public method `{}` needs its block's type", def.name.text),
                        )
                        .at(bp.span)
                        .help(
                            "write what the block receives and returns: `& : T -> Nil` (SPEC §8)",
                        ),
                    ),
                },
                None if crate::strip::body_yields(&def.body) => {
                    if def.private {
                        self.infer_block.insert(id);
                    } else {
                        self.err(
                            Diagnostic::new(&E0406, format!("public method `{}` yields, so it needs a block parameter", def.name.text))
                                .at(def.name.span)
                                .help("declare what the block receives and returns: `& : T -> Nil` (SPEC §8)"),
                        );
                    }
                }
                None => {}
            }

            let ret = match &def.ret {
                Some(t) => self.resolve_ty(t, scope),
                None if def.one_line
                    && !def.private
                    && !matches!(self.prog.func(id).body, FuncBody::Intrinsic) =>
                {
                    self.err(
                        Diagnostic::new(&E0406, format!("public method `{}` needs a return type", def.name.text))
                            .at(def.name.span)
                            .help("a public method without a return type returns Nil; write `def name : Type = ...`"),
                    );
                    Ty::Error
                }
                None if def.private => Ty::Error, // inferred from the body
                None => self.prog.prim(Prim::Nil),
            };
            let f = &mut self.prog.funcs[id.0 as usize];
            f.params = params;
            f.ret = ret;
            self.check_predicate(&def.name, ret);
        }
        self.requiring.clear();
        self.generic_env.clear();
        self.generate_members();
        self.generate_delegates();
        self.check_overloads();
        self.compute_copy();
        self.check_type_sizes();
        self.generate_derives();
        self.generate_invariants();
        self.check_includes();
        self.check_replaced_defaults();
        self.check_overrides();
        self.check_dyn();
        self.check_exports();
    }

    /// A hidden method for each struct and class whose values have an
    /// `invariant` (its own or a parent class's), checking every clause on
    /// entry: `new` and the type's public methods that may change a value
    /// call it (SPEC §3, "Contracts"). A subclass's inherits its parent's
    /// clauses.
    fn generate_invariants(&mut self) {
        let own = |c: &Checker, t: TypeId| c.invariant_clauses.contains_key(&t);
        let mut made: BTreeMap<TypeId, FuncId> = BTreeMap::new();
        for i in 0..self.prog.types.len() {
            let t = TypeId(i as u32);
            if self.prog.ty(t).kind != TypeKind::Struct {
                continue;
            }
            let mut has = own(self, t);
            let mut a = self.prog.ty(t).parent;
            let mut n = 0;
            while let Some(p) = a
                && !has
                && n < 256
            {
                has = own(self, p);
                a = self.prog.ty(p).parent;
                n += 1;
            }
            let Some(&scope) = self.type_scopes.get(&t) else {
                continue;
            };
            if !has {
                continue;
            }
            let clauses = self.invariant_clauses.get(&t).cloned().unwrap_or_default();
            let span = clauses.first().map_or(self.prog.ty(t).span, |c| c.span);
            let def = std::rc::Rc::new(ast::Def {
                annotations: Vec::new(),
                private: true,
                private_drop: false,
                is_abstract: false,
                is_override: false,
                class_method: false,
                name: ast::Name {
                    text: INVARIANT.into(),
                    span,
                },
                parens: false,
                params: Vec::new(),
                block_param: None,
                ret: None,
                forall: Vec::new(),
                body: Vec::new(),
                // Generated: no `end` keyword to point at.
                one_line: true,
                contracts: clauses.clone(),
            });
            let nil = self.prog.prim(Prim::Nil);
            let file = self.prog.ty(t).span.file;
            let drop = self.prog.ty(t).drop;
            let id = self.new_func(
                FuncDef {
                    name: INVARIANT.into(),
                    owner: Owner::Instance(t),
                    params: Vec::new(),
                    ret: nil,
                    type_params: Vec::new(),
                    block: None,
                    body: FuncBody::Missing,
                    private: true,
                    private_drop: false,
                    drop,
                    file,
                    span,
                },
                true,
            );
            self.prog.types[t.0 as usize]
                .methods
                .entry(INVARIANT.into())
                .or_default()
                .push(id);
            if !clauses.is_empty() {
                self.prog.contracts.insert(id, clauses);
            }
            self.fn_source[id.0 as usize] = Some(self.pending_fns.len());
            self.pending_fns.push(PendingFn {
                id,
                scope,
                span,
                name: span,
                derived: true,
            });
            self.derived_defs.insert(id, def.clone());
            self.pending_defs.push(Some(DefRef::Derived(def)));
            made.insert(t, id);
        }
        // Each inherits its nearest ancestor's.
        for (&t, &id) in &made {
            let mut a = self.prog.ty(t).parent;
            while let Some(p) = a {
                if let Some(&pid) = made.get(&p) {
                    self.prog.contract_parents.insert(id, vec![pid]);
                    break;
                }
                a = self.prog.ty(p).parent;
            }
        }
        self.prog.invariants.extend(made);
    }

    /// `@[Export]` functions: C types only (plus `String`), read-only
    /// parameters, and C names that are identifiers and unique (SPEC §12).
    fn check_exports(&mut self) {
        let string = self.prog.prim(Prim::String);
        let nil = self.prog.prim(Prim::Nil);
        let mut seen: BTreeMap<String, Span> = BTreeMap::new();
        for (id, name, span) in std::mem::take(&mut self.pending_exports) {
            let f = self.prog.func(id).clone();
            let mut ok = true;
            let ident = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !ident {
                self.err(
                    Diagnostic::new(&E0909, format!("`{name}` isn't a C name"))
                        .at(span)
                        .help(format!(
                            "give it one: `@[Export(\"{}\")]`",
                            name.trim_end_matches(['?', '!'])
                        )),
                );
                ok = false;
            } else if let Some(prev) = seen.get(&name) {
                self.err(
                    Diagnostic::new(&E0909, format!("two functions are exported as `{name}`"))
                        .at(span)
                        .secondary(*prev, "the other one"),
                );
                ok = false;
            }
            seen.insert(name.clone(), span);
            for p in &f.params {
                let fine = self.c_scalar(p.ty) || p.ty == string || p.ty == Ty::Error;
                if !fine {
                    self.err(
                        Diagnostic::new(
                            &E0909,
                            format!(
                                "an exported function can't take `{}`",
                                self.prog.ty_name(p.ty)
                            ),
                        )
                        .at(span)
                        .help("C passes numbers, Bool, pointers and String (SPEC §12)"),
                    );
                    ok = false;
                }
                if p.mode != ast::Mode::Borrow {
                    self.err(
                        Diagnostic::new(
                            &E0909,
                            format!("exported parameter `{}` can't be `mut` or `own`", p.name),
                        )
                        .at(span),
                    );
                    ok = false;
                }
            }
            if f.block.is_some() {
                self.err(
                    Diagnostic::new(&E0909, "an exported function can't take a block").at(span),
                );
                ok = false;
            }
            let r = f.ret;
            if !(self.c_scalar(r) || r == string || r == nil || r == Ty::Error) {
                self.err(
                    Diagnostic::new(
                        &E0909,
                        format!(
                            "an exported function can't return `{}`",
                            self.prog.ty_name(r)
                        ),
                    )
                    .at(span)
                    .help("C gets numbers, Bool, pointers, String or nothing back (SPEC §12)"),
                );
                ok = false;
            }
            if ok {
                self.prog.exports.push(ExportDef {
                    func: id,
                    name,
                    span,
                });
            }
        }
    }

    /// A core library type by name (`Hashable`, `Hasher`, `Comparable`).
    pub(crate) fn core_type_named(&self, name: &str) -> Option<TypeId> {
        let core = self.core?;
        self.prog
            .types
            .iter()
            .position(|t| t.name == name && t.drop == core)
            .map(|i| TypeId(i as u32))
    }

    /// `@[Derive(Eq, Hash, Debug, Clone, Compare)]`: each derive's methods,
    /// queued for checking like written ones (SPEC §3, §11).
    fn generate_derives(&mut self) {
        // Enums whose members carry no data print as the member's name.
        for (t, scope) in std::mem::take(&mut self.pending_enum_names) {
            let variants = self.prog.ty(t).variants.clone();
            if variants.iter().any(|v| !self.prog.ty(*v).fields.is_empty()) {
                continue;
            }
            let names: Vec<String> = variants
                .iter()
                .map(|v| {
                    let n = &self.prog.ty(*v).name;
                    n.rsplit("::").next().unwrap_or(n).to_string()
                })
                .collect();
            let span = self.prog.ty(t).span;
            let string = self.prog.prim(Prim::String);
            for m in ["to_s", "inspect"] {
                if self.prog.ty(t).methods.contains_key(m) {
                    continue;
                }
                self.add_derived(
                    t,
                    crate::derive::enum_name(m, &names, span),
                    Vec::new(),
                    string,
                    scope,
                    span,
                );
            }
            self.derive_include(t, "Printable", span);
            self.derive_include(t, "Inspectable", span);
        }
        // A field annotation needs its format's derive on the type.
        let mut serial: std::collections::BTreeSet<(TypeId, String)> = Default::default();
        for (t, ann, _) in &self.pending_derives {
            for a in ann.args.iter().flatten() {
                let text = match a {
                    ast::Arg::Type(ast::Type {
                        kind: ast::TypeKind::Named { path, .. },
                        ..
                    }) => path.text(),
                    ast::Arg::Pos(e) => match &e.kind {
                        AK::Path(p) => p.text(),
                        _ => continue,
                    },
                    _ => continue,
                };
                serial.insert((*t, text));
            }
        }
        self.serial_derives = serial.clone();
        for (t, format, span) in std::mem::take(&mut self.field_anns) {
            if !serial.contains(&(t, format.clone())) {
                let tn = self.prog.ty(t).name.clone();
                self.err(
                    Diagnostic::new(
                        &E0418,
                        format!("`@[{format}::Field]` does nothing: {tn} doesn't derive {format}"),
                    )
                    .at(span)
                    .help(format!(
                        "add `@[Derive({format})]` to {tn}, or remove the annotation"
                    )),
                );
            }
        }
        for (t, ann, scope) in std::mem::take(&mut self.pending_derives) {
            let names: Vec<(String, Span)> = ann
                .args
                .iter()
                .flatten()
                .filter_map(|a| match a {
                    ast::Arg::Type(ast::Type {
                        kind: ast::TypeKind::Named { path, .. },
                        span,
                    }) => Some((path.text(), *span)),
                    ast::Arg::Pos(e) => match &e.kind {
                        AK::Path(p) => Some((p.text(), e.span)),
                        _ => None,
                    },
                    _ => None,
                })
                .collect();
            let td = self.prog.ty(t);
            let tn = td.name.clone();
            if td.kind == TypeKind::Enum {
                self.derive_enum(t, &names, scope);
                continue;
            }
            if td.kind != TypeKind::Struct || td.is_abstract {
                self.err(
                    Diagnostic::new(&E0418, format!("`@[Derive]` on {tn}: only concrete structs and classes derive methods, so far"))
                        .at(ann.span),
                );
                continue;
            }
            let fields: Vec<crate::derive::DeriveField> = td
                .fields
                .iter()
                .map(|f| crate::derive::DeriveField {
                    name: f.name.clone(),
                    copy: matches!(f.ty, Ty::Named(id) if self.prog.ty(id).is_copy),
                    union: self.prog.is_union(f.ty) && self.prog.enum_of(f.ty).is_none(),
                })
                .collect();
            let short = tn.rsplit("::").next().unwrap_or(&tn).to_string();
            let me = self.self_type(t);
            let bool_ty = self.prog.prim(Prim::Bool);
            let nil = self.prog.prim(Prim::Nil);
            let string = self.prog.prim(Prim::String);
            let int32 = self.prog.prim(Prim::Int32);
            let wants: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
            let mut eq_done = false;
            for (n, nspan) in &names {
                let span = *nspan;
                match n.as_str() {
                    "Eq" | "Hash" if !eq_done && (n == "Eq" || !wants.contains(&"Eq")) => {
                        eq_done = true;
                        let other = vec![ParamDef {
                            name: "other".into(),
                            ty: me,
                            mode: ast::Mode::Borrow,
                            default: None,
                        }];
                        self.union_helpers(t, "eq", scope, span);
                        self.add_derived(
                            t,
                            crate::derive::eq(&fields, span),
                            other.clone(),
                            bool_ty,
                            scope,
                            span,
                        );
                        self.add_derived(t, crate::derive::ne(span), other, bool_ty, scope, span);
                        self.derive_include(t, "Equatable", span);
                        if n == "Hash" {
                            self.derive_hash(t, &fields, nil, scope, span);
                        }
                    }
                    "Eq" => {}
                    "Hash" => self.derive_hash(t, &fields, nil, scope, span),
                    "Debug" => {
                        // A union field prints through a helper that
                        // narrows it: `nil`, or its value's `inspect`.
                        let field_tys: Vec<(String, Ty)> = self
                            .prog
                            .ty(t)
                            .fields
                            .iter()
                            .map(|f| (f.name.clone(), f.ty))
                            .collect();
                        let mut text = format!("def inspect : String\n  \"{short}(");
                        let mut helpers = String::new();
                        for (i, (fname, fty)) in field_tys.iter().enumerate() {
                            let sep = if i == 0 { "" } else { ", " };
                            if self.prog.is_union(*fty) && self.prog.enum_of(*fty).is_none() {
                                text.push_str(&format!(
                                    "{sep}{fname}: #{{derive_inspect_{fname}}}"
                                ));
                                let mut arms = String::new();
                                for m in self.prog.union_members(*fty) {
                                    let body = if m == nil {
                                        "\"nil\"".to_string()
                                    } else {
                                        format!("@{fname}.inspect")
                                    };
                                    arms.push_str(&format!(
                                        "  in {} then {body}\n",
                                        self.source_ty_name(m, self.prog.ty(t).drop)
                                    ));
                                }
                                helpers.push_str(&format!(
                                    "private def derive_inspect_{fname} : String\n  case @{fname}\n{arms}  end\nend\n\n"
                                ));
                            } else {
                                text.push_str(&format!("{sep}{fname}: #{{@{fname}.inspect}}"));
                            }
                        }
                        text.push_str(")\"\nend\n\n");
                        text.push_str(&helpers);
                        let parsed = rain_syntax::parse_at(&text, span);
                        let before = self.prog.derived.len();
                        for item in parsed.file.items {
                            if let AK::Def(d) = item.kind {
                                self.add_derived(t, *d, Vec::new(), string, scope, span);
                            }
                        }
                        self.prog.derived.truncate(before);
                        self.prog.derived.push((t, text));
                        self.derive_include(t, "Inspectable", span);
                    }
                    // A derived `clone` would copy what `finalize` frees (a
                    // C handle kept as a number), and both copies would
                    // free it (SPEC §1.9).
                    "Clone" if self.prog.ty(t).methods.contains_key("finalize") => {
                        self.err(
                            Diagnostic::new(&E0607, format!("{tn} has `finalize`, so it can't derive `Clone`"))
                                .at(span)
                                .help(format!("a derived `clone` would copy what `finalize` frees, and both copies would free it; write `def clone : {short}` by hand, making what the copy owns its own")),
                        );
                    }
                    "Clone" => {
                        let path = ast::Path {
                            global: false,
                            names: vec![ast::Name {
                                text: short.clone(),
                                span,
                            }],
                            span,
                        };
                        self.union_helpers(t, "clone", scope, span);
                        self.add_derived(
                            t,
                            crate::derive::clone(&path, &fields, span),
                            Vec::new(),
                            me,
                            scope,
                            span,
                        );
                        self.derive_include(t, "Clone", span);
                    }
                    "Compare" => {
                        let other = vec![ParamDef {
                            name: "other".into(),
                            ty: me,
                            mode: ast::Mode::Borrow,
                            default: None,
                        }];
                        self.add_derived(
                            t,
                            crate::derive::compare(&fields, span),
                            other,
                            int32,
                            scope,
                            span,
                        );
                        if let Some(c) = self.core_type_named("Comparable") {
                            let iface = self.prog.app(c, vec![me]);
                            if !self.prog.types[t.0 as usize].includes.contains(&iface) {
                                self.prog.types[t.0 as usize].includes.push(iface);
                                self.include_spans.push((t, iface, span));
                            }
                        }
                    }
                    "Json" => self.derive_serial(t, crate::derive_json::Format::Json, scope, span),
                    "Yaml" => self.derive_serial(t, crate::derive_json::Format::Yaml, scope, span),
                    other => self.err(
                        Diagnostic::new(&E0418, format!("there's no `{other}` derive"))
                            .at(span)
                            .help("derives are `Eq`, `Hash`, `Debug`, `Clone` and `Compare`"),
                    ),
                }
            }
        }
    }

    /// A type as source code in drop `from` would write it: types of other
    /// drops (not the core library) get their namespace (`Json::Any`).
    pub(crate) fn source_ty_name(&self, ty: Ty, from: usize) -> String {
        match ty {
            Ty::Named(id) => self.prog.qualified_name(id, from),
            Ty::App(a) => {
                let (t, args) = self.prog.apps[a.0 as usize].clone();
                let args: Vec<String> =
                    args.iter().map(|x| self.source_ty_name(*x, from)).collect();
                format!(
                    "{}({})",
                    self.source_ty_name(Ty::Named(t), from),
                    args.join(", ")
                )
            }
            Ty::Union(u) => {
                let m = self.prog.unions[u.0 as usize].clone();
                let nil = self.prog.prim(Prim::Nil);
                if m.len() == 2 && m[1] == nil {
                    format!("{}?", self.source_ty_name(m[0], from))
                } else {
                    let parts: Vec<String> =
                        m.iter().map(|x| self.source_ty_name(*x, from)).collect();
                    parts.join(" | ")
                }
            }
            _ => self.prog.ty_name(ty),
        }
    }

    /// The private helpers `@[Derive(Eq, Hash, Clone)]` call for each union
    /// field (`derive_eq_NAME`, `derive_hash_NAME`, `derive_clone_NAME`):
    /// each narrows the field with `case` and handles one member per arm.
    fn union_helpers(&mut self, t: TypeId, kind: &str, scope: Scope, span: Span) {
        let nil = self.prog.prim(Prim::Nil);
        let fields: Vec<(String, Ty)> = self
            .prog
            .ty(t)
            .fields
            .iter()
            .filter(|f| self.prog.is_union(f.ty) && self.prog.enum_of(f.ty).is_none())
            .map(|f| (f.name.clone(), f.ty))
            .collect();
        if fields.is_empty() {
            return;
        }
        let me = self.self_type(t);
        let from = self.prog.ty(t).drop;
        let mut text = String::new();
        for (fname, fty) in &fields {
            let mut arms = String::new();
            for m in self.prog.union_members(*fty) {
                let copy = matches!(m, Ty::Named(id) if self.prog.ty(id).is_copy);
                let body = match (kind, m == nil) {
                    ("eq", true) => format!("other.@{fname}.nil?"),
                    ("eq", false) => format!("other.@{fname} == @{fname}"),
                    ("hash", true) => "h.add!(0_u8)".to_string(),
                    ("hash", false) => format!("h.add!(@{fname})"),
                    (_, true) => "nil".to_string(),
                    (_, false) if copy => format!("@{fname}"),
                    _ => format!("@{fname}.clone"),
                };
                arms.push_str(&format!(
                    "  in {} then {body}\n",
                    self.source_ty_name(m, from)
                ));
            }
            let head = match kind {
                "eq" => format!("derive_eq_{fname}(other : Self) : Bool"),
                "hash" => format!("derive_hash_{fname}(mut h : Hasher) : Nil"),
                _ => format!("derive_clone_{fname} : {}", self.source_ty_name(*fty, from)),
            };
            text.push_str(&format!(
                "private def {head}\n  case @{fname}\n{arms}  end\nend\n\n"
            ));
        }
        let parsed = rain_syntax::parse_at(&text, span);
        let before = self.prog.derived.len();
        let bool_ty = self.prog.prim(Prim::Bool);
        for (item, (_, fty)) in parsed.file.items.into_iter().zip(&fields) {
            if let AK::Def(d) = item.kind {
                let (params, ret) = match kind {
                    "eq" => (
                        vec![ParamDef {
                            name: "other".into(),
                            ty: me,
                            mode: ast::Mode::Borrow,
                            default: None,
                        }],
                        bool_ty,
                    ),
                    "hash" => match self.core_type_named("Hasher") {
                        Some(h) => (
                            vec![ParamDef {
                                name: "h".into(),
                                ty: Ty::Named(h),
                                mode: ast::Mode::Mut,
                                default: None,
                            }],
                            nil,
                        ),
                        None => continue,
                    },
                    _ => (Vec::new(), *fty),
                };
                self.add_derived(t, *d, params, ret, scope, span);
            }
        }
        self.prog.derived.truncate(before);
        self.prog.derived.push((t, text));
    }

    /// Makes a derived type include the core interface `name` (an
    /// `Equatable`, `Inspectable` or `Clone` without type parameters).
    fn derive_include(&mut self, t: TypeId, name: &str, span: Span) {
        if let Some(c) = self.core_type_named(name) {
            let iface = Ty::Named(c);
            if !self.prog.types[t.0 as usize].includes.contains(&iface) {
                self.prog.types[t.0 as usize].includes.push(iface);
                self.include_spans.push((t, iface, span));
            }
        }
    }

    fn derive_hash(
        &mut self,
        t: TypeId,
        fields: &[crate::derive::DeriveField],
        nil: Ty,
        scope: Scope,
        span: Span,
    ) {
        let Some(hasher) = self.core_type_named("Hasher") else {
            return;
        };
        let h = vec![ParamDef {
            name: "h".into(),
            ty: Ty::Named(hasher),
            mode: ast::Mode::Mut,
            default: None,
        }];
        self.union_helpers(t, "hash", scope, span);
        self.add_derived(t, crate::derive::hash(fields, span), h, nil, scope, span);
        if let Some(hs) = self.core_type_named("Hashable") {
            let iface = Ty::Named(hs);
            if !self.prog.types[t.0 as usize].includes.contains(&iface) {
                self.prog.types[t.0 as usize].includes.push(iface);
                self.include_spans.push((t, iface, span));
            }
        }
    }

    /// Adds a derived method to type `t` and queues its body for checking.
    pub(crate) fn add_derived(
        &mut self,
        t: TypeId,
        def: ast::Def,
        params: Vec<ParamDef>,
        ret: Ty,
        scope: Scope,
        span: Span,
    ) {
        let def = std::rc::Rc::new(def);
        let name = def.name.text.clone();
        let arity = params.len();
        let class = def.class_method;
        let existing = if class {
            self.prog.ty(t).class_methods.get(&name)
        } else {
            self.prog.ty(t).methods.get(&name)
        };
        if existing.is_some_and(|v| v.iter().any(|f| self.prog.func(*f).params.len() == arity)) {
            let tn = self.prog.ty(t).name.clone();
            self.err(
                Diagnostic::new(
                    &E0410,
                    format!("{tn} defines `{name}` itself and also derives it"),
                )
                .at(span)
                .help("remove the derive or the method"),
            );
            return;
        }
        // The source it stands for, for `rain query expand`.
        let ps: Vec<(ast::Mode, String, String)> = params
            .iter()
            .map(|p| (p.mode, p.name.clone(), self.prog.ty_name(p.ty)))
            .collect();
        let text = rain_syntax::print::def(&def, &ps, &self.prog.ty_name(ret));
        self.prog.derived.push((t, text));
        let file = self.prog.ty(t).span.file;
        let drop = self.prog.ty(t).drop;
        let id = self.new_func(
            FuncDef {
                name: name.clone(),
                owner: if class {
                    Owner::Class(t)
                } else {
                    Owner::Instance(t)
                },
                params,
                ret,
                type_params: Vec::new(),
                block: None,
                body: FuncBody::Missing,
                private: def.private,
                private_drop: false,
                drop,
                file,
                span,
            },
            true,
        );
        let table = if class {
            &mut self.prog.types[t.0 as usize].class_methods
        } else {
            &mut self.prog.types[t.0 as usize].methods
        };
        table.entry(name).or_default().push(id);
        self.fn_source[id.0 as usize] = Some(self.pending_fns.len());
        self.pending_fns.push(PendingFn {
            id,
            scope,
            span,
            name: def.name.span,
            derived: true,
        });
        self.derived_defs.insert(id, def.clone());
        self.pending_defs.push(Some(DefRef::Derived(def)));
    }

    /// `delegate m, to: @field`: a method `m` with the field's method's
    /// signature, whose body calls it on the field (SPEC §3).
    fn generate_delegates(&mut self) {
        for (t, methods, to, _scope) in std::mem::take(&mut self.pending_delegates) {
            let AK::Field(fname) = &to.kind else {
                self.err(
                    Diagnostic::new(&E0418, "`delegate` forwards to a field: `to: @name`")
                        .at(to.span),
                );
                continue;
            };
            let Some(fi) = self.prog.ty(t).fields.iter().position(|f| &f.name == fname) else {
                let tn = self.prog.ty(t).name.clone();
                self.err(
                    Diagnostic::new(&E0405, format!("{tn} has no field `@{fname}`")).at(to.span),
                );
                continue;
            };
            let fty = self.prog.ty(t).fields[fi].ty;
            let Some((tt, args)) = self.prog.head(fty) else {
                continue;
            };
            let map: BTreeMap<ParamId, Ty> = self
                .prog
                .ty(tt)
                .params
                .iter()
                .copied()
                .zip(args.iter().copied())
                .collect();
            for m in methods {
                let targets = self
                    .prog
                    .ty(tt)
                    .methods
                    .get(&m.text)
                    .cloned()
                    .unwrap_or_default();
                if targets.is_empty() {
                    let fname2 = self.prog.ty_name(fty);
                    self.err(
                        Diagnostic::new(
                            &E0405,
                            format!("{fname2} has no method `{}` to delegate to", m.text),
                        )
                        .at(m.span),
                    );
                    continue;
                }
                if self.prog.ty(t).methods.contains_key(&m.text) {
                    let tn = self.prog.ty(t).name.clone();
                    self.err(
                        Diagnostic::new(&E0410, format!("{tn} already has a method `{}`", m.text))
                            .at(m.span),
                    );
                    continue;
                }
                for g in targets {
                    let gd = self.prog.func(g).clone();
                    if gd.block.is_some() || !gd.type_params.is_empty() || gd.private {
                        self.err(
                            Diagnostic::new(&E0418, format!("`{}` can't be delegated: it takes a block, is generic or is private", m.text))
                                .at(m.span)
                                .help("write the forwarding method yourself"),
                        );
                        continue;
                    }
                    let params: Vec<ParamDef> = gd
                        .params
                        .iter()
                        .map(|p| ParamDef {
                            name: p.name.clone(),
                            ty: self.prog.subst(p.ty, &map),
                            mode: p.mode,
                            default: None,
                        })
                        .collect();
                    let ret = self.prog.subst(gd.ret, &map);
                    let locals: Vec<LocalDef> = params
                        .iter()
                        .map(|p| LocalDef {
                            name: p.name.clone(),
                            ty: p.ty,
                            span: m.span,
                            binding: false,
                            pattern: false,
                        })
                        .collect();
                    let me = self.self_type(t);
                    let field = Expr {
                        kind: ExprKind::Field {
                            recv: Box::new(Expr {
                                kind: ExprKind::SelfRef,
                                ty: me,
                                span: m.span,
                            }),
                            index: fi,
                        },
                        ty: fty,
                        span: m.span,
                    };
                    let call_args = (0..params.len())
                        .map(|i| {
                            Some(Expr {
                                kind: ExprKind::Local(LocalId(i as u32)),
                                ty: params[i].ty,
                                span: m.span,
                            })
                        })
                        .collect();
                    let body = Expr {
                        kind: ExprKind::Call {
                            func: g,
                            recv: Some(Box::new(field)),
                            args: call_args,
                            targs: args.clone(),
                            block: None,
                        },
                        ty: ret,
                        span: m.span,
                    };
                    let file = self.prog.ty(t).span.file;
                    let drop = self.prog.ty(t).drop;
                    let f = self.new_func(
                        FuncDef {
                            name: m.text.clone(),
                            owner: Owner::Instance(t),
                            params,
                            ret,
                            type_params: Vec::new(),
                            block: None,
                            body: FuncBody::Code(Body {
                                locals,
                                expr: body,
                                exit: m.span,
                                contracts: None,
                            }),
                            private: false,
                            private_drop: false,
                            drop,
                            file,
                            span: m.span,
                        },
                        true,
                    );
                    self.prog.types[t.0 as usize]
                        .methods
                        .entry(m.text.clone())
                        .or_default()
                        .push(f);
                }
            }
        }
    }

    /// Each class's parent: an abstract class of the same drop (SPEC §3).
    /// A subclass includes its ancestors (and what they include), so it
    /// gets their methods and is checked for their abstract ones.
    fn resolve_parents(&mut self) {
        for (t, ty, scope) in std::mem::take(&mut self.pending_parents) {
            let ast::TypeKind::Named { path, args } = &ty.kind else {
                self.err(Diagnostic::new(&E0603, "a class inherits from a class").at(ty.span));
                continue;
            };
            let Some(Item::Type(p)) = self.resolve_path(path, scope) else {
                continue;
            };
            let pd = self.prog.ty(p);
            let (pn, tn) = (pd.name.clone(), self.prog.ty(t).name.clone());
            if !pd.class || !pd.is_abstract || !args.is_empty() {
                let help = if pd.class && !pd.is_abstract {
                    format!(
                        "only abstract classes can be subclassed (SPEC §3): make it `abstract class {pn}`, or share behavior through a module"
                    )
                } else {
                    "a class can inherit only from a non-generic abstract class; structs share behavior through modules".to_string()
                };
                self.err(
                    Diagnostic::new(&E0603, format!("{tn} can't inherit from {pn}"))
                        .at(ty.span)
                        .help(help),
                );
                continue;
            }
            if pd.drop != self.prog.ty(t).drop {
                self.err(
                    Diagnostic::new(&E0603, format!("{tn} can't inherit from {pn}: it's in another drop"))
                        .at(ty.span)
                        .help("a class's subclasses are declared in its own drop; another drop extends it through an interface (a module) instead (SPEC §3)"),
                );
                continue;
            }
            // No cycles.
            let mut a = Some(p);
            let mut cycle = false;
            while let Some(x) = a {
                if x == t {
                    cycle = true;
                    break;
                }
                a = self.prog.ty(x).parent;
            }
            if cycle {
                self.err(
                    Diagnostic::new(&E0603, format!("{tn} would inherit from itself")).at(ty.span),
                );
                continue;
            }
            self.prog.types[t.0 as usize].parent = Some(p);
            self.include_spans.push((t, Ty::Named(p), ty.span));
            self.parent_spans.push((t, ty.span));
        }
        // Ancestors and their includes, nearest first.
        for t in 0..self.prog.types.len() {
            let mut a = self.prog.types[t].parent;
            while let Some(x) = a {
                let mut add = vec![Ty::Named(x)];
                add.extend(self.prog.ty(x).includes.clone());
                for i in add {
                    if !self.prog.types[t].includes.contains(&i) {
                        self.prog.types[t].includes.push(i);
                    }
                }
                a = self.prog.ty(x).parent;
            }
        }
    }

    /// A subclass's fields: its ancestors' first, in order, then its own,
    /// so a field is at the same position in every subclass.
    fn inherit_fields(&mut self) {
        let n = self.prog.types.len();
        let mut done = vec![false; n];
        for t in 0..n {
            self.inherit_fields_of(TypeId(t as u32), &mut done);
        }
    }

    fn inherit_fields_of(&mut self, t: TypeId, done: &mut Vec<bool>) {
        if done[t.0 as usize] {
            return;
        }
        done[t.0 as usize] = true;
        let Some(p) = self.prog.ty(t).parent else {
            return;
        };
        self.inherit_fields_of(p, done);
        let inherited = self.prog.ty(p).fields.clone();
        let shift = inherited.len();
        let own = std::mem::take(&mut self.prog.types[t.0 as usize].fields);
        for f in &own {
            if inherited.iter().any(|x| x.name == f.name) {
                let pn = self.prog.ty(p).name.clone();
                self.err(
                    Diagnostic::new(
                        &E0410,
                        format!("field `@{}` is already declared in {pn}", f.name),
                    )
                    .at(f.span)
                    .help("a subclass has its parent's fields; use another name"),
                );
            }
        }
        let mut all = inherited;
        all.extend(own);
        self.prog.types[t.0 as usize].fields = all;
        // Defaults: the own fields moved; the parent's apply here too.
        let mut extra = Vec::new();
        for e in &mut self.pending_field_defaults {
            if e.0 == t {
                e.1 += shift;
            }
        }
        for e in &self.pending_field_defaults {
            if e.0 == p {
                extra.push((t, e.1, e.2, e.3));
            }
        }
        self.pending_field_defaults.extend(extra);
    }

    /// `override def` exactly where a subclass method replaces a parent
    /// method that has a body, with the same signature (E0605).
    fn check_overrides(&mut self) {
        for i in 0..self.pending_fns.len() {
            let (id, def) = (self.pending_fns[i].id, self.pending_def(i));
            let f = self.prog.func(id).clone();
            if f.name == INVARIANT {
                continue;
            }
            let Owner::Instance(t) = f.owner else {
                if def.is_override {
                    self.err(
                        Diagnostic::new(
                            &E0605,
                            "only instance methods of a subclass can `override`",
                        )
                        .at(def.name.span),
                    );
                }
                continue;
            };
            // The nearest ancestor method of the same name and arity.
            let mut found = None;
            let mut a = self.prog.ty(t).parent;
            while let Some(x) = a {
                if let Some(g) = self.prog.ty(x).methods.get(&f.name).and_then(|v| {
                    v.iter()
                        .copied()
                        .find(|g| self.prog.func(*g).params.len() == f.params.len())
                }) {
                    found = Some((x, g));
                    break;
                }
                a = self.prog.ty(x).parent;
            }
            let tn = self.prog.ty(t).name.clone();
            match found {
                None if def.is_override => {
                    let what = match self.prog.ty(t).parent {
                        Some(p) => format!(
                            "{} has no method `{}` to replace",
                            self.prog.ty(p).name,
                            f.name
                        ),
                        None => format!("{tn} has no parent class"),
                    };
                    self.err(
                        Diagnostic::new(&E0605, format!("`override def {}`, but {what}", f.name))
                            .at(def.name.span)
                            .help("remove `override`"),
                    );
                }
                None => {}
                Some((x, g)) => {
                    self.prog.contract_parents.entry(id).or_default().push(g);
                    let xn = self.prog.ty(x).name.clone();
                    let gf = self.prog.func(g).clone();
                    // A drop-private method can't replace a public one:
                    // calls through the parent would reach it from any drop
                    // (an abstract one is reported with the class's other
                    // abstract methods).
                    if f.private_drop && !gf.private && !matches!(gf.body, FuncBody::Abstract) {
                        self.err(
                            Diagnostic::new(&E0605, format!("`{}` in {tn} is `private(drop)`, but it replaces {xn}'s public `{}`", f.name, f.name))
                                .at(def.name.span)
                                .note(format!("calls through {xn} would reach it from outside its drop"))
                                .help("make it public, or rename it if it isn't meant to replace the parent's"),
                        );
                    }
                    match gf.body {
                        FuncBody::Abstract if def.is_override => self.err(
                            Diagnostic::new(&E0605, format!("`{}` is abstract in {xn}, so this implements it rather than overriding", f.name))
                                .at(def.name.span)
                                .help("remove `override`: implementing an abstract method needs no marker (SPEC §3)"),
                        ),
                        FuncBody::Abstract => {}
                        FuncBody::Getter(_) | FuncBody::Setter(_) => self.err(
                            Diagnostic::new(&E0605, format!("`{}` is an accessor of {xn}'s field, which a subclass can't replace", f.name))
                                .at(def.name.span),
                        ),
                        _ if !def.is_override => {
                            let mut d = Diagnostic::new(&E0605, format!("`{}` replaces {xn}'s method, so it's written `override def`", f.name))
                                .at(def.name.span)
                                .help("mark it `override def`, or rename it if it isn't meant to replace the parent's");
                            d = d.fix("mark it `override`", Span::at(def.name.span.file, self.def_keyword_start(&def)), "override ", Applicability::Auto);
                            self.err(d);
                        }
                        _ => {}
                    }
                    // The same signature, with the parent's `Self` as this
                    // class.
                    if let Some(s) = self.prog.ty(x).self_param {
                        let me = self.self_type(t);
                        let map: BTreeMap<ParamId, Ty> = [(s, me)].into_iter().collect();
                        let want: Vec<(Ty, ast::Mode)> = gf
                            .params
                            .iter()
                            .map(|p| (self.prog.subst(p.ty, &map), p.mode))
                            .collect();
                        let want_ret = self.prog.subst(gf.ret, &map);
                        let got: Vec<(Ty, ast::Mode)> =
                            f.params.iter().map(|p| (p.ty, p.mode)).collect();
                        if (got != want
                            || (f.ret != want_ret && want_ret != Ty::Error && f.ret != Ty::Error))
                            && !matches!(gf.body, FuncBody::Getter(_) | FuncBody::Setter(_))
                        {
                            let show = |c: &Checker, ps: &[(Ty, ast::Mode)], r: Ty| {
                                format!(
                                    "{}({}) : {}",
                                    f.name,
                                    ps.iter()
                                        .map(|(t, _)| c.prog.ty_name(*t))
                                        .collect::<Vec<_>>()
                                        .join(", "),
                                    c.prog.ty_name(r)
                                )
                            };
                            let (w, h) = (show(self, &want, want_ret), show(self, &got, f.ret));
                            self.err(
                                Diagnostic::new(&E0605, format!("`{}` in {tn} doesn't match {xn}'s: it's `{h}`, but {xn} has `{w}`", f.name))
                                    .at(def.name.span),
                            );
                        }
                    }
                }
            }
        }
    }

    /// Where a `def`'s line starts its keyword (for the `override` fix).
    fn def_keyword_start(&self, def: &ast::Def) -> usize {
        // `def name`: the name follows `def ` (and `self.` for class methods).
        def.name.span.start as usize - "def ".len()
    }

    /// A method named `name?` must return `Bool` (E0601).
    pub fn check_predicate(&mut self, name: &ast::Name, ret: Ty) {
        let is_predicate = name.text.ends_with('?')
            && name
                .text
                .starts_with(|c: char| c.is_ascii_lowercase() || c == '_');
        if is_predicate && ret != Ty::Error && ret != self.prog.prim(Prim::Bool) {
            let rn = self.prog.ty_name(ret);
            self.err(
                Diagnostic::new(
                    &E0601,
                    format!(
                        "`{}` ends in `?`, so it must return Bool, not {rn}",
                        name.text
                    ),
                )
                .at(name.span)
                .help(format!(
                    "return Bool, or rename it to `{}` if it returns a value",
                    name.text.trim_end_matches('?')
                )),
            );
        }
    }

    /// Whether module `t` is an interface: it has an abstract method.
    pub fn is_interface(&self, t: TypeId) -> bool {
        self.prog
            .ty(t)
            .methods
            .values()
            .flatten()
            .any(|f| matches!(self.prog.func(*f).body, FuncBody::Abstract))
    }

    /// An interface used as a value type must have abstract methods that
    /// a call through any value of it can make: none mentioning `Self` or
    /// the interface's type parameters, taking a block or generic (E0509).
    fn check_dyn(&mut self) {
        let mut reported = Vec::new();
        for (t, span) in std::mem::take(&mut self.pending_dyn) {
            if reported.contains(&t) {
                continue;
            }
            let td = self.prog.ty(t);
            let mut own: Vec<Ty> = td.params.iter().map(|p| Ty::Param(*p)).collect();
            own.extend(td.self_param.map(Ty::Param));
            let mut methods: Vec<FuncId> = td.methods.values().flatten().copied().collect();
            methods.sort();
            for f in methods {
                let def = self.prog.func(f);
                if !matches!(def.body, FuncBody::Abstract) {
                    continue;
                }
                let mentions = def
                    .params
                    .iter()
                    .map(|p| p.ty)
                    .chain([def.ret])
                    .any(|ty| own.iter().any(|o| self.prog.mentions(ty, *o)));
                let why = if mentions {
                    "mentions `Self` or the interface's type parameters"
                } else if def.block.is_some() || self.infer_block.contains(&f) {
                    "takes a block"
                } else if !def.type_params.is_empty() {
                    "is generic"
                } else {
                    continue;
                };
                let (iname, mname, mspan) = (td.name.clone(), def.name.clone(), def.span);
                self.err(
                    Diagnostic::new(&E0509, format!("{iname} can't be a value type: its method `{mname}` {why}"))
                        .at(span)
                        .secondary(mspan, format!("`{mname}` is declared here"))
                        .help(format!("use a generic instead: `forall T : {iname}`, which a call fixes to one type")),
                );
                reported.push(t);
                break;
            }
        }
    }

    /// Each included interface's abstract methods must be defined by the
    /// type, with the interface's `Self` and parameters substituted
    /// (E0507).
    fn check_includes(&mut self) {
        for (t, iface, span) in std::mem::take(&mut self.include_spans) {
            let Some((m, margs)) = self.prog.head(iface) else {
                continue;
            };
            let mut map: BTreeMap<ParamId, Ty> =
                self.prog.ty(m).params.iter().copied().zip(margs).collect();
            let me = self.self_type(t);
            if let Some(s) = self.prog.ty(m).self_param {
                map.insert(s, me);
            }
            // A subclass of an abstract class needn't define what it
            // inherits if it's abstract itself.
            let inherits = self.prog.ty(m).class;
            if inherits && self.prog.ty(t).is_abstract {
                continue;
            }
            let tn = self.prog.ty(t).name.clone();
            let inn = self.prog.ty_name(iface);
            let methods: Vec<(String, Vec<FuncId>)> = self
                .prog
                .ty(m)
                .methods
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (name, fids) in methods {
                for fid in fids {
                    self.check_getter_impl(t, &name, fid, &inn, span);
                    if !matches!(self.prog.func(fid).body, FuncBody::Abstract) {
                        continue;
                    }
                    let want_params: Vec<(Ty, ast::Mode)> = self
                        .prog
                        .func(fid)
                        .params
                        .clone()
                        .into_iter()
                        .map(|p| (self.prog.subst(p.ty, &map), p.mode))
                        .collect();
                    let r = self.prog.func(fid).ret;
                    let want_ret = self.prog.subst(r, &map);
                    let own = self.prog.ty(t).methods.get(&name).and_then(|v| {
                        v.iter()
                            .copied()
                            .find(|f| self.prog.func(*f).params.len() == want_params.len())
                    });
                    let sig = |c: &Checker, ps: &[(Ty, ast::Mode)], r: Ty| {
                        format!(
                            "{name}({}) : {}",
                            ps.iter()
                                .map(|(t, _)| c.prog.ty_name(*t))
                                .collect::<Vec<_>>()
                                .join(", "),
                            c.prog.ty_name(r)
                        )
                    };
                    match own {
                        None => {
                            let want = sig(self, &want_params, want_ret);
                            self.err(
                                Diagnostic::new(
                                    &E0507,
                                    format!(
                                        "{tn} {} {inn} but doesn't define `{name}`",
                                        if inherits {
                                            "inherits from"
                                        } else {
                                            "includes"
                                        }
                                    ),
                                )
                                .at(span)
                                .help(format!("define `def {want}` in {tn}")),
                            );
                        }
                        Some(f) => {
                            let parents = self.prog.contract_parents.entry(f).or_default();
                            if !parents.contains(&fid) {
                                parents.push(fid);
                            }
                            let fd = self.prog.func(f).clone();
                            // A drop-private method can't stand in for a
                            // public one: calls through the interface would
                            // reach it from any drop (SPEC §3).
                            if fd.private_drop && !self.prog.func(fid).private {
                                let dn = self.input.drops[fd.drop].name.clone();
                                self.err(
                                    Diagnostic::new(&E0507, format!("`{name}` in {tn} is `private(drop)`, but {inn}'s `{name}` is public"))
                                        .at(fd.span)
                                        .secondary(span, format!("{inn} {} here", if inherits { "inherited" } else { "included" }))
                                        .note(format!("calls through {inn} would reach it from outside the `{dn}` drop"))
                                        .help(format!("make `{name}` public, or don't include {inn}")),
                                );
                            }
                            let got: Vec<(Ty, ast::Mode)> =
                                fd.params.iter().map(|p| (p.ty, p.mode)).collect();
                            if got != want_params || (fd.ret != want_ret && want_ret != Ty::Error) {
                                let (want, have) =
                                    (sig(self, &want_params, want_ret), sig(self, &got, fd.ret));
                                self.err(
                                    Diagnostic::new(&E0507, format!("`{name}` in {tn} doesn't match {inn}: it's `{have}`, but {inn} needs `{want}`"))
                                        .at(fd.span)
                                        .secondary(span, format!("{inn} included here")),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// A type's own method runs in place of a default (a method with a
    /// body) of the same name and count of arguments in an interface it
    /// includes, wherever the call comes from (SPEC §5): so it must have
    /// the default's signature, as an abstract method's implementation
    /// must (E0507).
    fn check_replaced_defaults(&mut self) {
        for t in 0..self.prog.types.len() {
            let tid = TypeId(t as u32);
            if self.prog.types[t].kind == TypeKind::Module {
                continue;
            }
            for iface in self.prog.types[t].includes.clone() {
                let Some((m, margs)) = self.prog.head(iface) else {
                    continue;
                };
                if self.prog.ty(m).kind != TypeKind::Module {
                    continue;
                }
                for (own, default) in self.replaced_defaults(tid, m) {
                    self.check_replaced_default(tid, iface, &margs, own, default);
                }
            }
        }
    }

    /// Each method of type `t` that takes the place of a default of
    /// interface `m`, with that default.
    fn replaced_defaults(&self, t: TypeId, m: TypeId) -> Vec<(FuncId, FuncId)> {
        let yields = |f: FuncId| self.prog.func(f).block.is_some() || self.infer_block.contains(&f);
        let (td, md) = (self.prog.ty(t), self.prog.ty(m));
        let mut out = Vec::new();
        for (name, own) in &td.methods {
            for &d in md.methods.get(name).into_iter().flatten() {
                if matches!(self.prog.func(d).body, FuncBody::Abstract) {
                    continue;
                }
                let arity = self.prog.func(d).params.len();
                if let Some(&f) = own
                    .iter()
                    .find(|f| self.prog.func(**f).params.len() == arity && yields(**f) == yields(d))
                {
                    out.push((f, d));
                }
            }
        }
        out
    }

    fn check_replaced_default(
        &mut self,
        t: TypeId,
        iface: Ty,
        margs: &[Ty],
        own: FuncId,
        default: FuncId,
    ) {
        let parents = self.prog.contract_parents.entry(own).or_default();
        if !parents.contains(&default) {
            parents.push(default);
        }
        let (fd, dd) = (self.prog.func(own).clone(), self.prog.func(default).clone());
        let Owner::Instance(m) = dd.owner else {
            return;
        };
        let me = self.self_type(t);
        let mut map: BTreeMap<ParamId, Ty> = self
            .prog
            .ty(m)
            .params
            .iter()
            .copied()
            .zip(margs.iter().copied())
            .collect();
        if let Some(s) = self.prog.ty(m).self_param {
            map.insert(s, me);
        }
        // Each `forall` parameter is the one in the same place.
        let generics = fd.type_params.len() == dd.type_params.len();
        for (d, f) in dd.type_params.iter().zip(&fd.type_params) {
            map.insert(*d, Ty::Param(*f));
        }
        let want: Vec<(Ty, ast::Mode)> = dd
            .params
            .iter()
            .map(|p| (self.prog.subst(p.ty, &map), p.mode))
            .collect();
        let want_ret = self.prog.subst(dd.ret, &map);
        let got: Vec<(Ty, ast::Mode)> = fd.params.iter().map(|p| (p.ty, p.mode)).collect();
        if want.iter().chain(&got).any(|(ty, _)| *ty == Ty::Error) {
            return; // reported where it's written
        }
        // The own method may ask its callers for no more than the default
        // does.
        let bounds = generics
            && dd.type_params.iter().zip(&fd.type_params).all(|(d, f)| {
                let have: Vec<Ty> = self.prog.params[d.0 as usize]
                    .constraints
                    .clone()
                    .into_iter()
                    .map(|c| self.prog.subst(c, &map))
                    .collect();
                self.prog.params[f.0 as usize]
                    .constraints
                    .iter()
                    .all(|c| have.contains(c))
            });
        let block = match (&fd.block, &dd.block) {
            (Some(a), Some(b)) => {
                let ps: Vec<Ty> = b.params.iter().map(|p| self.prog.subst(*p, &map)).collect();
                a.params == ps && a.muts == b.muts && a.ret == self.prog.subst(b.ret, &map)
            }
            _ => true,
        };
        if bounds
            && block
            && got == want
            && fd.ret == want_ret
            && self.prog.takes_self(own) == self.prog.takes_self(default)
        {
            return;
        }
        let show = |c: &Checker, ps: &[(Ty, ast::Mode)], r: Ty| {
            let ps: Vec<String> = ps.iter().map(|(t, _)| c.prog.ty_name(*t)).collect();
            format!("{}({}) : {}", fd.name, ps.join(", "), c.prog.ty_name(r))
        };
        let (w, h) = (show(self, &want, want_ret), show(self, &got, fd.ret));
        let (tn, inn) = (self.prog.ty(t).name.clone(), self.prog.ty_name(iface));
        let what = if w == h {
            format!(
                "`{}` in {tn} doesn't match the one it replaces in {inn}: they pass a parameter, `self`, a block or a `forall` type differently",
                fd.name
            )
        } else {
            format!(
                "`{}` in {tn} doesn't match the one it replaces in {inn}: it's `{h}`, but {inn} has `{w}`",
                fd.name
            )
        };
        self.err(
            Diagnostic::new(&E0507, what)
                .at(fd.span)
                .secondary(dd.span, format!("{inn}'s `{}` is here", fd.name))
                .note(format!("a call through {inn} runs {tn}'s own `{}`", fd.name))
                .help("give it the same signature, or rename it if it isn't meant to replace the interface's"),
        );
    }

    /// A getter that stands in for interface method `fid`: a call through
    /// the interface returns a value the caller owns, so the getter's field
    /// is copied, or cloned for a `String`. Other types need a general
    /// `Clone` interface, which isn't there yet.
    fn check_getter_impl(&mut self, t: TypeId, name: &str, fid: FuncId, inn: &str, span: Span) {
        let arity = self.prog.func(fid).params.len();
        let Some(g) = self.prog.ty(t).methods.get(name).and_then(|v| {
            v.iter()
                .copied()
                .find(|f| self.prog.func(*f).params.len() == arity)
        }) else {
            return;
        };
        if !matches!(self.prog.func(g).body, FuncBody::Getter(_)) {
            return;
        }
        let ty = self.prog.func(g).ret;
        let copyable = match ty {
            Ty::Named(id) => self.prog.ty(id).is_copy || ty == self.prog.prim(Prim::String),
            Ty::Error => true,
            _ => false,
        };
        if !copyable {
            let (tn, fty) = (self.prog.ty(t).name.clone(), self.prog.ty_name(ty));
            let gspan = self.prog.func(g).span;
            self.err(
                Diagnostic::new(&E0507, format!("the getter `{name}` in {tn} can't stand in for {inn}'s method: a call through {inn} returns its own {fty}, and {fty} can't be copied yet"))
                    .at(gspan)
                    .secondary(span, format!("{inn} included here"))
                    .help(format!("define the method and build the value it returns: `def {name} : {fty}`; a getter can stand in only for copy types and `String` until there's a general `Clone` interface")),
            );
        }
    }

    /// Generated `new` and accessors.
    fn generate_members(&mut self) {
        for t in 0..self.prog.types.len() {
            let tid = TypeId(t as u32);
            if self.prog.types[t].kind != TypeKind::Struct {
                continue;
            }
            let ty = self.self_type(tid);
            let drop = self.prog.types[t].drop;
            let span = self.prog.types[t].span;
            let file = span.file;
            if let Some(user) = self.prog.types[t]
                .class_methods
                .get("new")
                .and_then(|v| v.first())
                .copied()
            {
                let s = self.prog.func(user).span;
                self.err(
                    Diagnostic::new(&E0410, "`new` is generated from the fields")
                        .at(s)
                        .help("give a custom constructor its own name, like `def self.from_parts(...)`, and call `new` inside it"),
                );
            }
            let params = self.prog.types[t]
                .fields
                .iter()
                .map(|f| ParamDef {
                    name: f.name.clone(),
                    ty: f.ty,
                    mode: ast::Mode::Own,
                    default: None,
                })
                .collect();
            // An abstract class is only ever one of its subclasses.
            let is_abstract = self.prog.types[t].is_abstract;
            let new = self.new_func(
                FuncDef {
                    name: "new".into(),
                    owner: Owner::Class(tid),
                    type_params: Vec::new(),
                    block: None,
                    params,
                    ret: ty,
                    body: FuncBody::Constructor(tid),
                    private: self.prog.types[t].private_new,
                    private_drop: self.prog.types[t].new_drop,
                    drop,
                    file,
                    span,
                },
                true,
            );
            if !is_abstract {
                self.prog.types[t]
                    .class_methods
                    .insert("new".into(), vec![new]);
            }
            for i in 0..self.prog.types[t].fields.len() {
                let f = self.prog.types[t].fields[i].clone();
                let Some(kind) = f.accessor else { continue };
                if matches!(
                    kind,
                    ast::AccessorKind::Getter | ast::AccessorKind::Property
                ) {
                    self.accessor(
                        tid,
                        &f.name,
                        vec![],
                        f.ty,
                        FuncBody::Getter(i),
                        f.span,
                        drop,
                        f.accessor_drop,
                    );
                }
                if matches!(
                    kind,
                    ast::AccessorKind::Setter | ast::AccessorKind::Property
                ) {
                    let p = ParamDef {
                        name: "value".into(),
                        ty: f.ty,
                        mode: ast::Mode::Own,
                        default: None,
                    };
                    let nil = self.prog.prim(Prim::Nil);
                    self.accessor(
                        tid,
                        &format!("{}=", f.name),
                        vec![p],
                        nil,
                        FuncBody::Setter(i),
                        f.span,
                        drop,
                        f.accessor_drop,
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn accessor(
        &mut self,
        t: TypeId,
        name: &str,
        params: Vec<ParamDef>,
        ret: Ty,
        body: FuncBody,
        span: Span,
        drop: usize,
        private_drop: bool,
    ) {
        let arity = params.len();
        if let Some(existing) = self.prog.types[t.0 as usize].methods.get(name)
            && existing
                .iter()
                .any(|f| self.prog.func(*f).params.len() == arity)
        {
            let s = existing
                .iter()
                .map(|f| self.prog.func(*f).span)
                .next()
                .expect("non-empty");
            self.err(
                Diagnostic::new(
                    &E0410,
                    format!("`{name}` is already generated by the field's accessor"),
                )
                .at(s)
                .secondary(span, "accessor declared here"),
            );
            return;
        }
        let id = self.new_func(
            FuncDef {
                name: name.to_string(),
                owner: Owner::Instance(t),
                type_params: Vec::new(),
                block: None,
                params,
                ret,
                body,
                private: private_drop,
                private_drop,
                drop,
                file: span.file,
                span,
            },
            true,
        );
        self.prog.types[t.0 as usize]
            .methods
            .entry(name.to_string())
            .or_default()
            .push(id);
    }

    fn check_overloads(&mut self) {
        let mut groups: Vec<Vec<FuncId>> = Vec::new();
        for t in &self.prog.types {
            groups.extend(t.methods.values().cloned());
            groups.extend(t.class_methods.values().cloned());
        }
        for fs in &self.prog.free_funcs {
            groups.extend(fs.values().cloned());
        }
        for g in groups {
            for (i, &a) in g.iter().enumerate() {
                for &b in &g[..i] {
                    let (fa, fb) = (self.prog.func(a), self.prog.func(b));
                    // One taking a block and one not may share a count: a
                    // call picks by whether it passes a block (`sort` and
                    // `sort { |a, b| ... }`).
                    let yields =
                        |f: FuncId, d: &FuncDef| d.block.is_some() || self.infer_block.contains(&f);
                    if yields(a, fa) != yields(b, fb) {
                        continue;
                    }
                    let overlap = fa.min_args() <= fb.max_args() && fb.min_args() <= fa.max_args();
                    if overlap {
                        let same = fa.params.len() == fb.params.len()
                            && fa.params.iter().zip(&fb.params).all(|(x, y)| x.ty == y.ty);
                        let (code, msg) = if same {
                            (
                                &E0410,
                                format!("`{}` is defined twice with the same parameters", fa.name),
                            )
                        } else {
                            (
                                &E0407,
                                format!("`{}` is overloaded by parameter types", fa.name),
                            )
                        };
                        let d = Diagnostic::new(code, msg)
                            .at(fa.span)
                            .secondary(fb.span, "other definition")
                            .help("methods may share a name only if they take different numbers of arguments, or one takes a block and the other doesn't; rename one");
                        self.err(d);
                        break;
                    }
                }
            }
        }
    }

    fn compute_copy(&mut self) {
        let n = self.prog.types.len();
        for t in &mut self.prog.types {
            t.is_copy = matches!(t.kind, TypeKind::Primitive(p)
                    if !matches!(p, Prim::String | Prim::Array | Prim::Shared | Prim::Weak | Prim::Atomic | Prim::Arena | Prim::Fiber | Prim::Scope | Prim::Scheduler | Prim::Net | Prim::Os | Prim::Lock | Prim::Void | Prim::StaticArray));
        }
        // Structs: copy if every field is copy and it has no `finalize`
        // (copying would finalize the same value twice; SPEC §1.2). A field
        // with `finalize` is therefore never copy either. Iterate to a fixed
        // point; starting from "copy" for structs would accept cycles, so
        // start false.
        loop {
            let mut changed = false;
            for i in 0..n {
                if self.prog.types[i].kind == TypeKind::Enum && !self.prog.types[i].is_copy {
                    let all = self.prog.types[i]
                        .variants
                        .iter()
                        .all(|v| self.prog.ty(*v).is_copy);
                    if all {
                        self.prog.types[i].is_copy = true;
                        changed = true;
                    }
                    continue;
                }
                // A class value owns its heap object: always moved (SPEC §3).
                if self.prog.types[i].kind != TypeKind::Struct
                    || self.prog.types[i].class
                    || self.prog.types[i].is_copy
                    || self.prog.types[i].methods.contains_key("finalize")
                {
                    continue;
                }
                let all = self.prog.types[i].fields.iter().all(|f| match f.ty {
                    Ty::Named(id) => self.prog.ty(id).is_copy,
                    _ => false,
                });
                if all {
                    self.prog.types[i].is_copy = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
    }

    /// Reports a private function used from outside.
    pub fn private_err(&mut self, name: &str, span: Span, what: &str) {
        self.err(
            Diagnostic::new(&E0412, format!("`{name}` is private"))
                .at(span)
                .label(what.to_string()),
        );
    }
}

/// The require path from file `from` to file `to`, both drop-relative
/// display paths: `src/main.rn` → `src/models/user.rn` gives `./models/user`.
/// Whether a written constraint is `Int64`, which makes its parameter an
/// integer one (SPEC §5).
fn is_int64(t: &ast::Type) -> bool {
    matches!(&t.kind, ast::TypeKind::Named { path, args }
        if args.is_empty() && !path.global && path.names.len() == 1 && path.names[0].text == "Int64")
}

pub fn relative_require(from: &str, to: &str) -> String {
    let from_dir: Vec<&str> = from.split('/').collect::<Vec<_>>();
    let from_dir = &from_dir[..from_dir.len().saturating_sub(1)];
    let to_parts: Vec<&str> = to.trim_end_matches(".rn").split('/').collect();
    let common = from_dir
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let ups = from_dir.len() - common;
    let mut out = if ups == 0 {
        "./".to_string()
    } else {
        "../".repeat(ups)
    };
    out.push_str(&to_parts[common..].join("/"));
    out
}

/// The definition whose name starts at `start`, among `items` and inside
/// them (methods of types and modules).
fn find_def(items: &[ast::Expr], start: u32) -> Option<&ast::Def> {
    for e in items {
        if let Some(d) = find_def_in(e, start) {
            return Some(d);
        }
    }
    None
}

fn find_def_in(e: &ast::Expr, start: u32) -> Option<&ast::Def> {
    if let AK::Def(d) = &e.kind {
        if d.name.span.start == start {
            return Some(d);
        }
        // Nothing is defined inside a method's body.
        return None;
    }
    if !(e.span.start <= start && start < e.span.end) {
        return None;
    }
    e.children().into_iter().find_map(|c| find_def_in(c, start))
}

#[cfg(test)]
mod tests {
    use super::relative_require;

    #[test]
    fn relative_paths() {
        assert_eq!(
            relative_require("src/main.rn", "src/models/user.rn"),
            "./models/user"
        );
        assert_eq!(
            relative_require("src/models/user.rn", "src/format.rn"),
            "../format"
        );
        assert_eq!(relative_require("main.rn", "util.rn"), "./util");
    }
}

/// What a field's annotations and default say, for the `Json` and `Yaml`
/// derives.
#[derive(Clone, Debug, Default)]
pub struct FieldOpts {
    /// The key it's written under (`key:`), if not its name.
    pub key: Option<String>,
    /// Left out of the text (`ignore: true`).
    pub ignore: bool,
    /// Its default value, as source.
    pub default: Option<String>,
}

/// A C library's name in `@[Link("name")]`: what `-lname` and `libname`
/// take, with no `/` (a path) and not starting with `-` (an option).
fn valid_link_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        // `-lto_library PATH` makes Apple's linker load PATH as its LTO
        // plugin, running its code at build time (Go's CVE-2024-24787), and
        // `-lazy_library`/`-lazy_framework`/`-lazy-l` take the next word too:
        // options spelled like a library, refused as Go refuses them.
        && !name.starts_with("to_library")
        && !name.starts_with("azy")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '.'))
        && name != "."
        && name != ".."
}

/// A word of `ldflags`: `-L` with an absolute folder (one without `..`),
/// or `-l` with a library name. Nothing else reaches the linker.
fn valid_link_flag(word: &str) -> bool {
    if let Some(dir) = word.strip_prefix("-L") {
        return dir.starts_with('/')
            && !dir.split('/').any(|part| part == "..")
            && !dir.contains(|c: char| c.is_control());
    }
    word.strip_prefix("-l").is_some_and(valid_link_name)
}
