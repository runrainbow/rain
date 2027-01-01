//! Diagnostics shared by every Rain compiler pass and tool.
//!
//! - [`source`]: files, byte spans, line/column lookup.
//! - [`Diagnostic`]: a coded message with a span, labels, notes and a fix.
//! - [`codes`]: the registry of stable codes and their `rain explain` text.
//! - [`render`]: human and JSON output (format in `docs/diagnostics.md`).
//! - [`suggest`]: "did you mean" helpers.

pub mod codes;
mod diagnostic;
pub mod render;
pub mod source;
pub mod span_codec;
pub mod suggest;

pub use codes::Code;
pub use diagnostic::{Applicability, Diagnostic, Edit, Fix, Label, Severity};
pub use source::{FileId, LineCol, SourceFile, SourceMap, Span};
