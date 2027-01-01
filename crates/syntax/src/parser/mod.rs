//! Recursive-descent parser. See GRAMMAR.md.
//!
//! Error handling: a hard syntax error (E0101, E0106, ...) stops parsing the
//! file, so a file reports at most one of them and never a cascade. Errors the
//! parser can step over without guessing (missing parentheses, other languages'
//! syntax, a missing space before `:`) are recorded and parsing continues.

mod decl;
mod expr;
mod types;

use crate::ast::*;
use crate::lexer::{self, LexPart, Tok, Token};
use rain_diagnostics::codes::{E0101, E0106};
use rain_diagnostics::{Diagnostic, FileId, Span};

/// The result of parsing one file.
pub struct Parsed {
    /// The syntax tree; partial if parsing stopped at an error.
    pub file: File,
    /// Lexical and syntax errors, in source order.
    pub errors: Vec<Diagnostic>,
    /// The tree covers the whole file: no hard syntax or lexical error
    /// stopped parsing, and no construct was replaced by an error node.
    /// Errors such as missing parentheses (E0107) leave the tree complete.
    pub complete: bool,
}

/// Parses a file.
pub fn parse(file: FileId, src: &str) -> Parsed {
    let lexed = lexer::lex(file, src);
    let lex_errors = lexed.errors;
    let mut p = Parser::new(file, lexed.tokens);
    p.src = src.to_string();
    let items = p.file_items();
    let file_ast = File {
        items,
        comments: lexed.comments,
    };
    let complete = lex_errors.is_empty() && p.fatal_at.is_none() && !p.hole;
    let mut errors = lex_errors;
    let first_lex_error = errors.iter().filter_map(|d| d.span).map(|s| s.start).min();
    for d in p.errors {
        // A hard error after an unterminated string or similar is a consequence of it.
        let consequence = p.fatal_at == d.span.map(|s| s.start)
            && first_lex_error.is_some_and(|l| d.span.is_some_and(|s| s.start >= l));
        if !consequence {
            errors.push(d);
        }
    }
    errors.sort_by_key(|d| d.span.map(|s| (s.start, s.end)));
    Parsed {
        file: file_ast,
        errors,
        complete,
    }
}

/// Parses generated source (a derive's methods) as if all of it were at
/// `at`: every node's span is `at`, so errors in it point at what asked
/// for it (the `@[Derive(...)]` annotation). `at` must not be empty.
pub fn parse_at(src: &str, at: rain_diagnostics::Span) -> Parsed {
    fn respan(tokens: &mut [lexer::Token], at: rain_diagnostics::Span) {
        for t in tokens {
            t.span = at;
            let parts = match &mut t.tok {
                Tok::Str(parts) => Some(parts),
                Tok::Heredoc { parts, body } => {
                    *body = at;
                    Some(parts)
                }
                _ => None,
            };
            for part in parts.into_iter().flatten() {
                if let lexer::LexPart::Interp(inner) = part {
                    respan(inner, at);
                }
            }
        }
    }
    let mut lexed = lexer::lex(at.file, src);
    respan(&mut lexed.tokens, at);
    for c in &mut lexed.comments {
        c.span = at;
    }
    let mut p = Parser::new(at.file, lexed.tokens);
    let items = p.file_items();
    let mut errors = lexed.errors;
    errors.extend(p.errors);
    let complete = errors.is_empty() && p.fatal_at.is_none();
    Parsed {
        file: File {
            items,
            comments: lexed.comments,
        },
        errors,
        complete,
    }
}

/// Parses generated source (a template turned into Rain), giving each token
/// the span `map` chooses for its byte range in `src`: positions in the file
/// the source was generated from, so errors point there.
pub fn parse_mapped(src: &str, map: &dyn Fn(u32, u32) -> rain_diagnostics::Span) -> Parsed {
    fn respan(tokens: &mut [lexer::Token], map: &dyn Fn(u32, u32) -> rain_diagnostics::Span) {
        for t in tokens {
            t.span = map(t.span.start, t.span.end);
            let parts = match &mut t.tok {
                Tok::Str(parts) => Some(parts),
                Tok::Heredoc { parts, body } => {
                    *body = map(body.start, body.end);
                    Some(parts)
                }
                _ => None,
            };
            for part in parts.into_iter().flatten() {
                if let lexer::LexPart::Interp(inner) = part {
                    respan(inner, map);
                }
            }
        }
    }
    let first = map(0, 0);
    let mut lexed = lexer::lex(first.file, src);
    respan(&mut lexed.tokens, map);
    for c in &mut lexed.comments {
        c.span = map(c.span.start, c.span.end);
    }
    let mut errors = lexed.errors;
    for e in &mut errors {
        if let Some(sp) = e.span {
            e.span = Some(map(sp.start, sp.end));
        }
    }
    let mut p = Parser::new(first.file, lexed.tokens);
    let items = p.file_items();
    errors.extend(p.errors);
    let complete = errors.is_empty() && p.fatal_at.is_none();
    Parsed {
        file: File {
            items,
            comments: lexed.comments,
        },
        errors,
        complete,
    }
}

