//! Human and JSON rendering. The JSON format is documented in
//! `docs/diagnostics.md`; bump [`JSON_VERSION`] on any incompatible change.

use crate::diagnostic::{Applicability, Diagnostic, Severity};
use crate::source::{SourceMap, Span};
use serde::Serialize;
use std::fmt::Write;

/// Version of the JSON diagnostic format.
pub const JSON_VERSION: u32 = 1;

/// Warnings shown one by one before the rest with the same code are
/// counted in one line instead: code written before the clone lint
/// (L0010) can have hundreds, which `rain fix` removes in one go. JSON
/// output lists every one.
const SHOWN: &[(&str, usize)] = &[("L0010", 5)];

/// Renders diagnostics for a terminal, in the order given; past
/// [`SHOWN`]'s limit, a code's warnings are counted at the end.
pub fn human(map: &SourceMap, diagnostics: &[Diagnostic]) -> String {
    let mut out = String::new();
    let mut seen: Vec<usize> = vec![0; SHOWN.len()];
    for d in diagnostics {
        if let Some(i) = SHOWN.iter().position(|(c, _)| *c == d.code.id) {
            seen[i] += 1;
            if seen[i] > SHOWN[i].1 {
                continue;
            }
        }
        render_one(&mut out, map, d);
        out.push('\n');
    }
    for (i, (code, limit)) in SHOWN.iter().enumerate() {
        if seen[i] > *limit {
            let more = seen[i] - limit;
            let fixable = diagnostics.iter().filter(|d| d.code.id == *code).all(|d| {
                d.fix
                    .as_ref()
                    .is_some_and(|f| f.applicability == Applicability::Auto)
            });
            let title = diagnostics
                .iter()
                .find(|d| d.code.id == *code)
                .map_or("", |d| d.code.title);
            let fix = if fixable {
                "; `rain fix` fixes them all"
            } else {
                ""
            };
            let _ = writeln!(
                out,
                "warning[{code}]: {more} more not shown ({title}, {} in all){fix}; `--format=json` lists each\n",
                seen[i]
            );
        }
    }
    visible(out)
}

/// `text` with every control character but newline and tab shown as a
/// symbol of one character (U+2400's pictures, U+FFFD for C1), so carets
/// stay under their columns. Strings and comments may hold raw escapes
/// and carriage returns, and a snippet printed them to the terminal: a
/// drop could retitle the window, hide lines or print a fake "no errors"
/// over the real ones. JSON output escapes them already.
pub fn visible(text: String) -> String {
    let control = |c: char| c.is_control() && c != '\n' && c != '\t';
    if !text.chars().any(control) {
        return text;
    }
    text.chars()
        .map(|c| match c {
            c if !control(c) => c,
            '\u{7f}' => '\u{2421}',
            c if (c as u32) < 0x20 => char::from_u32(0x2400 + c as u32).unwrap_or('\u{fffd}'),
            _ => '\u{fffd}',
        })
        .collect()
}

fn render_one(out: &mut String, map: &SourceMap, d: &Diagnostic) {
    let kind = match d.severity() {
        Severity::Error => "error",
        Severity::Warning => "warning",
        Severity::Panic => "panic",
    };
    let _ = writeln!(out, "{kind}[{}]: {}", d.code.id, d.message);

    let mut lines: Vec<u32> = Vec::new();
    if let Some(span) = d.span {
        lines.push(map.file(span.file).line_col(span.start).line);
    }
    lines.extend(
        d.secondary
            .iter()
            .map(|l| map.file(l.span.file).line_col(l.span.start).line),
    );
    let width = lines.iter().max().map_or(1, |l| l.to_string().len());
    let pad = " ".repeat(width);

    if let Some(span) = d.span {
        let at = location(map, span);
        let _ = writeln!(out, "{pad}--> {at}");
        snippet(out, map, span, '^', d.label.as_deref(), width);
    }
    for label in &d.secondary {
        let at = location(map, label.span);
        let _ = writeln!(out, "{pad}::: {at}");
        snippet(out, map, label.span, '-', Some(&label.message), width);
    }
    // A note or help of several lines (an example) lines up under its
    // first line's text.
    let indent =
        |text: &str, head: &str| text.replace('\n', &format!("\n{pad}{}", " ".repeat(head.len())));
    for note in &d.notes {
        let _ = writeln!(out, "{pad} = note: {}", indent(note, " = note: "));
    }
    if let Some(help) = &d.help {
        let _ = writeln!(out, "{pad} = help: {}", indent(help, " = help: "));
    }
    if let Some(fix) = &d.fix {
        let how = match fix.applicability {
            Applicability::Auto => " (rain fix applies this)",
            Applicability::Suggestion if d.copies_fix() => " (rain fix --copies applies this)",
            Applicability::Suggestion => "",
        };
        let _ = writeln!(out, "{pad} = fix: {}{how}", fix.message);
    }
}

