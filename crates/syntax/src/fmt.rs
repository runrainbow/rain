//! `rain fmt`: the one formatter, with no options.
//!
//! Style: two-space indentation, canonical spacing, at most one blank line in
//! a row and none at the start or end of a body. Line breaks are kept where
//! the source has them (between list elements, before `.` in a method chain,
//! after a binary operator); nothing is re-wrapped. Literals are printed
//! exactly as written. Calls with a receiver always get parentheses
//! (SPEC §15); receiverless one-argument statements keep their form.
//!
//! The output is parsed again and must produce the same tree (see [`dump`]),
//! so formatting can never change what a program means.

use crate::ast::*;
use crate::dump;
use crate::parse;
use rain_diagnostics::{Diagnostic, FileId, Span};

/// Why a file couldn't be formatted.
#[derive(Debug)]
pub enum FmtError {
    /// The file has syntax errors.
    Syntax(Vec<Diagnostic>),
    /// A comment sits somewhere the formatter can't place it yet.
    Comment {
        /// 1-based line of the comment.
        line: u32,
    },
    /// The formatted output would mean something different: a formatter bug.
    Changed,
}

impl std::fmt::Display for FmtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FmtError::Syntax(d) => write!(f, "{} syntax error(s)", d.len()),
            FmtError::Comment { line } => write!(
                f,
                "can't format the comment on line {line}: move it onto its own line or to the end of a line"
            ),
            FmtError::Changed => write!(
                f,
                "formatting would change the program (a rain fmt bug); the file was left alone"
            ),
        }
    }
}

/// Formats source text. Files whose tree is complete are formatted even if
/// they have other errors: `puts a, b` becomes `puts(a, b)`.
pub fn format_source(file: FileId, src: &str) -> Result<String, FmtError> {
    let parsed = parse(file, src);
    if !parsed.complete {
        return Err(FmtError::Syntax(parsed.errors));
    }
    let out = format_file(src, &parsed.file)?;
    let again = parse(file, &out);
    if !again.complete || dump::file(&again.file) != dump::file(&parsed.file) {
        return Err(FmtError::Changed);
    }
    if again.file.comments.len() != parsed.file.comments.len() {
        return Err(FmtError::Changed);
    }
    Ok(out)
}

fn format_file(src: &str, f: &File) -> Result<String, FmtError> {
    let mut line_starts = vec![0u32];
    for (i, b) in src.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(i as u32 + 1);
        }
    }
    let mut p = Printer {
        src,
        line_starts,
        out: String::new(),
        indent: 0,
        comments: &f.comments,
        next_comment: 0,
        cursor: 0,
        pending_heredocs: Vec::new(),
        heredoc_end: 0,
        error: None,
        extra: 0,
    };
    p.stmts(&f.items, src.len() as u32);
    if let Some(e) = p.error {
        return Err(e);
    }
    if p.next_comment != f.comments.len() {
        let c = &f.comments[p.next_comment];
        return Err(FmtError::Comment {
            line: p.line(c.span.start) + 1,
        });
    }
    let mut out = p.out.trim_end_matches('\n').to_string();
    if !out.is_empty() {
        out.push('\n');
    }
    Ok(out)
}

struct Printer<'a> {
    src: &'a str,
    line_starts: Vec<u32>,
    out: String,
    indent: usize,
    comments: &'a [Comment],
    next_comment: usize,
    /// Source offset up to which everything has been printed.
    cursor: u32,
    pending_heredocs: Vec<Span>,
    /// End offset of the last heredoc body printed.
    heredoc_end: u32,
    error: Option<FmtError>,
    /// Extra columns added to every indentation: an `if` or `case` used as
    /// a value (`x = case y`) aligns its arms under the keyword.
    extra: usize,
}

