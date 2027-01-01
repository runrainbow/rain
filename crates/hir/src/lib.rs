//! Name resolution and type checking (M2).
//!
//! [`check`] takes the parsed files of every loaded drop (the core library,
//! the drop being checked and its dependencies) and produces a [`Program`]:
//! type, function and constant tables with typed bodies, plus diagnostics.
//!
//! Order: collect declarations into namespaces, resolve signatures (field
//! and parameter types, return types), generate `new` and accessors, check
//! overloads, then check each body on its own against those signatures.
//! Bodies only depend on signatures, so each can later become an
//! incremental query (M10).
//!
//! Errors don't cascade: an expression whose type can't be determined gets
//! [`Ty::Error`], which every check accepts silently.

mod body;
mod codec;
mod collect;
mod derive;
mod derive_enum;
mod derive_json;
pub mod dump;
pub mod interface_file;
mod names;
pub mod program;
mod property;
mod public;
mod session;
mod sizes;
mod strip;
mod template;

pub use codec::{NameIndex, Refs, decode_body, encode_body, refs_of};
pub use names::{Declared, DeclaredKind, NameUse, Names};
pub use program::*;
pub use public::{ViewFile, left_out, public_view};
pub use session::{FileEdit, Recheck, Region, Session};
pub use strip::{strip_file, strippable};

use rain_diagnostics::{Diagnostic, FileId, SourceMap};
use rain_syntax::ast;

/// Everything the checker needs.
pub struct Input<'a> {
    /// Source text, for `__LINE__` and file names.
    pub map: &'a SourceMap,
    /// Loaded drops. Exactly one should be the core library.
    pub drops: Vec<InputDrop<'a>>,
    /// The drop whose entry file's statements form the program's `main`.
    pub main_drop: Option<usize>,
    /// Every file an `embed` or `embed_text` call put into the program.
    pub embeds: Vec<Embedded>,
}

/// A file put into the program by `embed` or `embed_text` (SPEC §11).
#[derive(Clone, Debug)]
pub struct Embedded {
    /// Its id: the drop's name and its path in the drop (`app/public/a.css`).
    pub id: String,
    /// Where it is on disk (dev mode reads it from there).
    pub path: std::path::PathBuf,
    /// Its contents when the program was built (release builds hold these).
    pub bytes: std::sync::Arc<[u8]>,
}

/// One drop.
pub struct InputDrop<'a> {
    /// Name.
    pub name: String,
    /// Namespace other drops use.
    pub namespace: String,
    /// The core library: its names are visible everywhere without a require.
    pub core: bool,
    /// Files, entry file first.
    pub files: Vec<InputFile<'a>>,
    /// For a drop loaded from its interface file (docs/interfaces.md): its
    /// files' trees left out the bodies [`strippable`] allows, and these
    /// are their checked bodies, loaded instead of checked.
    pub stripped: Option<&'a dyn StrippedBodies>,
    /// `contracts: release: dev-only` in its `rain.yml`: its contract
    /// clauses are checked only in dev builds (SPEC §3, "Contracts").
    pub contracts_dev_only: bool,
}

/// The checked bodies of a drop loaded from its interface file, by key
/// ([`Program::func_key`]), as [`NameIndex::encode`] saved them.
pub trait StrippedBodies {
    /// The saved body of the function with this key.
    fn body(&self, key: &str) -> Option<&[u8]>;
}

/// One parsed file.
pub struct InputFile<'a> {
    /// Its id.
    pub id: FileId,
    /// The tree.
    pub ast: &'a ast::File,
    /// Files of the same drop it requires directly (indices into `files`).
    pub requires: Vec<usize>,
    /// Drops it requires directly (indices into `Input::drops`).
    pub drop_requires: Vec<usize>,
    /// The templates it reads (`template("views/page.ecr")`): the path as
    /// written, and the file loaded for it.
    pub templates: Vec<(String, FileId)>,
    /// Its `embed`/`embed_text` calls (SPEC §11): the pattern as written,
    /// whether it's `embed_text`, and each file matched as its key and its
    /// id in the program, sorted by key.
    pub embeds: Vec<EmbedCall>,
}

/// An `embed`/`embed_text` call: its pattern, whether it's `embed_text`,
/// and each file matched as (key, id), sorted by key.
pub type EmbedCall = (String, bool, Vec<(String, String)>);

/// Checks everything and returns the program and its diagnostics, sorted
/// by file and position.
pub fn check(input: &Input) -> (Program, Vec<Diagnostic>) {
    let (program, diags, _) = check_timed(input, None);
    (program, diags)
}

