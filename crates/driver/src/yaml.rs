//! A strict YAML subset with spans on every node, used for `rain.yml`.
//!
//! Accepted: block mappings, block lists, one-line flow lists of scalars
//! (`[a, "b"]`), the empty mapping `{}`, plain / single-quoted / double-quoted
//! scalars, `#` comments and a leading `---`. Everything else (tabs in
//! indentation, anchors, aliases, tags, block scalars, flow mappings with
//! content, multi-line scalars, mappings inside list items, duplicate keys) is
//! an E0801 error, so each manifest has one reading. See `docs/manifest.md`.

use rain_diagnostics::codes::E0801;
use rain_diagnostics::{Diagnostic, FileId, Span};

/// A parsed value and the text it came from.
#[derive(Debug, PartialEq)]
pub struct Node {
    /// The value.
    pub value: Value,
    /// Source text of the value. Empty for a missing value (`key:`).
    pub span: Span,
}

/// A YAML value.
#[derive(Debug, PartialEq)]
pub enum Value {
    /// `key:` with nothing after it, `~` or `null`.
    Null,
    /// A string; numbers and booleans stay strings until the manifest reads them.
    Scalar(String),
    /// A list.
    Seq(Vec<Node>),
    /// A mapping, in source order.
    Map(Vec<Entry>),
}

/// One `key: value` pair.
#[derive(Debug, PartialEq)]
pub struct Entry {
    /// The key text, unquoted.
    pub key: String,
    /// Where the key is.
    pub key_span: Span,
    /// The value.
    pub value: Node,
}

impl Value {
    /// What kind of value this is, for error messages ("a string", "a list").
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Null => "nothing",
            Value::Scalar(_) => "a string",
            Value::Seq(_) => "a list",
            Value::Map(_) => "a mapping",
        }
    }
}

struct Line<'a> {
    indent: usize,
    /// Byte offset of `text` in the file.
    start: usize,
    /// Content with comment and trailing whitespace removed; never empty.
    text: &'a str,
}

/// Parses `text` as a YAML document. Returns the first syntax error.
pub fn parse(file: FileId, text: &str) -> Result<Node, Diagnostic> {
    let lines = split_lines(file, text)?;
    let mut p = Parser {
        file,
        lines,
        pos: 0,
    };
    if p.lines.is_empty() {
        return Ok(Node {
            value: Value::Null,
            span: Span::at(file, 0),
        });
    }
    let indent = p.lines[0].indent;
    let node = p.block(indent)?;
    if let Some(line) = p.lines.get(p.pos) {
        return Err(p
            .error(
                line.start,
                line.start + line.text.len(),
                "unexpected indentation",
            )
            .label("this line doesn't line up with any mapping or list above it"));
    }
    Ok(node)
}

fn split_lines(file: FileId, text: &str) -> Result<Vec<Line<'_>>, Diagnostic> {
    let mut lines = Vec::new();
    let mut offset = 0;
    let mut first = true;
    for raw in text.split_inclusive('\n') {
        let line_start = offset;
        offset += raw.len();
        let raw = raw.trim_end_matches(['\n', '\r']);
        let body = strip_comment(raw).trim_end();
        let trimmed = body.trim_start_matches(' ');
        if trimmed.is_empty() {
            continue;
        }
        let indent = body.len() - trimmed.len();
        if trimmed.starts_with('\t') {
            let at = line_start + indent;
            return Err(Diagnostic::new(&E0801, "tab in indentation")
                .at(Span::new(file, at, at + 1))
                .label("YAML indentation must use spaces")
                .fix(
                    "replace the tab with two spaces",
                    Span::new(file, at, at + 1),
                    "  ",
                    rain_diagnostics::Applicability::Suggestion,
                ));
        }
        if first && indent == 0 && trimmed == "---" {
            first = false;
            continue;
        }
        first = false;
        if trimmed == "---" || trimmed == "..." {
            let at = line_start + indent;
            return Err(
                Diagnostic::new(&E0801, "rain.yml must hold a single YAML document")
                    .at(Span::new(file, at, at + 3))
                    .label("document marker"),
            );
        }
        lines.push(Line {
            indent,
            start: line_start + indent,
            text: trimmed,
        });
    }
    Ok(lines)
}

