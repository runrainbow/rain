//! A runtime panic as `rain` reads it from a native program's raw report
//! (`RAIN_PANIC_RAW`, runtime/rain_rt.c `panic_exit`), before it becomes a
//! diagnostic (`main.rs`, `panic_diagnostic`).

use rain_diagnostics::{Code, Span};

/// A runtime panic.
#[derive(Debug)]
pub struct Panic {
    /// R-code.
    pub code: &'static Code,
    /// What happened.
    pub message: String,
    /// Where.
    pub span: Span,
    /// Values involved, as `name = value` text.
    pub values: Vec<String>,
    /// Call stack, innermost first: function name and the location in it.
    pub stack: Vec<(String, Span)>,
    /// A label at the location, for a panic inside a drop (`f` is dropped
    /// here), and a second place to point at (where `f` was created).
    pub label: Option<String>,
    /// See `label`.
    pub secondary: Option<(Span, String)>,
}

/// The span of each function of `mir` by symbol: what a raw report's frame
/// keys name, when its sites count from their function's start (docs/dev.md,
/// "Panic positions").
pub fn function_spans(mir: &rain_mir::Program) -> std::collections::BTreeMap<String, Span> {
    mir.funcs
        .iter()
        .filter(|f| !f.check_only)
        .map(|f| (f.symbol.clone(), f.span))
        .collect()
}