fn location(map: &SourceMap, span: Span) -> String {
    let file = map.file(span.file);
    let lc = file.line_col(span.start);
    format!("{}:{}:{}", file.name, lc.line, lc.col)
}

/// Source lines longer than this many bytes are shown as a window around
/// the span, so a diagnostic's size doesn't grow with its line: a 300 KB
/// line holding 100,000 errors printed 45 GB before.
const LONG_LINE: usize = 200;

/// How many bytes of a long line the window shows on each side of the span.
const CONTEXT: usize = 60;

fn snippet(
    out: &mut String,
    map: &SourceMap,
    span: Span,
    mark: char,
    label: Option<&str>,
    width: usize,
) {
    let file = map.file(span.file);
    let start = file.line_col(span.start);
    let end = file.line_col(span.end);
    let text = file.line_text(start.line);
    let line_start = text.as_ptr() as usize - file.text.as_ptr() as usize;
    // The span's bytes within the line; a multi-line span is underlined to
    // the end of its first line.
    let from = (span.start as usize)
        .saturating_sub(line_start)
        .min(text.len());
    let upto = if end.line == start.line {
        (span.end as usize)
            .saturating_sub(line_start)
            .min(text.len())
    } else {
        text.len()
    }
    .max(from);
    let (shown, mark_from, mark_upto) = if text.len() <= LONG_LINE {
        (text.to_string(), from, upto)
    } else {
        let mut lo = from.saturating_sub(CONTEXT);
        while !text.is_char_boundary(lo) {
            lo -= 1;
        }
        let mut hi = upto
            .min(from + CONTEXT)
            .saturating_add(CONTEXT)
            .min(text.len());
        while !text.is_char_boundary(hi) {
            hi += 1;
        }
        let before = if lo > 0 { "…" } else { "" };
        let after = if hi < text.len() { "…" } else { "" };
        let shown = format!("{before}{}{after}", &text[lo..hi]);
        let shift = before.len();
        (shown, from - lo + shift, upto.min(hi) - lo + shift)
    };
    let col = shown[..mark_from].chars().count();
    let marks = shown[mark_from..mark_upto].chars().count().max(1);
    let pad = " ".repeat(width);
    let _ = writeln!(out, "{pad} |");
    let _ = writeln!(out, "{:>width$} | {shown}", start.line);
    let _ = write!(
        out,
        "{pad} | {}{}",
        " ".repeat(col),
        mark.to_string().repeat(marks)
    );
    match label {
        Some(l) => {
            let _ = writeln!(out, " {l}");
        }
        None => out.push('\n'),
    }
}

#[derive(Serialize)]
struct JsonReport<'a> {
    version: u32,
    diagnostics: Vec<JsonDiagnostic<'a>>,
    summary: JsonSummary,
}

#[derive(Serialize)]
struct JsonSummary {
    errors: usize,
    warnings: usize,
    panics: usize,
}

#[derive(Serialize)]
struct JsonDiagnostic<'a> {
    code: &'a str,
    severity: Severity,
    message: &'a str,
    span: Option<JsonSpan<'a>>,
    label: Option<&'a str>,
    secondary: Vec<JsonLabel<'a>>,
    notes: &'a [String],
    help: Option<&'a str>,
    fix: Option<JsonFix<'a>>,
    root_cause: bool,
}

#[derive(Serialize)]
struct JsonSpan<'a> {
    file: &'a str,
    start: u32,
    end: u32,
    line: u32,
    col: u32,
    end_line: u32,
    end_col: u32,
}