/// Parses a single expression, for tests and tools.
pub fn parse_expr(file: FileId, src: &str) -> Result<Expr, Vec<Diagnostic>> {
    let lexed = lexer::lex(file, src);
    if !lexed.errors.is_empty() {
        return Err(lexed.errors);
    }
    let mut p = Parser::new(file, lexed.tokens);
    let result = (|| {
        p.skip_newlines();
        let e = p.expr()?;
        p.skip_newlines();
        if !matches!(p.peek().tok, Tok::Eof) {
            return Err(p.unexpected("the end of the expression"));
        }
        Ok(e)
    })();
    match result {
        Ok(e) if p.errors.is_empty() => Ok(e),
        _ => Err(p.errors),
    }
}

/// Deepest nesting of expressions, types or patterns the parser accepts.
pub const MAX_NESTING: u32 = 64;

/// A hard syntax error was recorded; unwind to the top.
#[derive(Debug)]
pub(crate) struct Abort;

pub(crate) type PResult<T> = Result<T, Abort>;

/// Where a body is being parsed; decides which declarations are allowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ctx {
    /// Top level of a file.
    File,
    /// Inside a `struct`, `class` or `module`.
    Type,
    /// Inside an `enum`.
    Enum,
    /// Inside a method, block or control-flow body.
    Code,
}

pub(crate) struct Parser {
    pub(crate) file: FileId,
    pub(crate) toks: Vec<Token>,
    pub(crate) pos: usize,
    pub(crate) errors: Vec<Diagnostic>,
    /// While positive, errors are not recorded (speculative parsing).
    pub(crate) quiet: u32,
    /// An error node stands in for a construct (`ExprKind::Error`).
    pub(crate) hole: bool,
    /// Start offset of the hard error that stopped parsing.
    pub(crate) fatal_at: Option<u32>,
    /// Local variable scopes; `true` marks a method boundary.
    pub(crate) scopes: Vec<(Vec<String>, bool)>,
    /// Token index where the current statement's expression starts; a
    /// command call (no parentheses) is only allowed there.
    pub(crate) stmt_start: Option<usize>,
    /// While parsing a command call's argument, `do` blocks belong to the
    /// command, not to calls inside the argument (`puts x do ... end`).
    pub(crate) no_do: bool,
    /// A top-level statement other than `require` has been seen.
    pub(crate) seen_code: bool,
    /// Current nesting depth of expressions, types and patterns.
    pub(crate) depth: u32,
    /// The source text, when the tokens' spans index it: a contract
    /// clause keeps its condition as written.
    pub(crate) src: String,
}

impl Parser {
    pub(crate) fn new(file: FileId, toks: Vec<Token>) -> Parser {
        Parser {
            file,
            toks,
            pos: 0,
            errors: Vec::new(),
            quiet: 0,
            hole: false,
            fatal_at: None,
            scopes: vec![(Vec::new(), true)],
            stmt_start: None,
            no_do: false,
            seen_code: false,
            depth: 0,
            src: String::new(),
        }
    }

    // ----- token access -----

    pub(crate) fn peek(&self) -> &Token {
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }

