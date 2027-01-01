//! Lexer, parser, syntax tree and formatter for Rain source files (`.rn`).
//!
//! - [`parse`]: source text to an [`ast::File`] plus diagnostics.
//! - [`ast`]: the tree.
//! - [`dump`]: a span-free s-expression form, for tests and round-trip checks.
//! - [`fmt`]: `rain fmt`.
//!
//! The grammar is written down in GRAMMAR.md, whose examples are tested
//! against this parser.

pub mod ast;
pub mod dump;
pub mod fmt;
pub mod lexer;
pub mod naming;
mod parser;
pub mod print;

pub use parser::{Parsed, parse, parse_at, parse_expr, parse_mapped};
