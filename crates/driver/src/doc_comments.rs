//! Doc comments: the `#` lines right above a declaration (past its
//! annotations), as the doc-example lint (doclint.rs) and `rain context`
//! (context.rs) read them.

use rain_syntax::ast;
use std::collections::BTreeSet;

/// One file's lines, and which of them are only a comment.
pub struct Comments<'a> {
    text: &'a str,
    starts: Vec<usize>,
    comment_lines: BTreeSet<usize>,
}

impl<'a> Comments<'a> {
    /// The comments of `file`, whose source is `text`.
    pub fn new(text: &'a str, file: &ast::File) -> Comments<'a> {
        let starts: Vec<usize> = std::iter::once(0)
            .chain(text.match_indices('\n').map(|(i, _)| i + 1))
            .collect();
        let comment_lines = file
            .comments
            .iter()
            .filter_map(|c| {
                let line = starts.partition_point(|&s| s <= c.span.start as usize) - 1;
                text[starts[line]..c.span.start as usize]
                    .trim()
                    .is_empty()
                    .then_some(line)
            })
            .collect();
        Comments {
            text,
            starts,
            comment_lines,
        }
    }

    /// The line (0-based) holding byte `pos`.
    pub fn line_of(&self, pos: u32) -> usize {
        self.starts.partition_point(|&s| s <= pos as usize) - 1
    }

    /// Line `i` without its newline, trimmed.
    fn line_text(&self, i: usize) -> &'a str {
        let s = self.starts[i];
        let e = self.starts.get(i + 1).map_or(self.text.len(), |e| e - 1);
        self.text[s..e.max(s)].trim()
    }

    /// The doc comment of the declaration on line `line`: the comment lines
    /// right above it, past any `@[...]` annotation lines, top first, each
    /// trimmed (still starting with `#`).
    pub fn above(&self, line: usize) -> Vec<&'a str> {
        self.above_lines(line).map(|l| self.line_text(l)).collect()
    }

    /// The lines (0-based) of [`Comments::above`]'s doc comment: empty when
    /// there's none.
    pub fn above_lines(&self, line: usize) -> std::ops::Range<usize> {
        let mut i = line;
        while i > 0 && self.line_text(i - 1).starts_with("@[") {
            i -= 1;
        }
        let end = i;
        while i > 0 && self.comment_lines.contains(&(i - 1)) {
            i -= 1;
        }
        i..end
    }
}