    pub(crate) fn peek_at(&self, n: usize) -> &Token {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)]
    }

    pub(crate) fn bump(&mut self) -> Token {
        let t = self.peek().clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }

    pub(crate) fn at_op(&self, op: &str) -> bool {
        self.peek().is_op(op)
    }

    pub(crate) fn at_kw(&self, kw: &str) -> bool {
        self.peek().is_kw(kw)
    }

    pub(crate) fn at_ident(&self, name: &str) -> bool {
        matches!(&self.peek().tok, Tok::Ident(s) if s == name)
    }

    pub(crate) fn eat_op(&mut self, op: &str) -> bool {
        if self.at_op(op) {
            self.bump();
            true
        } else {
            false
        }
    }

    pub(crate) fn eat_kw(&mut self, kw: &str) -> bool {
        if self.at_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    pub(crate) fn at_newline(&self) -> bool {
        matches!(self.peek().tok, Tok::Newline)
    }

    pub(crate) fn at_eof(&self) -> bool {
        matches!(self.peek().tok, Tok::Eof)
    }

    pub(crate) fn skip_newlines(&mut self) {
        while self.at_newline() {
            self.bump();
        }
    }

    /// End offset of the last consumed token.
    pub(crate) fn prev_end(&self) -> u32 {
        if self.pos == 0 {
            return 0;
        }
        self.toks[self.pos - 1].span.end
    }

    pub(crate) fn span_from(&self, start: u32) -> Span {
        Span::new(
            self.file,
            start as usize,
            self.prev_end().max(start) as usize,
        )
    }

    /// Runs `f` one nesting level deeper, failing past [`MAX_NESTING`] so
    /// pathological input can't overflow the stack.
    pub(crate) fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> PResult<T>) -> PResult<T> {
        if self.depth >= MAX_NESTING {
            let t = self.peek().clone();
            return Err(self.fatal(
                Diagnostic::new(
                    &E0101,
                    format!("code is nested more than {MAX_NESTING} levels deep"),
                )
                .at(t.span)
                .help("split the expression into smaller pieces with local variables"),
            ));
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }

    // ----- errors -----

    /// Records a recoverable error.
    pub(crate) fn soft(&mut self, d: Diagnostic) {
        if self.quiet == 0 {
            self.errors.push(d);
        }
    }

    /// Records a hard error; the caller returns `Err(Abort)`.
    pub(crate) fn fatal(&mut self, d: Diagnostic) -> Abort {
        if self.quiet == 0 && self.fatal_at.is_none() {
            self.fatal_at = d.span.map(|s| s.start);
            self.errors.push(d);
        }
        Abort
    }

    /// "expected X, found Y" at the current token.
    pub(crate) fn unexpected(&mut self, expected: &str) -> Abort {
        let t = self.peek().clone();
        let d = Diagnostic::new(
            &E0101,
            format!("expected {expected}, found {}", describe(&t.tok)),
        )
        .at(t.span)
        .label(format!("expected {expected}"));
        self.fatal(d)
    }

    /// "expected X, found Y" where a name is expected; a keyword there says
    /// it's a keyword and can't name `what` (a field, a parameter, ...).
    pub(crate) fn unexpected_name(&mut self, expected: &str, what: &str) -> Abort {
        if let Tok::Kw(k) = self.peek().tok {
            return self.keyword_as_name(k, what);
        }
        self.unexpected(expected)
    }

    /// The keyword at the current token can't name `what`; suggests a name.
    pub(crate) fn keyword_as_name(&mut self, kw: &str, what: &str) -> Abort {
        let t = self.peek().clone();
        let d = Diagnostic::new(&E0101, format!("`{kw}` is a keyword and can't name {what}"))
            .at(t.span)
            .label("a keyword")
            .help(format!(
                "pick another name, such as `{}`",
                keyword_rename(kw)
            ));
        self.fatal(d)
    }

    pub(crate) fn expect_op(&mut self, op: &str) -> PResult<Token> {
        if self.at_op(op) {
            Ok(self.bump())
        } else {
            Err(self.unexpected(&format!("`{op}`")))
        }
    }

    /// Expects `end` closing the construct opened by `opener`.
    pub(crate) fn expect_end(&mut self, opener: &Token) -> PResult<()> {
        if self.eat_kw("end") {
            return Ok(());
        }
        if self.at_eof() {
            let what = describe(&opener.tok);
            let line_hint = "add `end` where it should close";
            let d = Diagnostic::new(&E0106, format!("{what} is never closed"))
                .at(opener.span)
                .label("opened here")
                .help(line_hint);
            return Err(self.fatal(d));
        }
        Err(self.unexpected("`end`"))
    }

    // ----- scopes -----

    pub(crate) fn push_scope(&mut self, boundary: bool) {
        self.scopes.push((Vec::new(), boundary));
    }

    pub(crate) fn pop_scope(&mut self) {
        self.scopes.pop();
    }

    pub(crate) fn declare(&mut self, name: &str) {
        if let Some((vars, _)) = self.scopes.last_mut()
            && !vars.iter().any(|v| v == name)
        {
            vars.push(name.to_string());
        }
    }

    pub(crate) fn is_local(&self, name: &str) -> bool {
        for (vars, boundary) in self.scopes.iter().rev() {
            if vars.iter().any(|v| v == name) {
                return true;
            }
            if *boundary {
                return false;
            }
        }
        false
    }

    // ----- files and bodies -----

    fn file_items(&mut self) -> Vec<Expr> {
        let mut items = Vec::new();
        let _ = self.body_into(Ctx::File, &mut items);
        items
    }

    /// Parses statements up to a body terminator (`end`, `else`, `elsif`,
    /// `when`, `in`, `}` or end of input), which is not consumed.
    pub(crate) fn body(&mut self, ctx: Ctx) -> PResult<Vec<Expr>> {
        let mut out = Vec::new();
        self.body_into(ctx, &mut out)?;
        Ok(out)
    }

    fn body_into(&mut self, ctx: Ctx, out: &mut Vec<Expr>) -> PResult<()> {
        loop {
            self.skip_newlines();
            if self.at_body_end() {
                if ctx == Ctx::File && !self.at_eof() {
                    return Err(self.unexpected("a statement"));
                }
                return Ok(());
            }
            let stmt = self.statement(ctx)?;
            out.push(stmt);
            if self.at_newline() {
                continue;
            }
            if self.at_body_end() {
                continue;
            }
            return Err(self.unexpected("the end of the statement"));
        }
    }

    pub(crate) fn at_body_end(&self) -> bool {
        let t = self.peek();
        matches!(t.tok, Tok::Eof)
            || t.is_op("}")
            || ["end", "else", "elsif", "when", "in"]
                .iter()
                .any(|k| t.is_kw(k))
    }

    /// Parses the tokens of a `#{...}` interpolation.
    pub(crate) fn interpolation(&mut self, toks: Vec<Token>) -> PResult<Expr> {
        let mut sub = Parser::new(self.file, toks);
        sub.scopes = self.scopes.clone();
        sub.quiet = self.quiet;
        let result = (|| {
            sub.skip_newlines();
            if sub.at_eof() {
                let t = sub.peek().clone();
                return Err(sub.fatal(
                    Diagnostic::new(&E0101, "empty interpolation")
                        .at(t.span)
                        .help("put an expression inside `#{}`, or remove it"),
                ));
            }
            let e = sub.expr()?;
            sub.skip_newlines();
            if !sub.at_eof() {
                return Err(sub.unexpected("`}` closing the interpolation"));
            }
            Ok(e)
        })();
        self.errors.append(&mut sub.errors);
        self.hole |= sub.hole;
        if sub.fatal_at.is_some() && self.fatal_at.is_none() {
            self.fatal_at = sub.fatal_at;
        }
        result
    }

    pub(crate) fn str_lit(&mut self, parts: Vec<LexPart>) -> PResult<StrLit> {
        let mut out = Vec::new();
        for part in parts {
            match part {
                LexPart::Text(t) => out.push(StrPart::Text(t)),
                LexPart::Interp(toks) => {
                    out.push(StrPart::Interp(Box::new(self.interpolation(toks)?)))
                }
            }
        }
        Ok(StrLit { parts: out })
    }
}

