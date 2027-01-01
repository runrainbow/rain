//! The [`Diagnostic`] type and its builder methods.

use crate::codes::Code;
use crate::source::Span;
use serde::Serialize;

/// How serious a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Compilation fails.
    Error,
    /// A lint; compilation continues.
    Warning,
    /// A runtime panic: a bug found while the program ran.
    Panic,
}

/// Whether `rain fix` may apply a fix without a human or agent choosing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Applicability {
    /// Unambiguous: `rain fix` applies it.
    Auto,
    /// Probably right, but needs a decision; `rain fix` leaves it.
    Suggestion,
}

/// A replacement of the text under `span`. An empty span inserts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// Text to replace.
    pub span: Span,
    /// Replacement text.
    pub replacement: String,
}

/// A concrete fix: one or more edits with a short description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    /// What the fix does, e.g. "rename to `my_app`".
    pub message: String,
    /// Edits, applied together.
    pub edits: Vec<Edit>,
    /// Whether `rain fix` applies it automatically.
    pub applicability: Applicability,
}

/// A secondary location with a short message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    /// Where.
    pub span: Span,
    /// What is there.
    pub message: String,
}

/// One compiler message.
///
/// Every diagnostic has a stable [`Code`]. `span` is `None` only for
/// diagnostics with no source location, such as a file that can't be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// Stable error code.
    pub code: &'static Code,
    /// Main message, one line, no trailing period.
    pub message: String,
    /// Primary location.
    pub span: Option<Span>,
    /// Text shown under the primary span.
    pub label: Option<String>,
    /// Other relevant locations.
    pub secondary: Vec<Label>,
    /// Extra facts (`= note: ...`).
    pub notes: Vec<String>,
    /// Advice when there is no mechanical fix (`= help: ...`).
    pub help: Option<String>,
    /// A concrete fix, where one exists.
    pub fix: Option<Fix>,
    /// False when this error is a consequence of another reported error.
    pub root_cause: bool,
}

impl Diagnostic {
    /// A diagnostic with code `code` and message `message`, without a location.
    pub fn new(code: &'static Code, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            code,
            message: message.into(),
            span: None,
            label: None,
            secondary: Vec::new(),
            notes: Vec::new(),
            help: None,
            fix: None,
            root_cause: true,
        }
    }

    /// Whether its fix is a copy that `rain fix --copies` adds and plain
    /// `rain fix` leaves (taking ownership is the other answer): E0305's
    /// and E0306's suggested `.clone`.
    pub fn copies_fix(&self) -> bool {
        self.fix.as_ref().is_some_and(|f| {
            f.applicability == Applicability::Suggestion
                && matches!(self.code.id, "E0305" | "E0306")
                && !f.edits.is_empty()
                && f.edits
                    .iter()
                    .all(|e| e.span.start == e.span.end && e.replacement == ".clone")
        })
    }

    /// Severity, taken from the code.
    pub fn severity(&self) -> Severity {
        self.code.severity
    }

    /// Sets the primary span.
    pub fn at(mut self, span: Span) -> Diagnostic {
        self.span = Some(span);
        self
    }

    /// Sets the label under the primary span.
    pub fn label(mut self, label: impl Into<String>) -> Diagnostic {
        self.label = Some(label.into());
        self
    }

    /// Adds a secondary location.
    pub fn secondary(mut self, span: Span, message: impl Into<String>) -> Diagnostic {
        self.secondary.push(Label {
            span,
            message: message.into(),
        });
        self
    }

    /// Adds a note.
    pub fn note(mut self, note: impl Into<String>) -> Diagnostic {
        self.notes.push(note.into());
        self
    }

    /// Sets the help text.
    pub fn help(mut self, help: impl Into<String>) -> Diagnostic {
        self.help = Some(help.into());
        self
    }

    /// Sets a single-edit fix.
    pub fn fix(
        mut self,
        message: impl Into<String>,
        span: Span,
        replacement: impl Into<String>,
        applicability: Applicability,
    ) -> Diagnostic {
        self.fix = Some(Fix {
            message: message.into(),
            edits: vec![Edit {
                span,
                replacement: replacement.into(),
            }],
            applicability,
        });
        self
    }
}