/// Like [`check`], also recording which declaration every type name in the
/// source means (`rain edit`'s and `rain rename`'s type renames).
pub fn check_with_names(input: &Input) -> (Program, Vec<Diagnostic>, Names) {
    let mut ck = collect::Checker::new(input);
    ck.recorder = Some(Default::default());
    ck.collect();
    ck.resolve_signatures();
    ck.record_def_spans();
    ck.check_bodies(None);
    let names = ck.take_names();
    let (program, mut diags) = ck.finish();
    diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
    (program, diags, names)
}

/// Decides which function bodies a check can leave out because an earlier
/// check found them clean (`rain check`'s cache). A body left out stays
/// [`FuncBody::Missing`] and is listed in [`Program::skipped`]; bodies a
/// checked one depends on (generic and yielding callees) are checked anyway.
pub trait BodyCache {
    /// Called once every signature is resolved, before any body.
    fn start(&mut self, prog: &Program, map: &SourceMap);
    /// Whether the body of the function with this key ([`Program::func_key`]),
    /// written at `span`, can be left out.
    fn skip(&self, key: &str, span: rain_diagnostics::Span, map: &SourceMap) -> bool;
    /// For a body that can be left out: its checked form, saved by an
    /// earlier check, so the program has it without checking it (builds).
    fn load(&self, _key: &str, _span: rain_diagnostics::Span, _prog: &mut Program) -> Option<Body> {
        None
    }
    /// Whether every body must end up in the program, loaded or checked,
    /// none left out (builds, which lower every function).
    fn must_check(&self) -> bool {
        false
    }
    /// Keys of the functions whose bodies lowering needed when it last
    /// lowered the function with this key (generic code compiled for it):
    /// when it's checked, those are checked too if they were left out.
    fn needs(&self, _key: &str) -> Vec<String> {
        Vec::new()
    }
}

/// A phase's name and how long it took.
pub type Timings = Vec<(&'static str, std::time::Duration)>;

/// Like [`check`], also returning how long each phase took (for
/// `RAIN_TIMINGS`), and leaving out the bodies `cache` says are clean.
pub fn check_timed(
    input: &Input,
    mut cache: Option<&mut dyn BodyCache>,
) -> (Program, Vec<Diagnostic>, Timings) {
    let mut times = Vec::new();
    let mut t = std::time::Instant::now();
    let mut lap = |name: &'static str, times: &mut Vec<_>| {
        times.push((name, t.elapsed()));
        t = std::time::Instant::now();
    };
    let mut ck = collect::Checker::new(input);
    ck.collect();
    lap("collect", &mut times);
    ck.resolve_signatures();
    lap("signatures", &mut times);
    ck.record_def_spans();
    if let Some(c) = cache.as_deref_mut() {
        c.start(&ck.prog, input.map);
    }
    ck.check_bodies(cache.as_deref());
    lap("bodies", &mut times);
    let (program, mut diags) = ck.finish();
    diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
    lap("finish", &mut times);
    (program, diags, times)
}

/// A check that left bodies out ([`check_partial`]), kept so that more of
/// them can be checked once lowering shows they're needed.
pub struct Partial {
    state: collect::State,
}

/// Like [`check_timed`], keeping what checking more bodies needs.
pub fn check_partial(
    input: &Input,
    mut cache: Option<&mut dyn BodyCache>,
) -> (Partial, Vec<Diagnostic>, Timings) {
    let mut times = Vec::new();
    let mut t = std::time::Instant::now();
    let mut lap = |name: &'static str, times: &mut Vec<_>| {
        times.push((name, t.elapsed()));
        t = std::time::Instant::now();
    };
    let mut ck = collect::Checker::new(input);
    ck.collect();
    lap("collect", &mut times);
    ck.resolve_signatures();
    lap("signatures", &mut times);
    ck.record_def_spans();
    if let Some(c) = cache.as_deref_mut() {
        c.start(&ck.prog, input.map);
    }
    ck.check_bodies(cache.as_deref());
    lap("bodies", &mut times);
    let (state, mut diags) = ck.suspend();
    diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
    lap("finish", &mut times);
    (Partial { state }, diags, times)
}

impl Partial {
    /// The program checked so far.
    pub fn program(&self) -> &Program {
        &self.state.prog
    }

    /// The checked program, ending the check.
    pub fn into_program(self) -> Program {
        self.state.prog
    }

    /// Checks the bodies of `funcs` that were left out (and the generic
    /// and yielding code they call that was too); their diagnostics,
    /// sorted. `input` is the same as for [`check_partial`].
    pub fn check_more(&mut self, input: &Input, funcs: &[FuncId]) -> Vec<Diagnostic> {
        let state = std::mem::take(&mut self.state);
        let mut ck = collect::Checker::resume(input, state);
        ck.check_left_out(funcs);
        let (state, mut diags) = ck.suspend();
        self.state = state;
        diags.sort_by_key(|d| d.span.map(|s| (s.file, s.start, s.end)));
        diags
    }
}