#[derive(Serialize)]
struct JsonLabel<'a> {
    span: JsonSpan<'a>,
    message: &'a str,
}

#[derive(Serialize)]
struct JsonFix<'a> {
    message: &'a str,
    applicability: Applicability,
    edits: Vec<JsonEdit<'a>>,
}

#[derive(Serialize)]
struct JsonEdit<'a> {
    span: JsonSpan<'a>,
    replacement: &'a str,
}

fn json_span(map: &SourceMap, span: Span) -> JsonSpan<'_> {
    let file = map.file(span.file);
    let start = file.line_col(span.start);
    let end = file.line_col(span.end);
    JsonSpan {
        file: &file.name,
        start: span.start,
        end: span.end,
        line: start.line,
        col: start.col,
        end_line: end.line,
        end_col: end.col,
    }
}

/// Renders diagnostics as one line of JSON, followed by a newline.
pub fn json(map: &SourceMap, diagnostics: &[Diagnostic]) -> String {
    let report = JsonReport {
        version: JSON_VERSION,
        diagnostics: diagnostics
            .iter()
            .map(|d| json_diagnostic(map, d))
            .collect(),
        summary: JsonSummary {
            errors: count(diagnostics, Severity::Error),
            warnings: count(diagnostics, Severity::Warning),
            panics: count(diagnostics, Severity::Panic),
        },
    };
    let mut s = serde_json::to_string(&report).expect("diagnostics serialize");
    s.push('\n');
    s
}

/// Each diagnostic as the JSON object [`json`] lists it as, with its
/// severity: for joining diagnostics rendered against different maps
/// ([`json_join`]).
pub fn json_items(map: &SourceMap, diagnostics: &[Diagnostic]) -> Vec<(String, Severity)> {
    diagnostics
        .iter()
        .map(|d| {
            let text =
                serde_json::to_string(&json_diagnostic(map, d)).expect("diagnostics serialize");
            (text, d.severity())
        })
        .collect()
}

/// The report [`json`] writes (without its newline) of items from
/// [`json_items`].
pub fn json_join(items: &[(String, Severity)]) -> String {
    let n = |s: Severity| items.iter().filter(|i| i.1 == s).count();
    let list: Vec<&str> = items.iter().map(|i| i.0.as_str()).collect();
    format!(
        "{{\"version\":{JSON_VERSION},\"diagnostics\":[{}],\"summary\":{{\"errors\":{},\"warnings\":{},\"panics\":{}}}}}",
        list.join(","),
        n(Severity::Error),
        n(Severity::Warning),
        n(Severity::Panic)
    )
}

/// A report with no diagnostics, as [`json_join`] writes it.
pub const NO_DIAGNOSTICS: &str =
    "{\"version\":1,\"diagnostics\":[],\"summary\":{\"errors\":0,\"warnings\":0,\"panics\":0}}";

fn json_diagnostic<'a>(map: &'a SourceMap, d: &'a Diagnostic) -> JsonDiagnostic<'a> {
    JsonDiagnostic {
        code: d.code.id,
        severity: d.severity(),
        message: &d.message,
        span: d.span.map(|s| json_span(map, s)),
        label: d.label.as_deref(),
        secondary: d
            .secondary
            .iter()
            .map(|l| JsonLabel {
                span: json_span(map, l.span),
                message: &l.message,
            })
            .collect(),
        notes: &d.notes,
        help: d.help.as_deref(),
        fix: d.fix.as_ref().map(|f| JsonFix {
            message: &f.message,
            applicability: f.applicability,
            edits: f
                .edits
                .iter()
                .map(|e| JsonEdit {
                    span: json_span(map, e.span),
                    replacement: &e.replacement,
                })
                .collect(),
        }),
        root_cause: d.root_cause,
    }
}