/// A name to suggest in place of a keyword used as a name.
pub(crate) fn keyword_rename(kw: &str) -> String {
    match kw {
        "private" | "abstract" => format!("is_{kw}"),
        "def" => "definition".to_string(),
        "fun" => "func".to_string(),
        "lib" => "library".to_string(),
        "module" => "module_name".to_string(),
        "class" => "class_name".to_string(),
        "require" => "required".to_string(),
        "next" => "next_one".to_string(),
        "end" => "finish".to_string(),
        "in" => "inside".to_string(),
        "of" => "owner".to_string(),
        "forall" => "for_all".to_string(),
        _ => format!("{kw}_value"),
    }
}

/// Describes a token for error messages.
pub(crate) fn describe(t: &Tok) -> String {
    match t {
        Tok::Ident(s) => format!("`{s}`"),
        Tok::Const(s) => format!("`{s}`"),
        Tok::Field(s) => format!("`@{s}`"),
        Tok::Label(s) => format!("`{s}:`"),
        Tok::Kw(k) => format!("`{k}`"),
        Tok::Int(s) | Tok::Float(s) => format!("the number `{s}`"),
        Tok::Char(_) => "a char literal".to_string(),
        Tok::Str(_) => "a string".to_string(),
        Tok::Heredoc { .. } => "a heredoc".to_string(),
        Tok::Symbol(s) => format!("`:{s}`"),
        Tok::Regex { .. } => "a regex".to_string(),
        Tok::Magic(s) => format!("`{s}`"),
        Tok::AnnotationStart => "`@[`".to_string(),
        Tok::Op(o) => format!("`{o}`"),
        Tok::Newline => "the end of the line".to_string(),
        Tok::Eof => "the end of the file".to_string(),
    }
}