/// Removes a `#` comment, respecting quotes. A `#` starts a comment only at
/// the start of the line or after whitespace.
fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match quote {
            Some('"') if escaped => escaped = false,
            Some('"') if c == '\\' => escaped = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '#' && (prev == ' ' || prev == '\t') => return &line[..i],
            None => {}
        }
        prev = c;
    }
    line
}

struct Parser<'a> {
    file: FileId,
    lines: Vec<Line<'a>>,
    pos: usize,
}

fn is_seq_item(text: &str) -> bool {
    text == "-" || text.starts_with("- ")
}

impl Parser<'_> {
    fn error(&self, start: usize, end: usize, message: &str) -> Diagnostic {
        Diagnostic::new(&E0801, message).at(Span::new(self.file, start, end))
    }

    fn block(&mut self, indent: usize) -> Result<Node, Diagnostic> {
        if is_seq_item(self.lines[self.pos].text) {
            self.seq(indent)
        } else {
            self.map(indent)
        }
    }

    /// The value of a key or list item whose inline text was empty: a nested
    /// block on the following lines, or null.
    fn nested(
        &mut self,
        parent_indent: usize,
        at: usize,
        allow_same_indent_seq: bool,
    ) -> Result<Node, Diagnostic> {
        match self.lines.get(self.pos) {
            Some(next) if next.indent > parent_indent => {
                let indent = next.indent;
                self.block(indent)
            }
            Some(next)
                if allow_same_indent_seq
                    && next.indent == parent_indent
                    && is_seq_item(next.text) =>
            {
                self.seq(parent_indent)
            }
            _ => Ok(Node {
                value: Value::Null,
                span: Span::at(self.file, at),
            }),
        }
    }

    fn map(&mut self, indent: usize) -> Result<Node, Diagnostic> {
        let start = self.lines[self.pos].start;
        let mut entries: Vec<Entry> = Vec::new();
        let mut end = start;
        while let Some(line) = self.lines.get(self.pos) {
            if line.indent < indent {
                break;
            }
            if line.indent > indent {
                return Err(self
                    .error(
                        line.start,
                        line.start + line.text.len(),
                        "unexpected indentation",
                    )
                    .label("indented further than the key above it"));
            }
            let (text, line_start) = (line.text, line.start);
            if is_seq_item(text) {
                return Err(self
                    .error(
                        line_start,
                        line_start + 1,
                        "expected `key: value`, found a list item",
                    )
                    .label("a list can't continue a mapping at the same indentation"));
            }
            let (key, key_end, rest_start) = self.key(text, line_start)?;
            let key_span = Span::new(self.file, line_start, key_end);
            if let Some(first) = entries.iter().find(|e| e.key == key) {
                return Err(self
                    .error(line_start, key_end, &format!("duplicate key `{key}`"))
                    .label("repeated here")
                    .secondary(first.key_span, "first defined here"));
            }
            let rest = text[rest_start - line_start..].trim();
            let rest_offset =
                line_start + (text.len() - text[rest_start - line_start..].trim_start().len());
            self.pos += 1;
            let value = if rest.is_empty() {
                self.nested(indent, key_end + 1, true)?
            } else {
                self.inline(rest, rest_offset)?
            };
            end = end.max(value.span.end as usize).max(key_end + 1);
            entries.push(Entry {
                key,
                key_span,
                value,
            });
        }
        Ok(Node {
            value: Value::Map(entries),
            span: Span::new(self.file, start, end),
        })
    }

    /// Parses a mapping key. Returns the key, the byte offset where it ends,
    /// and the offset just after its colon.
    fn key(&self, text: &str, start: usize) -> Result<(String, usize, usize), Diagnostic> {
        if text.starts_with(['"', '\'']) {
            let (key, len) = self.quoted(text, start)?;
            let after = &text[len..];
            if !(after.starts_with(':') && (after.len() == 1 || after[1..].starts_with(' '))) {
                return Err(self.error(start, start + len, "expected `:` after the key"));
            }
            return Ok((key, start + len, start + len + 1));
        }
        let colon = text
            .char_indices()
            .find(|&(i, c)| c == ':' && (i + 1 == text.len() || text[i + 1..].starts_with(' ')))
            .map(|(i, _)| i);
        match colon {
            Some(0) => Err(self.error(start, start + 1, "missing key before `:`")),
            Some(i) => {
                let key = text[..i].trim_end();
                self.check_plain(key, start)?;
                Ok((key.to_string(), start + key.len(), start + i + 1))
            }
            None => Err(self
                .error(start, start + text.len(), "expected `key: value`")
                .help("every line in a mapping needs a key followed by `:`")),
        }
    }

    fn seq(&mut self, indent: usize) -> Result<Node, Diagnostic> {
        let start = self.lines[self.pos].start;
        let mut items = Vec::new();
        let mut end = start;
        while let Some(line) = self.lines.get(self.pos) {
            if line.indent != indent || !is_seq_item(line.text) {
                if line.indent > indent {
                    return Err(self
                        .error(
                            line.start,
                            line.start + line.text.len(),
                            "unexpected indentation",
                        )
                        .label("indented further than the list item above it"));
                }
                break;
            }
            let (text, line_start) = (line.text, line.start);
            let rest = text[1..].trim_start();
            let rest_offset = line_start + (text.len() - rest.len());
            self.pos += 1;
            let item = if rest.is_empty() {
                self.nested(indent, line_start + 1, false)?
            } else {
                if self.key(rest, rest_offset).is_ok() && !rest.starts_with('[') {
                    return Err(self
                        .error(
                            rest_offset,
                            rest_offset + rest.len(),
                            "mappings inside list items aren't supported in rain.yml",
                        )
                        .help("use a mapping keyed by name instead of a list"));
                }
                self.inline(rest, rest_offset)?
            };
            end = end.max(item.span.end as usize).max(line_start + 1);
            items.push(item);
        }
        Ok(Node {
            value: Value::Seq(items),
            span: Span::new(self.file, start, end),
        })
    }

    /// Parses a value written on the same line as its key or `-`.
    fn inline(&self, text: &str, start: usize) -> Result<Node, Diagnostic> {
        let span = Span::new(self.file, start, start + text.len());
        let first = text.chars().next().unwrap_or(' ');
        match first {
            '[' => self.flow_seq(text, start),
            '{' => {
                if text == "{}" {
                    Ok(Node {
                        value: Value::Map(Vec::new()),
                        span,
                    })
                } else {
                    Err(self
                        .error(start, start + text.len(), "flow mappings aren't supported in rain.yml")
                        .help("write the mapping as indented `key: value` lines; only the empty mapping `{}` may be written inline"))
                }
            }
            '"' | '\'' => {
                let (value, len) = self.quoted(text, start)?;
                if len != text.len() {
                    return Err(self.error(
                        start + len,
                        start + text.len(),
                        "unexpected text after the closing quote",
                    ));
                }
                Ok(Node {
                    value: Value::Scalar(value),
                    span,
                })
            }
            _ => {
                self.check_plain(text, start)?;
                if let Some(i) = text.find(": ") {
                    return Err(self
                        .error(start + i, start + i + 1, "unexpected `:` in a value")
                        .help(
                            "put a nested mapping on its own indented lines, or quote the value",
                        ));
                }
                let value = match text {
                    "~" | "null" => Value::Null,
                    _ => Value::Scalar(text.to_string()),
                };
                Ok(Node { value, span })
            }
        }
    }

    fn check_plain(&self, text: &str, start: usize) -> Result<(), Diagnostic> {
        let unsupported = match text.chars().next() {
            Some('&') => Some("anchors"),
            Some('*') => Some("aliases"),
            Some('!') => Some("tags"),
            Some('|' | '>') => Some("block scalars"),
            Some('@' | '`' | '%') => Some("values starting with this character"),
            _ => None,
        };
        match unsupported {
            Some(what) => Err(self
                .error(
                    start,
                    start + text.len(),
                    &format!("{what} aren't supported in rain.yml"),
                )
                .help("quote the value if it's meant as a string")),
            None => Ok(()),
        }
    }

    fn flow_seq(&self, text: &str, start: usize) -> Result<Node, Diagnostic> {
        if !text.ends_with(']') {
            return Err(self
                .error(start, start + text.len(), "unclosed `[`")
                .help("flow lists must open and close on one line"));
        }
        let inner = &text[1..text.len() - 1];
        let mut items = Vec::new();
        let mut item_start = 0;
        let mut quote: Option<char> = None;
        let mut escaped = false;
        let mut pieces = Vec::new();
        for (i, c) in inner.char_indices() {
            match quote {
                Some('"') if escaped => escaped = false,
                Some('"') if c == '\\' => escaped = true,
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c == ',' => {
                    pieces.push((item_start, i));
                    item_start = i + 1;
                }
                None if c == '[' || c == '{' => {
                    let at = start + 1 + i;
                    return Err(self.error(
                        at,
                        at + 1,
                        "nested collections in flow lists aren't supported in rain.yml",
                    ));
                }
                None => {}
            }
        }
        pieces.push((item_start, inner.len()));
        let last = pieces.len() - 1;
        for (n, (a, b)) in pieces.into_iter().enumerate() {
            let piece = &inner[a..b];
            let trimmed = piece.trim();
            let offset = start + 1 + a + (piece.len() - piece.trim_start().len());
            if trimmed.is_empty() {
                // `[]` and a trailing comma are fine; an empty item in the middle isn't.
                if n == last && (n > 0 || inner.trim().is_empty()) {
                    continue;
                }
                return Err(self.error(offset, offset + 1, "empty item in list"));
            }
            items.push(self.inline(trimmed, offset)?);
        }
        Ok(Node {
            value: Value::Seq(items),
            span: Span::new(self.file, start, start + text.len()),
        })
    }

    /// Parses a quoted scalar at the start of `text`. Returns the value and
    /// the number of bytes consumed, including both quotes.
    fn quoted(&self, text: &str, start: usize) -> Result<(String, usize), Diagnostic> {
        let quote = text.chars().next().expect("caller checked");
        let mut out = String::new();
        let mut chars = text.char_indices().skip(1).peekable();
        while let Some((i, c)) = chars.next() {
            if c == quote {
                if quote == '\'' && chars.peek().map(|&(_, c)| c) == Some('\'') {
                    chars.next();
                    out.push('\'');
                    continue;
                }
                return Ok((out, i + 1));
            }
            if c == '\\' && quote == '"' {
                let Some((j, e)) = chars.next() else { break };
                out.push(match e {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'n' => '\n',
                    't' => '\t',
                    _ => {
                        let at = start + i;
                        return Err(self.error(
                            at,
                            start + j + e.len_utf8(),
                            &format!("unknown escape `\\{e}`"),
                        ));
                    }
                });
                continue;
            }
            out.push(c);
        }
        Err(self
            .error(start, start + text.len(), "unterminated string")
            .label(format!("missing closing {quote}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(text: &str) -> Node {
        parse(FileId(0), text).unwrap_or_else(|d| panic!("{}", d.message))
    }

    fn err(text: &str) -> String {
        parse(FileId(0), text).unwrap_err().message
    }

    fn scalar(n: &Node) -> &str {
        match &n.value {
            Value::Scalar(s) => s,
            v => panic!("expected scalar, got {v:?}"),
        }
    }

    fn entries(n: &Node) -> &[Entry] {
        match &n.value {
            Value::Map(e) => e,
            v => panic!("expected map, got {v:?}"),
        }
    }

    fn items(n: &Node) -> &[Node] {
        match &n.value {
            Value::Seq(i) => i,
            v => panic!("expected seq, got {v:?}"),
        }
    }

    #[test]
    fn manifest_shape() {
        let text = "---\n# comment\nname: app  # trailing\nedition: \"2026\"\ncapabilities: [net, 'fs.read',]\ndependencies:\n  json:\n    path: ../json\n    capabilities: []\n  http:\n    git: https://x.test/h#frag\nlist:\n- a\n- \"b\"\nempty: {}\nnothing:\n";
        let root = p(text);
        let e = entries(&root);
        let keys: Vec<&str> = e.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "name",
                "edition",
                "capabilities",
                "dependencies",
                "list",
                "empty",
                "nothing"
            ]
        );
        assert_eq!(scalar(&e[0].value), "app");
        assert_eq!(scalar(&e[1].value), "2026");
        let caps: Vec<&str> = items(&e[2].value).iter().map(scalar).collect();
        assert_eq!(caps, ["net", "fs.read"]);
        let deps = entries(&e[3].value);
        assert_eq!(deps[0].key, "json");
        assert_eq!(scalar(&entries(&deps[0].value)[0].value), "../json");
        assert!(items(&entries(&deps[0].value)[1].value).is_empty());
        // `#` without a space before it isn't a comment.
        assert_eq!(
            scalar(&entries(&deps[1].value)[0].value),
            "https://x.test/h#frag"
        );
        let list: Vec<&str> = items(&e[4].value).iter().map(scalar).collect();
        assert_eq!(list, ["a", "b"]);
        assert!(entries(&e[5].value).is_empty());
        assert_eq!(e[6].value.value, Value::Null);
    }

    #[test]
    fn spans_point_at_source() {
        let text = "name: app\ncapabilities: [net, fs.read]\n";
        let root = p(text);
        let e = entries(&root);
        let span = |s: Span| &text[s.start as usize..s.end as usize];
        assert_eq!(span(e[0].key_span), "name");
        assert_eq!(span(e[0].value.span), "app");
        let caps = items(&e[1].value);
        assert_eq!(span(caps[1].span), "fs.read");
    }

    #[test]
    fn quoting() {
        let root =
            p("a: \"x\\\"y # not a comment\"\nb: 'it''s'\n\"c d\": e\nf: [\"a\\\",b\", c]\n");
        let e = entries(&root);
        assert_eq!(scalar(&e[0].value), "x\"y # not a comment");
        assert_eq!(scalar(&e[1].value), "it's");
        assert_eq!(e[2].key, "c d");
        let f: Vec<&str> = items(&e[3].value).iter().map(scalar).collect();
        assert_eq!(f, ["a\",b", "c"]);
    }

    #[test]
    fn empty_document() {
        assert_eq!(p("# only a comment\n\n").value, Value::Null);
    }

    #[test]
    fn rejects_unsupported_yaml() {
        assert_eq!(err("a:\n\tb: c\n"), "tab in indentation");
        assert_eq!(err("a: 1\na: 2\n"), "duplicate key `a`");
        assert_eq!(err("a: &x 1\n"), "anchors aren't supported in rain.yml");
        assert_eq!(err("a: *x\n"), "aliases aren't supported in rain.yml");
        assert_eq!(
            err("a: |\n  text\n"),
            "block scalars aren't supported in rain.yml"
        );
        assert_eq!(
            err("a: {b: c}\n"),
            "flow mappings aren't supported in rain.yml"
        );
        assert_eq!(
            err("a: [b, [c]]\n"),
            "nested collections in flow lists aren't supported in rain.yml"
        );
        assert_eq!(err("a: [b\n"), "unclosed `[`");
        assert_eq!(err("a: [b,,c]\n"), "empty item in list");
        assert_eq!(err("a: \"b\n"), "unterminated string");
        assert_eq!(err("a: b: c\n"), "unexpected `:` in a value");
        assert_eq!(err("a: 1\n  b: 2\n"), "unexpected indentation");
        assert_eq!(
            err("a:\n  - x: 1\n"),
            "mappings inside list items aren't supported in rain.yml"
        );
        assert_eq!(err("just text\n"), "expected `key: value`");
        assert_eq!(
            err("a: 1\n---\nb: 2\n"),
            "rain.yml must hold a single YAML document"
        );
        assert_eq!(err("a: \"\\q\"\n"), "unknown escape `\\q`");
    }
}