impl Printer<'_> {
    // ----- source positions -----

    /// 0-based line of an offset.
    fn line(&self, offset: u32) -> u32 {
        (self.line_starts.partition_point(|&s| s <= offset) - 1) as u32
    }

    fn text(&self, span: Span) -> &str {
        &self.src[span.start as usize..span.end as usize]
    }

    fn line_text(&self, line: u32) -> &str {
        let start = self.line_starts[line as usize] as usize;
        let end = self
            .line_starts
            .get(line as usize + 1)
            .map_or(self.src.len(), |&e| e as usize);
        self.src[start..end].trim_end_matches(['\n', '\r'])
    }

    /// Whether any line strictly between `a` and `b` is blank.
    fn blank_between(&self, a: u32, b: u32) -> bool {
        (a + 1..b).any(|l| self.line_text(l).trim().is_empty())
    }

    /// Offset of the start of the closest line before `before` whose code
    /// starts with keyword `kw`.
    fn keyword_line_before(&self, before: u32, kw: &str) -> u32 {
        let mut l = self.line(before);
        loop {
            let t = self.line_text(l).trim_start();
            if let Some(rest) = t.strip_prefix(kw)
                && (rest.is_empty() || rest.starts_with([' ', '#', '\t']))
            {
                let start = self.line_starts[l as usize];
                let ws = self.line_text(l).len() - t.len();
                return start + ws as u32;
            }
            if l == 0 {
                return before;
            }
            l -= 1;
        }
    }

    // ----- output -----

    /// Whether a statement prints on one line (a `do ... end` block inside
    /// it doesn't), so a `{ ... }` around it can stay on one line too.
    fn prints_on_one_line(&mut self, s: &Expr) -> bool {
        let (len, cursor, next, heredocs, heredoc_end, error, indent, extra) = (
            self.out.len(),
            self.cursor,
            self.next_comment,
            self.pending_heredocs.clone(),
            self.heredoc_end,
            self.error.take(),
            self.indent,
            self.extra,
        );
        self.stmt(s);
        let one = !self.out[len..].contains('\n') && self.pending_heredocs.len() == heredocs.len();
        self.out.truncate(len);
        self.cursor = cursor;
        self.next_comment = next;
        self.pending_heredocs = heredocs;
        self.heredoc_end = heredoc_end;
        self.error = error;
        self.indent = indent;
        self.extra = extra;
        one
    }

    fn w(&mut self, s: &str) {
        self.out.push_str(s);
    }

    fn nl(&mut self) {
        self.out.push('\n');
        for body in std::mem::take(&mut self.pending_heredocs) {
            let text = self.text(body).to_string();
            self.out.push_str(&text);
            self.out.push('\n');
            self.heredoc_end = self.heredoc_end.max(body.end);
        }
    }

    fn write_indent(&mut self, level: usize) {
        for _ in 0..level * 2 + self.extra {
            self.out.push(' ');
        }
    }

    /// Current output column.
    fn column(&self) -> usize {
        self.out.len() - self.out.rfind('\n').map_or(0, |i| i + 1)
    }

    fn fail(&mut self, e: FmtError) {
        if self.error.is_none() {
            self.error = Some(e);
        }
    }

    // ----- comments -----

    /// Prints comments that start before `pos` on their own lines at the
    /// current indentation. `prev_line` tracks the last printed source line
    /// for blank-line handling.
    fn leading_comments(&mut self, pos: u32, prev_line: &mut Option<u32>) {
        while let Some(c) = self.comments.get(self.next_comment) {
            if c.span.start >= pos {
                break;
            }
            if c.span.start < self.cursor {
                let line = self.line(c.span.start) + 1;
                self.fail(FmtError::Comment { line });
                self.next_comment += 1;
                continue;
            }
            let cl = self.line(c.span.start);
            if let Some(pl) = *prev_line
                && cl > pl + 1
                && self.blank_between(pl, cl)
            {
                self.nl();
            }
            self.write_indent(self.indent);
            let text = self.text(c.span).to_string();
            self.w(&text);
            self.nl();
            *prev_line = Some(cl);
            self.cursor = c.span.end;
            self.next_comment += 1;
        }
    }

    /// Prints a comment that starts after `after` on the same source line.
    fn trailing_comment(&mut self, after: u32) {
        let line = self.line(after);
        if let Some(c) = self.comments.get(self.next_comment)
            && c.span.start >= after
            && self.line(c.span.start) == line
        {
            let text = self.text(c.span).to_string();
            self.w(" ");
            self.w(&text);
            self.cursor = c.span.end;
            self.next_comment += 1;
        }
    }

    /// Prints a comment on the same line as a block header (`def f # note`).
    fn header_comment(&mut self, header_start: u32, body_start: u32) {
        let line = self.line(header_start);
        if let Some(c) = self.comments.get(self.next_comment)
            && c.span.start < body_start
            && self.line(c.span.start) == line
        {
            let text = self.text(c.span).to_string();
            self.w(" ");
            self.w(&text);
            self.cursor = self.cursor.max(c.span.end);
            self.next_comment += 1;
        }
    }

    // ----- statements and bodies -----

    /// Prints statements at the current indentation; `close` is where the
    /// body ends (its closing keyword), so comments before it stay inside.
    fn stmts(&mut self, items: &[Expr], close: u32) {
        let mut prev_line: Option<u32> = None;
        for item in items {
            let start = with_annotations(item);
            self.leading_comments(start, &mut prev_line);
            let start_line = self.line(start);
            if let Some(pl) = prev_line
                && start_line > pl + 1
                && self.blank_between(pl, start_line)
            {
                self.nl();
            }
            self.write_indent(self.indent);
            self.heredoc_end = 0;
            self.stmt(item);
            self.cursor = self.cursor.max(item.span.end);
            self.trailing_comment(item.span.end);
            self.nl();
            let end = item.span.end.max(self.heredoc_end);
            prev_line = Some(self.line(end));
            self.cursor = self.cursor.max(end);
        }
        self.leading_comments(close, &mut prev_line);
    }

    /// A body indented one level, closed at `close`.
    fn body(&mut self, items: &[Expr], close: u32) {
        self.indent += 1;
        self.stmts(items, close);
        self.indent -= 1;
    }

    fn end_kw(&mut self) {
        self.write_indent(self.indent);
        self.w("end");
    }

    fn stmt(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::If {
                cond,
                then,
                suffix: true,
                ..
            } => {
                self.stmt(&then[0]);
                self.w(" if ");
                self.expr(cond);
            }
            ExprKind::Unless {
                cond,
                then,
                suffix: true,
                ..
            } => {
                self.stmt(&then[0]);
                self.w(" unless ");
                self.expr(cond);
            }
            ExprKind::Call {
                recv: None,
                name,
                args,
                block: None,
                style: CallStyle::Command,
                ..
            } if args.len() == 1 => {
                self.w(&name.text);
                self.w(" ");
                self.arg(&args[0]);
            }
            _ => self.expr(e),
        }
    }

    // ----- expressions -----

    fn expr(&mut self, e: &Expr) {
        let aligns = matches!(
            e.kind,
            ExprKind::If { suffix: false, .. }
                | ExprKind::Unless { suffix: false, .. }
                | ExprKind::CaseWhen { .. }
                | ExprKind::CaseIn { .. }
                | ExprKind::While { .. }
        );
        let col = self.column();
        let base = self.indent * 2 + self.extra;
        if aligns && col > base {
            let saved = self.extra;
            self.extra = col - self.indent * 2;
            self.expr_inner(e);
            self.extra = saved;
            return;
        }
        self.expr_inner(e);
    }

    fn expr_inner(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Nil => self.w("nil"),
            ExprKind::Bool(b) => self.w(if *b { "true" } else { "false" }),
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Char(_)
            | ExprKind::Str(_)
            | ExprKind::Symbol(_)
            | ExprKind::Regex { .. }
            | ExprKind::Magic(_) => {
                let t = self.text(e.span).to_string();
                self.w(&t);
                self.cursor = self.cursor.max(e.span.end);
            }
            ExprKind::Heredoc { body, .. } => {
                let t = self.text(e.span).to_string();
                self.w(&t);
                self.pending_heredocs.push(*body);
            }
            ExprKind::Array { elems, of } => {
                self.list(
                    "[",
                    "]",
                    elems.iter().map(Item::Expr).collect(),
                    e.span.start,
                    e.span.end,
                );
                if let Some(t) = of {
                    self.w(" of ");
                    self.ty(t);
                }
            }
            ExprKind::Hash { entries, of } => {
                if entries.is_empty() {
                    self.w("{}");
                } else {
                    self.list(
                        "{",
                        "}",
                        entries.iter().map(|(k, v)| Item::Pair(k, v)).collect(),
                        e.span.start,
                        e.span.end,
                    );
                }
                if let Some((k, v)) = of {
                    self.w(" of ");
                    self.ty(k);
                    self.w(" => ");
                    self.ty(v);
                }
            }
            ExprKind::Tuple(elems) => self.list(
                "{",
                "}",
                elems.iter().map(Item::Expr).collect(),
                e.span.start,
                e.span.end,
            ),
            ExprKind::Range {
                from,
                to,
                exclusive,
            } => {
                if let Some(f) = from {
                    self.expr(f);
                }
                self.w(if *exclusive { "..." } else { ".." });
                if let Some(t) = to {
                    self.expr(t);
                }
            }
            ExprKind::Ident(n) => self.w(n),
            ExprKind::Field(n) => {
                self.w("@");
                self.w(n);
            }
            ExprKind::OtherField { recv, name } => {
                if matches!(recv.kind, ExprKind::ImplicitObj) {
                    // `&.@field`: the `.` is part of `&.`.
                } else {
                    self.expr(recv);
                    self.chain_dot(recv, name.span.start);
                }
                self.w("@");
                self.w(&name.text);
            }
            ExprKind::Path(p) => self.w(&p.text()),
            ExprKind::SelfValue => self.w("self"),
            ExprKind::ImplicitObj => {}
            ExprKind::Call {
                recv,
                name,
                args,
                parens,
                block,
                style,
            } => {
                let mut list_end = block.as_ref().map_or(e.span.end, |b| b.span.start);
                if let Some(r) = recv
                    .as_ref()
                    .filter(|r| !matches!(r.kind, ExprKind::ImplicitObj))
                {
                    self.expr(r);
                    let is_path_ctor = matches!(r.kind, ExprKind::Path(_))
                        && name.text.starts_with(|c: char| c.is_ascii_uppercase());
                    if is_path_ctor {
                        self.w("::");
                    } else {
                        self.chain_dot(r, name.span.start);
                    }
                }
                self.w(&name.text);
                let needs_parens = *parens || !args.is_empty();
                if *style == CallStyle::Command
                    && recv.is_none()
                    && block.is_none()
                    && args.len() == 1
                {
                    self.w(" ");
                    self.arg(&args[0]);
                } else if needs_parens {
                    if list_end == 0 {
                        list_end = e.span.end;
                    }
                    self.list(
                        "(",
                        ")",
                        args.iter().map(Item::Arg).collect(),
                        name.span.end,
                        list_end,
                    );
                }
                if let Some(b) = block {
                    self.block(b);
                }
            }
            ExprKind::Index {
                recv,
                args,
                nilable,
            } => {
                self.expr(recv);
                self.list(
                    "[",
                    "]",
                    args.iter().map(Item::Arg).collect(),
                    recv.span.end,
                    e.span.end,
                );
                if *nilable {
                    self.w("?");
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                self.expr(lhs);
                self.w(" ");
                self.w(op.text());
                self.break_or_space(lhs.span.end, rhs.span.start);
                self.expr(rhs);
            }
            ExprKind::Unary { op, expr } => {
                self.w(op.text());
                self.expr(expr);
            }
            ExprKind::Ternary { cond, then, els } => {
                self.expr(cond);
                self.w(" ? ");
                self.expr(then);
                self.w(" : ");
                self.expr(els);
            }
            ExprKind::Assign { target, value } => {
                self.expr(target);
                self.w(" =");
                self.break_or_space(target.span.end, value.span.start);
                self.value(value);
            }
            ExprKind::OpAssign { target, op, value } => {
                self.expr(target);
                self.w(" ");
                self.w(op);
                self.w("=");
                self.break_or_space(target.span.end, value.span.start);
                self.value(value);
            }
            ExprKind::LocalDecl { name, ty, value } => {
                self.w(&name.text);
                self.w(" : ");
                self.ty(ty);
                self.w(" =");
                self.break_or_space(ty.span.end, value.span.start);
                self.expr(value);
            }
            ExprKind::MultiAssign { targets, values } => {
                for (i, t) in targets.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.expr(t);
                }
                self.w(" = ");
                for (i, v) in values.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.expr(v);
                }
            }
            ExprKind::If {
                cond,
                then,
                elsifs,
                els,
                suffix: false,
            } => {
                self.w("if ");
                self.expr(cond);
                let mut parts: Vec<(&str, Option<&Expr>, &Vec<Expr>)> =
                    vec![("if", Some(&**cond), then)];
                for (c, b) in elsifs {
                    parts.push(("elsif", Some(c), b));
                }
                if let Some(b) = els {
                    parts.push(("else", None, b));
                }
                self.branches(e, &parts);
            }
            ExprKind::Unless {
                cond,
                then,
                els,
                suffix: false,
            } => {
                self.w("unless ");
                self.expr(cond);
                let mut parts: Vec<(&str, Option<&Expr>, &Vec<Expr>)> =
                    vec![("unless", Some(&**cond), then)];
                if let Some(b) = els {
                    parts.push(("else", None, b));
                }
                self.branches(e, &parts);
            }
            ExprKind::If { .. } | ExprKind::Unless { .. } => self.stmt(e),
            ExprKind::While { cond, body, until } => {
                self.w(if *until { "until " } else { "while " });
                self.expr(cond);
                self.header_comment(
                    e.span.start,
                    body.first().map_or(e.span.end, |s| s.span.start),
                );
                self.nl();
                self.body(body, e.span.end - 3);
                self.end_kw();
            }
            ExprKind::CaseWhen {
                subject,
                whens,
                els,
            } => {
                self.w("case");
                if let Some(s) = subject {
                    self.w(" ");
                    self.expr(s);
                }
                self.nl();
                for (i, w) in whens.iter().enumerate() {
                    let next = whens.get(i + 1).map(|n| n.span.start);
                    let close = self.arm_close(next, els.as_deref(), e.span.end);
                    let mut prev = None;
                    self.leading_comments(w.span.start, &mut prev);
                    self.write_indent(self.indent);
                    self.w("when ");
                    for (j, v) in w.values.iter().enumerate() {
                        if j > 0 {
                            self.w(", ");
                        }
                        if let ExprKind::Call { recv: Some(r), .. } = &v.kind
                            && matches!(r.kind, ExprKind::ImplicitObj)
                        {
                            self.w(".");
                        }
                        self.expr(v);
                    }
                    self.arm(&w.body, w.then_form, w.span.start, close);
                }
                self.else_part(els.as_deref(), e.span.end);
                self.end_kw();
            }
            ExprKind::CaseIn { subject, arms, els } => {
                self.w("case ");
                self.expr(subject);
                self.nl();
                for (i, a) in arms.iter().enumerate() {
                    let next = arms.get(i + 1).map(|n| n.span.start);
                    let close = self.arm_close(next, els.as_deref(), e.span.end);
                    let mut prev = None;
                    self.leading_comments(a.span.start, &mut prev);
                    self.write_indent(self.indent);
                    self.w("in ");
                    for (j, p) in a.patterns.iter().enumerate() {
                        if j > 0 {
                            self.w(", ");
                        }
                        self.pattern(p);
                    }
                    if let Some(g) = &a.guard {
                        self.w(" if ");
                        self.expr(g);
                    }
                    self.arm(&a.body, a.then_form, a.span.start, close);
                }
                self.else_part(els.as_deref(), e.span.end);
                self.end_kw();
            }
            ExprKind::Return(v) => self.keyword_value("return", v),
            ExprKind::Next(v) => self.keyword_value("next", v),
            ExprKind::Break(v) => self.keyword_value("break", v),
            ExprKind::Yield { args, parens } => {
                self.w("yield");
                if *parens {
                    self.list(
                        "(",
                        ")",
                        args.iter().map(Item::Arg).collect(),
                        e.span.start,
                        e.span.end,
                    );
                } else if let Some(a) = args.first() {
                    self.w(" ");
                    self.arg(a);
                }
            }
            ExprKind::Super(args) => {
                self.w("super");
                self.list(
                    "(",
                    ")",
                    args.iter().map(Item::Arg).collect(),
                    e.span.start,
                    e.span.end,
                );
            }
            ExprKind::Try(inner) => {
                self.w("try ");
                self.expr(inner);
            }
            ExprKind::Unsafe(body) => {
                self.w("unsafe do");
                self.header_comment(
                    e.span.start,
                    body.first().map_or(e.span.end, |s| s.span.start),
                );
                self.nl();
                self.body(body, e.span.end - 3);
                self.end_kw();
            }
            ExprKind::Proc {
                params,
                ret,
                body,
                brace,
            } => {
                self.w("->");
                if !params.is_empty() {
                    self.w("(");
                    for (i, p) in params.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        self.param(p);
                    }
                    self.w(")");
                }
                if let Some(r) = ret {
                    self.w(" : ");
                    self.ty(r);
                }
                if *brace {
                    let one_line = self.line(e.span.start) == self.line(e.span.end)
                        && body.len() <= 1
                        && body.first().is_none_or(|s| self.prints_on_one_line(s));
                    if params.is_empty() && ret.is_none() {
                        self.w("{");
                    } else {
                        self.w(" {");
                    }
                    if one_line {
                        if let Some(s) = body.first() {
                            self.w(" ");
                            self.stmt(s);
                            self.w(" ");
                        }
                        self.w("}");
                    } else {
                        self.nl();
                        self.body(body, e.span.end - 1);
                        self.write_indent(self.indent);
                        self.w("}");
                    }
                } else {
                    self.w(" do");
                    self.nl();
                    self.body(body, e.span.end - 3);
                    self.end_kw();
                }
            }
            ExprKind::Paren(inner) => {
                self.w("(");
                self.expr(inner);
                self.w(")");
            }
            ExprKind::Require { path_span, .. } => {
                self.w("require ");
                let t = self.text(*path_span).to_string();
                self.w(&t);
            }
            ExprKind::Def(d) => self.def(d, e),
            ExprKind::TypeDecl(t) => {
                self.annotations(&t.annotations);
                if t.private {
                    self.w("private ");
                }
                if t.is_abstract {
                    self.w("abstract ");
                }
                self.w(t.keyword.text());
                self.w(" ");
                self.w(&t.name.text);
                self.type_params(&t.params);
                if let Some(p) = &t.parent {
                    self.w(" < ");
                    self.ty(p);
                }
                self.header_comment(
                    t.name.span.start,
                    t.body.first().map_or(e.span.end, |s| s.span.start),
                );
                self.nl();
                self.body(&t.body, e.span.end - 3);
                self.end_kw();
            }
            ExprKind::Enum(en) => {
                self.annotations(&en.annotations);
                if en.private {
                    self.w("private ");
                }
                self.w("enum ");
                self.w(&en.name.text);
                if let Some(b) = &en.base {
                    self.w(" : ");
                    self.ty(b);
                }
                self.header_comment(
                    en.name.span.start,
                    en.body.first().map_or(e.span.end, |s| s.span.start),
                );
                self.nl();
                self.body(&en.body, e.span.end - 3);
                self.end_kw();
            }
            ExprKind::EnumMember(m) => {
                self.w(&m.name.text);
                if let Some(fields) = &m.fields {
                    self.w("(");
                    for (i, p) in fields.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        self.param(p);
                    }
                    self.w(")");
                }
                if let Some(v) = &m.value {
                    self.w(" = ");
                    self.expr(v);
                }
            }
            ExprKind::FieldDecl(f) => {
                self.annotations(&f.annotations);
                if f.private_drop {
                    self.w("private(drop) ");
                }
                match f.accessor {
                    Some(k) => {
                        self.w(k.text());
                        self.w(" ");
                    }
                    None => self.w("@"),
                }
                self.w(&f.name.text);
                self.w(" : ");
                self.ty(&f.ty);
                if let Some(d) = &f.default {
                    self.w(" = ");
                    self.expr(d);
                }
            }
            ExprKind::Include(t) => {
                self.w("include ");
                self.ty(t);
            }
            ExprKind::Contract(c) => {
                if c.dev {
                    self.w("dev ");
                }
                self.w(c.kind.text());
                self.w(" ");
                self.expr(&c.cond);
                if let Some(m) = &c.message {
                    self.w(", ");
                    self.expr(m);
                }
            }
            ExprKind::Delegate { methods, to } => {
                self.w("delegate ");
                for m in methods {
                    self.w(&m.text);
                    self.w(", ");
                }
                self.w("to: ");
                self.expr(to);
            }
            ExprKind::PrivateNew { drop } => self.w(if *drop {
                "private(drop) new"
            } else {
                "private new"
            }),
            ExprKind::PrivateConst(inner) => {
                self.w("private ");
                self.expr(inner);
            }
            ExprKind::Test {
                kind,
                name_span,
                params,
                body,
                ..
            } => {
                self.w(kind.keyword());
                self.w(" ");
                let t = self.text(*name_span).to_string();
                self.w(&t);
                self.w(" do");
                if !params.is_empty() {
                    self.w(" |");
                    for (i, p) in params.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        self.w(&p.name.text);
                        if let Some(ty) = &p.ty {
                            self.w(" : ");
                            self.ty(ty);
                        }
                    }
                    self.w("|");
                }
                self.header_comment(
                    name_span.start,
                    body.first().map_or(e.span.end, |s| s.span.start),
                );
                self.nl();
                self.body(body, e.span.end - 3);
                self.end_kw();
            }
            ExprKind::Alias { name, ty, private } => {
                if *private {
                    self.w("private ");
                }
                self.w("alias ");
                self.w(&name.text);
                self.w(" = ");
                self.ty(ty);
            }
            ExprKind::Lib {
                annotations,
                name,
                funs,
                items,
            } => {
                self.annotations(annotations);
                self.w("lib ");
                self.w(&name.text);
                self.nl();
                self.indent += 1;
                let mut prev = None;
                // Functions, structs and aliases, in source order.
                let mut order: Vec<(u32, bool, usize)> = funs
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        let start = f
                            .annotations
                            .first()
                            .map_or(f.name.span.start, |a| a.span.start);
                        (start, true, i)
                    })
                    .collect();
                order.extend(
                    items
                        .iter()
                        .enumerate()
                        .map(|(i, it)| (it.span.start, false, i)),
                );
                order.sort();
                for (start, is_fun, i) in order {
                    self.leading_comments(start, &mut prev);
                    // Keep one blank line where the source has some.
                    let line = self.line(start);
                    if let Some(pl) = prev
                        && line > pl + 1
                        && self.blank_between(pl, line)
                    {
                        self.nl();
                    }
                    self.write_indent(self.indent);
                    if !is_fun {
                        let it = &items[i];
                        match &it.kind {
                            ExprKind::TypeDecl(d) => {
                                self.w("struct ");
                                self.w(&d.name.text);
                                self.nl();
                                self.indent += 1;
                                let mut fprev = None;
                                for f in &d.body {
                                    let ExprKind::FieldDecl(fd) = &f.kind else {
                                        continue;
                                    };
                                    self.leading_comments(f.span.start, &mut fprev);
                                    self.write_indent(self.indent);
                                    self.w(&fd.name.text);
                                    self.w(" : ");
                                    self.ty(&fd.ty);
                                    self.cursor = self.cursor.max(f.span.end);
                                    self.trailing_comment(f.span.end);
                                    self.nl();
                                    fprev = Some(self.line(f.span.end));
                                }
                                self.leading_comments(it.span.end - 3, &mut fprev);
                                self.indent -= 1;
                                self.end_kw();
                                self.nl();
                            }
                            _ => {
                                self.stmt(it);
                                self.trailing_comment(it.span.end);
                                self.nl();
                            }
                        }
                        self.cursor = self.cursor.max(it.span.end);
                        prev = Some(self.line(it.span.end));
                        continue;
                    }
                    let f = &funs[i];
                    self.annotations(&f.annotations);
                    self.w("fun ");
                    self.w(&f.name.text);
                    if let Some(c) = &f.c_name {
                        self.w(" = ");
                        self.w(&c.text);
                    }
                    if !f.params.is_empty() || f.variadic {
                        self.w("(");
                        for (i, (n, t)) in f.params.iter().enumerate() {
                            if i > 0 {
                                self.w(", ");
                            }
                            if let Some(n) = n {
                                self.w(&n.text);
                                self.w(" : ");
                            }
                            self.ty(t);
                        }
                        if f.variadic {
                            if !f.params.is_empty() {
                                self.w(", ");
                            }
                            self.w("...");
                        }
                        self.w(")");
                    }
                    if let Some(r) = &f.ret {
                        self.w(" : ");
                        self.ty(r);
                    }
                    let end = f.ret.as_ref().map_or(f.name.span.end, |r| r.span.end);
                    self.cursor = self.cursor.max(end);
                    self.trailing_comment(end);
                    self.nl();
                    prev = Some(self.line(end));
                }
                self.leading_comments(e.span.end - 3, &mut prev);
                self.indent -= 1;
                self.end_kw();
            }
            ExprKind::Error => self.fail(FmtError::Changed),
        }
    }

    /// The value of an assignment: a command-free expression.
    fn value(&mut self, e: &Expr) {
        self.expr(e);
    }

    /// After a binary operator or `=`: a space, or a line break when the
    /// source breaks there.
    fn break_or_space(&mut self, lhs_end: u32, rhs_start: u32) {
        if self.line(rhs_start) > self.line(lhs_end) {
            self.trailing_comment(lhs_end);
            self.nl();
            self.write_indent(self.indent + 1);
        } else {
            self.w(" ");
        }
    }

    /// `.` in a method chain, on a new line if the source breaks there.
    fn chain_dot(&mut self, recv: &Expr, name_start: u32) {
        if self.line(name_start) > self.line(recv.span.end) {
            self.trailing_comment(recv.span.end);
            self.nl();
            self.write_indent(self.indent + 1);
        }
        self.w(".");
    }

    fn keyword_value(&mut self, kw: &str, v: &Option<Box<Expr>>) {
        self.w(kw);
        if let Some(v) = v {
            self.w(" ");
            self.expr(v);
        }
    }

    /// The bodies of `if`/`elsif`/`else` (or `unless`/`else`).
    fn branches(&mut self, e: &Expr, parts: &[(&str, Option<&Expr>, &Vec<Expr>)]) {
        for (i, (kw, cond, body)) in parts.iter().enumerate() {
            if i > 0 {
                self.write_indent(self.indent);
                self.w(kw);
                if let Some(c) = cond {
                    self.w(" ");
                    self.expr(c);
                }
            }
            let header = match cond {
                Some(c) => c.span.start,
                None => self.keyword_line_before(
                    body.first().map_or(e.span.end - 3, |s| s.span.start),
                    "else",
                ),
            };
            self.header_comment(header, body.first().map_or(e.span.end, |s| s.span.start));
            self.nl();
            let close = match parts.get(i + 1) {
                Some((_, Some(c), _)) => self.keyword_line_before(c.span.start, "elsif"),
                Some((_, None, b)) => self.keyword_line_before(
                    b.first().map_or(e.span.end - 3, |s| s.span.start),
                    "else",
                ),
                None => e.span.end - 3,
            };
            self.body(body, close);
        }
        self.end_kw();
    }

    /// Where a `when`/`in` arm's body ends.
    fn arm_close(&self, next_arm: Option<u32>, els: Option<&[Expr]>, case_end: u32) -> u32 {
        match next_arm {
            Some(n) => n,
            None => match els {
                Some(b) => self
                    .keyword_line_before(b.first().map_or(case_end - 3, |s| s.span.start), "else"),
                None => case_end - 3,
            },
        }
    }

    fn arm(&mut self, body: &[Expr], then_form: bool, start: u32, close: u32) {
        if then_form {
            self.w(" then ");
            self.stmt(&body[0]);
            self.cursor = self.cursor.max(body[0].span.end);
            self.trailing_comment(body[0].span.end);
            self.nl();
        } else {
            self.header_comment(start, body.first().map_or(close, |s| s.span.start));
            self.nl();
            self.body(body, close);
        }
    }

    fn else_part(&mut self, els: Option<&[Expr]>, case_end: u32) {
        if let Some(b) = els {
            let kw =
                self.keyword_line_before(b.first().map_or(case_end - 3, |s| s.span.start), "else");
            let mut prev = None;
            self.leading_comments(kw, &mut prev);
            self.write_indent(self.indent);
            self.w("else");
            self.header_comment(kw, b.first().map_or(case_end, |s| s.span.start));
            self.nl();
            self.body(b, case_end - 3);
        } else {
            let mut prev = None;
            self.leading_comments(case_end - 3, &mut prev);
        }
    }

    fn block(&mut self, b: &Block) {
        let one_line = b.brace
            && self.line(b.span.start) == self.line(b.span.end)
            && b.body.len() <= 1
            && b.body.first().is_none_or(|s| self.prints_on_one_line(s));
        self.w(if b.brace { " {" } else { " do" });
        if !b.params.is_empty() {
            self.w(" |");
            for (i, p) in b.params.iter().enumerate() {
                if i > 0 {
                    self.w(", ");
                }
                if p.mutable {
                    self.w("mut ");
                }
                self.w(&p.name.text);
            }
            self.w("|");
        }
        if one_line {
            if let Some(s) = b.body.first() {
                self.w(" ");
                self.stmt(s);
            }
            self.w(" }");
            self.cursor = self.cursor.max(b.span.end);
            return;
        }
        self.header_comment(
            b.span.start,
            b.body.first().map_or(b.span.end, |s| s.span.start),
        );
        self.nl();
        let close = if b.brace {
            b.span.end - 1
        } else {
            b.span.end - 3
        };
        self.body(&b.body, close);
        self.write_indent(self.indent);
        self.w(if b.brace { "}" } else { "end" });
        self.cursor = self.cursor.max(b.span.end);
    }

    // ----- lists -----

    /// A bracketed list. Elements go one per line (with a trailing comma)
    /// when any element starts on a different line than `open_at`.
    fn list(&mut self, open: &str, close: &str, items: Vec<Item<'_>>, open_at: u32, end: u32) {
        let multiline = items
            .iter()
            .any(|i| self.line(i.span().start) != self.line(open_at));
        self.w(open);
        if !multiline {
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    self.w(", ");
                }
                self.item(item);
            }
            self.w(close);
            return;
        }
        self.nl();
        self.indent += 1;
        let mut prev = None;
        for item in &items {
            self.leading_comments(item.span().start, &mut prev);
            let l = self.line(item.span().start);
            if let Some(pl) = prev
                && l > pl + 1
                && self.blank_between(pl, l)
            {
                self.nl();
            }
            self.write_indent(self.indent);
            self.item(item);
            self.w(",");
            self.cursor = self.cursor.max(item.span().end);
            self.trailing_comment(item.span().end);
            self.nl();
            prev = Some(self.line(item.span().end));
        }
        self.leading_comments(end.saturating_sub(close.len() as u32), &mut prev);
        self.indent -= 1;
        self.write_indent(self.indent);
        self.w(close);
    }

    fn item(&mut self, item: &Item<'_>) {
        match item {
            Item::Expr(e) => self.expr(e),
            Item::Arg(a) => self.arg(a),
            Item::Pair(k, v) => {
                self.expr(k);
                self.w(" => ");
                self.expr(v);
            }
        }
    }

    fn arg(&mut self, a: &Arg) {
        match a {
            Arg::Pos(e) => self.expr(e),
            Arg::Named(n, e) => {
                self.w(&n.text);
                self.w(": ");
                self.expr(e);
            }
            Arg::Splat(e) => {
                self.w("*");
                self.expr(e);
            }
            Arg::Mut(e) => {
                self.w("mut ");
                self.expr(e);
            }
            Arg::Type(t) => self.ty(t),
            Arg::ShortBlock(e) => {
                self.w("&.");
                self.expr(e);
            }
            Arg::BlockPass(e) => {
                self.w("&");
                self.expr(e);
            }
        }
    }

    // ----- declarations -----

    fn annotations(&mut self, anns: &[Annotation]) {
        for a in anns {
            self.w("@[");
            self.w(&a.path.text());
            if let Some(args) = &a.args {
                self.w("(");
                for (i, x) in args.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.arg(x);
                }
                self.w(")");
            }
            self.w("]");
            self.cursor = self.cursor.max(a.span.end);
            self.trailing_comment(a.span.end);
            self.nl();
            self.write_indent(self.indent);
        }
    }

    fn def(&mut self, d: &Def, e: &Expr) {
        self.annotations(&d.annotations);
        if d.private_drop {
            self.w("private(drop) ");
        } else if d.private {
            self.w("private ");
        }
        if d.is_abstract {
            self.w("abstract ");
        }
        if d.is_override {
            self.w("override ");
        }
        self.w("def ");
        if d.class_method {
            self.w("self.");
        }
        self.w(&d.name.text);
        if !d.params.is_empty() || d.block_param.is_some() {
            let multiline = d
                .params
                .iter()
                .map(|p| p.span)
                .chain(d.block_param.iter().map(|b| b.span))
                .any(|s| self.line(s.start) != self.line(d.name.span.start));
            self.w("(");
            if multiline {
                self.nl();
                self.indent += 1;
            }
            let mut n = 0;
            for p in &d.params {
                if multiline {
                    self.write_indent(self.indent);
                } else if n > 0 {
                    self.w(", ");
                }
                self.param(p);
                n += 1;
                if multiline {
                    self.w(",");
                    self.nl();
                }
            }
            if let Some(b) = &d.block_param {
                if multiline {
                    self.write_indent(self.indent);
                } else if n > 0 {
                    self.w(", ");
                }
                self.w("&");
                if let Some(name) = &b.name {
                    self.w(&name.text);
                }
                if let Some(t) = &b.ty {
                    self.w(" : ");
                    self.ty(t);
                }
                if multiline {
                    self.w(",");
                    self.nl();
                }
            }
            if multiline {
                self.indent -= 1;
                self.write_indent(self.indent);
            }
            self.w(")");
        }
        if let Some(r) = &d.ret {
            self.w(" : ");
            self.ty(r);
        }
        if !d.forall.is_empty() {
            self.w(" forall ");
            for (i, tp) in d.forall.iter().enumerate() {
                if i > 0 {
                    self.w(", ");
                }
                self.type_param(tp);
            }
        }
        if d.is_abstract {
            // Its clauses, indented on the lines after the signature.
            self.indent += 1;
            for c in &d.contracts {
                self.nl();
                self.write_indent(self.indent);
                self.expr(c);
                self.cursor = self.cursor.max(c.span.end);
                self.trailing_comment(c.span.end);
            }
            self.indent -= 1;
            return;
        }
        if d.one_line {
            self.w(" =");
            let body = &d.body[0];
            let header_end = d.ret.as_ref().map_or(d.name.span.end, |r| r.span.end);
            self.break_or_space(header_end, body.span.start);
            self.expr(body);
            return;
        }
        let items: Vec<Expr> = d.contracts.iter().chain(&d.body).cloned().collect();
        self.header_comment(
            d.name.span.start,
            items.first().map_or(e.span.end, |s| s.span.start),
        );
        self.nl();
        self.body(&items, e.span.end - 3);
        self.end_kw();
    }

    fn param(&mut self, p: &Param) {
        match p.mode {
            Mode::Mut => self.w("mut "),
            Mode::Own => self.w("own "),
            Mode::Borrow => {}
        }
        if p.splat {
            self.w("*");
        }
        self.w(&p.name.text);
        if let Some(t) = &p.ty {
            self.w(" : ");
            self.ty(t);
        }
        if let Some(d) = &p.default {
            self.w(" = ");
            self.expr(d);
        }
    }

    fn type_params(&mut self, params: &[TypeParam]) {
        if params.is_empty() {
            return;
        }
        self.w("(");
        for (i, tp) in params.iter().enumerate() {
            if i > 0 {
                self.w(", ");
            }
            self.type_param(tp);
        }
        self.w(")");
    }

    fn type_param(&mut self, tp: &TypeParam) {
        self.w(&tp.name.text);
        for (i, c) in tp.constraints.iter().enumerate() {
            self.w(if i == 0 { " : " } else { " & " });
            self.ty(c);
        }
    }

    fn pattern(&mut self, p: &Pattern) {
        match &p.kind {
            PatternKind::Wildcard => self.w("_"),
            PatternKind::Bind(n) => self.w(&n.text),
            PatternKind::Literal(_) => {
                let t = self.text(p.span).to_string();
                self.w(&t);
            }
            PatternKind::Path(path) => self.w(&path.text()),
            PatternKind::Destructure { path, fields } => {
                self.w(&path.text());
                self.w("(");
                for (i, (label, f)) in fields.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    if let Some(l) = label {
                        self.w(&l.text);
                        self.w(": ");
                    }
                    self.pattern(f);
                }
                self.w(")");
            }
            PatternKind::Tuple(ps) => {
                self.w("{");
                for (i, f) in ps.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.pattern(f);
                }
                self.w("}");
            }
        }
    }

    // ----- types -----

    fn ty(&mut self, t: &Type) {
        match &t.kind {
            TypeKind::Named { path, args } => {
                self.w(&path.text());
                if !args.is_empty() {
                    self.w("(");
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        self.ty(a);
                    }
                    self.w(")");
                }
            }
            TypeKind::Union(members) => {
                for (i, m) in members.iter().enumerate() {
                    if i > 0 {
                        self.w(" | ");
                    }
                    // `(A -> B) | Nil`: without the parentheses the proc
                    // would return the rest of the union.
                    self.ty_grouped(m, matches!(m.kind, TypeKind::Proc { .. }));
                }
            }
            TypeKind::Nilable(inner) => {
                // `(A -> B)?` and `(A | B)?` keep their parentheses.
                self.ty_grouped(
                    inner,
                    matches!(inner.kind, TypeKind::Proc { .. } | TypeKind::Union(_)),
                );
                self.w("?");
            }
            TypeKind::Pointer(inner) => {
                self.ty_grouped(
                    inner,
                    matches!(inner.kind, TypeKind::Proc { .. } | TypeKind::Union(_)),
                );
                self.w("*");
            }
            TypeKind::Tuple(members) => {
                self.w("{");
                for (i, m) in members.iter().enumerate() {
                    if i > 0 {
                        self.w(", ");
                    }
                    self.ty(m);
                }
                self.w("}");
            }
            TypeKind::Proc { params, muts, ret } => {
                let single = params.len() == 1
                    && !matches!(params[0].kind, TypeKind::Union(_) | TypeKind::Proc { .. });
                if single {
                    if muts[0] {
                        self.w("mut ");
                    }
                    self.ty(&params[0]);
                } else {
                    self.w("(");
                    for (i, p) in params.iter().enumerate() {
                        if i > 0 {
                            self.w(", ");
                        }
                        if muts[i] {
                            self.w("mut ");
                        }
                        self.ty(p);
                    }
                    self.w(")");
                }
                self.w(" ->");
                if let Some(r) = ret {
                    self.w(" ");
                    self.ty(r);
                }
            }
            TypeKind::SelfType => self.w("self"),
            TypeKind::Int(text) => self.w(text),
        }
    }

    /// A type, in parentheses when `grouped`.
    fn ty_grouped(&mut self, t: &Type, grouped: bool) {
        if grouped {
            self.w("(");
        }
        self.ty(t);
        if grouped {
            self.w(")");
        }
    }
}

enum Item<'a> {
    Expr(&'a Expr),
    Arg(&'a Arg),
    Pair(&'a Expr, &'a Expr),
}

impl Item<'_> {
    fn span(&self) -> Span {
        match self {
            Item::Expr(e) => e.span,
            Item::Arg(a) => a.span(),
            Item::Pair(k, v) => Span::new(k.span.file, k.span.start as usize, v.span.end as usize),
        }
    }
}

/// Where a statement starts, counting the annotations above a declaration
/// (its span starts after them), so a comment after an annotation stays on
/// its line.
fn with_annotations(e: &Expr) -> u32 {
    let anns = match &e.kind {
        ExprKind::Def(d) => &d.annotations,
        ExprKind::TypeDecl(t) => &t.annotations,
        ExprKind::Enum(en) => &en.annotations,
        ExprKind::FieldDecl(f) => &f.annotations,
        ExprKind::Lib { annotations, .. } => annotations,
        _ => return e.span.start,
    };
    anns.first()
        .map_or(e.span.start, |a| a.span.start.min(e.span.start))
}