/// Number of diagnostics with the given severity.
pub fn count(diagnostics: &[Diagnostic], severity: Severity) -> usize {
    diagnostics
        .iter()
        .filter(|d| d.severity() == severity)
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes::E0803;
    use crate::diagnostic::Applicability;

    #[test]
    fn joined_items_match_json() {
        let (map, diags) = sample();
        assert_eq!(
            json_join(&json_items(&map, &diags)),
            json(&map, &diags).trim_end()
        );
        assert_eq!(json_join(&[]), json(&map, &[]).trim_end());
        assert_eq!(json_join(&[]), NO_DIAGNOSTICS);
    }

    fn sample() -> (SourceMap, Vec<Diagnostic>) {
        let mut map = SourceMap::new();
        let f = map.add("rain.yml", "name: MyApp\nedition: \"2026\"\n");
        let span = Span::new(f, 6, 11);
        let d = Diagnostic::new(&E0803, "drop name `MyApp` isn't snake_case")
            .at(span)
            .label("not snake_case")
            .fix("rename to `my_app`", span, "my_app", Applicability::Auto);
        (map, vec![d])
    }

    #[test]
    fn long_lines_show_a_window_around_the_span() {
        let mut map = SourceMap::new();
        let line = format!("{}é{}", "a".repeat(1000), "b".repeat(1000));
        let f = map.add("x.rn", &line);
        // The `é` and the `b` after it, 1000 bytes in.
        let d = Diagnostic::new(&E0803, "here").at(Span::new(f, 1000, 1003));
        let out = human(&map, &[d]);
        let shown = format!("…{}é{}…", "a".repeat(60), "b".repeat(61));
        assert!(out.contains(&format!("1 | {shown}\n")), "{out}");
        assert!(
            out.contains(&format!("  | {}^^\n", " ".repeat(61))),
            "{out}"
        );
        // Many diagnostics on one long line stay small.
        let many: Vec<Diagnostic> = (0..500)
            .map(|i| Diagnostic::new(&E0803, "here").at(Span::new(f, i * 2, i * 2 + 1)))
            .collect();
        assert!(human(&map, &many).len() < 500 * 400);
    }

    /// Audit T-3: a string's raw escape and carriage return reached the
    /// terminal through the snippet.
    #[test]
    fn control_characters_are_shown_not_sent() {
        let mut map = SourceMap::new();
        let text = "x = \"\u{1b}]0;title\u{7}\u{1b}[2K\rok\u{9b}\" + 1\n";
        let file = map.add("m.rn", text);
        let d = Diagnostic::new(&E0803, "no")
            .at(Span::new(file, 4, 24))
            .label("here");
        let out = human(&map, &[d]);
        assert!(!out.chars().any(|c| c.is_control() && c != '\n'), "{out:?}");
        assert!(
            out.contains("\u{241b}]0;title\u{2407}\u{241b}[2K\u{240d}ok\u{fffd}"),
            "{out}"
        );
        // The caret line still lines up with the snippet.
        let lines: Vec<&str> = out.lines().collect();
        let snip = lines.iter().position(|l| l.contains("title")).unwrap();
        let at = |l: &str, c: char| l.chars().position(|x| x == c).unwrap();
        assert_eq!(at(lines[snip], '"'), at(lines[snip + 1], '^'));
    }

    #[test]
    fn human_output() {
        let (map, ds) = sample();
        let expected = "\
error[E0803]: drop name `MyApp` isn't snake_case
 --> rain.yml:1:7
  |
1 | name: MyApp
  |       ^^^^^ not snake_case
  = fix: rename to `my_app` (rain fix applies this)

";
        assert_eq!(human(&map, &ds), expected);
    }

    #[test]
    fn json_output() {
        let (map, ds) = sample();
        let v: serde_json::Value = serde_json::from_str(&json(&map, &ds)).unwrap();
        assert_eq!(v["version"], 1);
        assert_eq!(v["summary"]["errors"], 1);
        let d = &v["diagnostics"][0];
        assert_eq!(d["code"], "E0803");
        assert_eq!(d["severity"], "error");
        assert_eq!(d["span"]["line"], 1);
        assert_eq!(d["span"]["col"], 7);
        assert_eq!(d["span"]["end_col"], 12);
        assert_eq!(d["fix"]["applicability"], "auto");
        assert_eq!(d["fix"]["edits"][0]["replacement"], "my_app");
        assert_eq!(d["root_cause"], true);
    }
}
