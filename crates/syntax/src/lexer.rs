//! Turns source text into tokens. See GRAMMAR.md §1.

use crate::ast::Comment;
use rain_diagnostics::codes::{E0101, E0102, E0103, E0104, E0105, E0108, E0109};

/// Deepest nesting of strings inside `#{...}` interpolations.
const MAX_INTERP_DEPTH: u32 = 32;
use rain_diagnostics::{Diagnostic, FileId, Span};

/// Keywords. Words like `getter` are only keywords in some positions and are
/// lexed as identifiers.
pub const KEYWORDS: &[&str] = &[
    "abstract", "alias", "break", "case", "class", "def", "do", "else", "elsif", "end", "enum",
    "false", "forall", "fun", "if", "in", "include", "lib", "module", "next", "nil", "of",
    "private", "require", "return", "self", "struct", "super", "then", "true", "try", "unless",
    "unsafe", "until", "when", "while", "yield",
];

/// Operators and punctuation, longest first so the lexer can match greedily.
const OPERATORS: &[&str] = &[
    "&**=", "<<=", ">>=", "**=", "//=", "&+=", "&-=", "&*=", "&&=", "||=", "<=>", "===", "...",
    "&**", "**", "//", "&+", "&-", "&*", "&.", "==", "!=", "=~", "!~", "<=", ">=", "<<", ">>",
    "&&", "||", "..", "::", "->", "=>", "+=", "-=", "*=", "/=", "%=", "|=", "&=", "^=", "+", "-",
    "*", "/", "%", "=", "<", ">", "!", "~", "&", "|", "^", "?", ":", ".", ",", "(", ")", "[", "]",
    "{", "}",
];

/// One piece of a lexed string.
#[derive(Clone, Debug)]
pub enum LexPart {
    /// Decoded text.
    Text(String),
    /// `#{...}`: the tokens inside, ending with an `Eof` at the `}`.
    Interp(Vec<Token>),
}

/// Token kinds.
#[derive(Clone, Debug)]
pub enum Tok {
    /// `foo`, `empty?`, `push!`.
    Ident(String),
    /// `Foo`, `MAX`.
    Const(String),
    /// `@foo` (text without `@`).
    Field(String),
    /// `foo:` (text without `:`).
    Label(String),
    /// A keyword from [`KEYWORDS`].
    Kw(&'static str),
    /// Integer literal as written.
    Int(String),
    /// Float literal as written.
    Float(String),
    /// Char literal, decoded.
    Char(char),
    /// String literal.
    Str(Vec<LexPart>),
    /// Heredoc; `body` covers its body lines and terminator.
    Heredoc {
        /// Contents.
        parts: Vec<LexPart>,
        /// Body span.
        body: Span,
    },
    /// `:name`.
    Symbol(String),
    /// `/source/flags` or `%r{source}flags`: the pattern as written (with
    /// `\/` turned into `/`) and its option letters.
    Regex {
        /// The pattern.
        source: String,
        /// Option letters (`i`, `m`, `x`).
        flags: String,
    },
    /// `__FILE__`, `__LINE__`, `__DIR__`.
    Magic(String),
    /// `@[`.
    AnnotationStart,
    /// An operator or punctuation from [`OPERATORS`].
    Op(&'static str),
    /// End of a statement: a newline or `;`.
    Newline,
    /// End of input.
    Eof,
}

/// A token with its position and surrounding whitespace.
#[derive(Clone, Debug)]
pub struct Token {
    /// Kind.
    pub tok: Tok,
    /// Source span.
    pub span: Span,
    /// Whitespace directly before it.
    pub space_before: bool,
    /// First token on its line.
    pub line_start: bool,
}

impl Token {
    /// Whether this is the operator `op`.
    pub fn is_op(&self, op: &str) -> bool {
        matches!(self.tok, Tok::Op(o) if o == op)
    }

    /// Whether this is the keyword `kw`.
    pub fn is_kw(&self, kw: &str) -> bool {
        matches!(self.tok, Tok::Kw(k) if k == kw)
    }
}

/// Result of lexing a file.
pub struct Lexed {
    /// Tokens, ending with `Eof`.
    pub tokens: Vec<Token>,
    /// Comments, in order.
    pub comments: Vec<Comment>,
    /// Lexical errors.
    pub errors: Vec<Diagnostic>,
}

/// How many lexical errors a file reports before it stops counting.
const MAX_ERRORS: usize = 100;

/// Lexes a whole file.
pub fn lex(file: FileId, src: &str) -> Lexed {
    let mut l = Lexer {
        file,
        src,
        pos: 0,
        comments: Vec::new(),
        errors: Vec::new(),
        pending_heredocs: Vec::new(),
        interp_closed: false,
        interp_depth: 0,
    };
    let tokens = l.tokens(false);
    l.direction_controls();
    Lexed {
        tokens,
        comments: l.comments,
        errors: l.errors,
    }
}

struct PendingHeredoc {
    token: usize,
    id: String,
    raw: bool,
    opener: Span,
}

struct Lexer<'a> {
    file: FileId,
    src: &'a str,
    pos: usize,
    comments: Vec<Comment>,
    errors: Vec<Diagnostic>,
    pending_heredocs: Vec<PendingHeredoc>,
    /// Set by `tokens(true)`: whether the interpolation ended at its `}`.
    interp_closed: bool,
    /// Strings nested inside interpolations, to stop runaway nesting.
    interp_depth: u32,
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_lowercase() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Unicode's explicit text-direction controls (embeddings, overrides and
/// isolates). An editor or a review tool reorders the text after one, so
/// code can read differently from how it compiles ("Trojan Source",
/// CVE-2021-42574); Rust denies them by default.
fn is_direction_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

impl Lexer<'_> {
    /// E0109 for each text-direction control anywhere in the file: strings
    /// write them as escapes (`"\u{202E}"`), comments leave them out.
    fn direction_controls(&mut self) {
        let found: Vec<(usize, char)> = self
            .src
            .char_indices()
            .filter(|(_, c)| is_direction_control(*c))
            .collect();
        for (at, c) in found {
            self.error(
                Diagnostic::new(
                    &E0109,
                    format!(
                        "text-direction control U+{:04X} in the source",
                        c as u32
                    ),
                )
                .at(self.span(at, at + c.len_utf8()))
                .label("this character reorders how the text around it is shown")
                .help(format!(
                    "in a string or char write it as an escape, `\\u{{{:04X}}}`; elsewhere remove it",
                    c as u32
                )),
            );
        }
    }

    fn span(&self, start: usize, end: usize) -> Span {
        Span::new(self.file, start, end)
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn rest(&self) -> &str {
        &self.src[self.pos..]
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// Records an error; past [`MAX_ERRORS`], the rest are counted into
    /// one last diagnostic, so input made of errors (`{{` or `\x01` a
    /// million times) can't make a million of them.
    fn error(&mut self, d: Diagnostic) {
        if self.errors.len() < MAX_ERRORS {
            self.errors.push(d);
        } else if self.errors.len() == MAX_ERRORS {
            let more = Diagnostic::new(d.code, "more lexical errors follow; fix these first")
                .help("only the first 100 are shown");
            self.errors.push(match d.span {
                Some(span) => more.at(span),
                None => more,
            });
        }
    }

    /// Lexes tokens until end of input, or, when `interp` is set, until the
    /// `}` closing an interpolation (consumed; an `Eof` token is pushed for it).
    fn tokens(&mut self, interp: bool) -> Vec<Token> {
        let mut out: Vec<Token> = Vec::new();
        let mut depth = 0usize;
        let mut space = false;
        let mut line_start = true;
        loop {
            // Whitespace, comments and newlines.
            match self.peek() {
                Some(' ' | '\t' | '\r') => {
                    self.bump();
                    space = true;
                    continue;
                }
                Some('\\') if self.peek_at(1) == Some('\n') => {
                    self.pos += 2;
                    space = true;
                    continue;
                }
                Some('#') => {
                    let start = self.pos;
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                    let end = self.src[start..self.pos].trim_end().len() + start;
                    self.comments.push(Comment {
                        span: self.span(start, end),
                    });
                    continue;
                }
                Some('\n') => {
                    let start = self.pos;
                    self.bump();
                    if !matches!(out.last().map(|t| &t.tok), Some(Tok::Newline) | None) {
                        out.push(Token {
                            tok: Tok::Newline,
                            span: self.span(start, start + 1),
                            space_before: space,
                            line_start,
                        });
                    }
                    if !self.pending_heredocs.is_empty() {
                        self.heredoc_bodies(&mut out);
                    }
                    space = false;
                    line_start = true;
                    continue;
                }
                None => {
                    if interp {
                        // Unterminated interpolation; the string lexer reports it.
                        self.interp_closed = false;
                        out.push(self.eof_token(space, line_start));
                        return out;
                    }
                    for h in std::mem::take(&mut self.pending_heredocs) {
                        self.error(
                            Diagnostic::new(
                                &E0102,
                                format!("heredoc `{}` is never terminated", h.id),
                            )
                            .at(h.opener)
                            .help(format!("end it with a line holding only `{}`", h.id)),
                        );
                    }
                    out.push(self.eof_token(space, line_start));
                    return out;
                }
                _ => {}
            }

            let start = self.pos;
            let prev_dot = out.last().is_some_and(|t| t.is_op(".") || t.is_op("&."));
            let prev_def = out.last().is_some_and(|t| t.is_kw("def"));
            let tok = match self.next_token(prev_dot || prev_def, &out, space) {
                Some(t) => t,
                None => {
                    space = true;
                    continue;
                }
            };
            if interp {
                match tok {
                    Tok::Op("{") => depth += 1,
                    Tok::Op("}") if depth == 0 => {
                        self.interp_closed = true;
                        out.push(Token {
                            tok: Tok::Eof,
                            span: self.span(start, start),
                            space_before: space,
                            line_start: false,
                        });
                        return out;
                    }
                    Tok::Op("}") => depth -= 1,
                    _ => {}
                }
            }
            out.push(Token {
                tok,
                span: self.span(start, self.pos),
                space_before: space,
                line_start,
            });
            space = false;
            line_start = false;
        }
    }

    fn eof_token(&self, space: bool, line_start: bool) -> Token {
        Token {
            tok: Tok::Eof,
            span: self.span(self.pos, self.pos),
            space_before: space,
            line_start,
        }
    }

    /// Lexes one token at `self.pos`. Returns `None` after skipping an
    /// invalid character (already reported).
    /// `/source/flags`, after deciding `/` starts one.
    fn slash_regex(&mut self) -> Tok {
        let start = self.pos;
        self.bump();
        let mut source = String::new();
        loop {
            match self.peek() {
                None => {
                    self.error(
                        Diagnostic::new(&E0103, "unterminated regex")
                            .at(self.span(start, self.pos))
                            .help("end it with `/`; a `/` inside it is written `\\/`"),
                    );
                    break;
                }
                Some('/') => {
                    self.bump();
                    break;
                }
                Some('\\') if self.peek_at(1) == Some('/') => {
                    self.pos += 2;
                    source.push('/');
                }
                Some('\\') => {
                    self.bump();
                    source.push('\\');
                    if let Some(c) = self.bump() {
                        source.push(c);
                    }
                }
                Some(c) => {
                    self.bump();
                    source.push(c);
                }
            }
        }
        let flags = self.regex_flags();
        Tok::Regex { source, flags }
    }

    /// `%r{source}flags` with `{}`, `()`, `[]`, `<>` or `||`; brackets nest.
    fn percent_regex(&mut self) -> Tok {
        let start = self.pos;
        self.pos += 2;
        let open = self.bump().expect("peeked");
        let close = match open {
            '{' => '}',
            '(' => ')',
            '[' => ']',
            '<' => '>',
            _ => '|',
        };
        let mut depth = 0;
        let mut source = String::new();
        loop {
            match self.peek() {
                None => {
                    self.error(
                        Diagnostic::new(&E0103, "unterminated regex")
                            .at(self.span(start, self.pos))
                            .help(format!("end it with `{close}`")),
                    );
                    break;
                }
                Some('\\') => {
                    self.bump();
                    source.push('\\');
                    if let Some(c) = self.bump() {
                        source.push(c);
                    }
                }
                Some(c) if c == close && depth == 0 => {
                    self.bump();
                    break;
                }
                Some(c) => {
                    if c == open && open != close {
                        depth += 1;
                    } else if c == close {
                        depth -= 1;
                    }
                    self.bump();
                    source.push(c);
                }
            }
        }
        let flags = self.regex_flags();
        Tok::Regex { source, flags }
    }

    fn regex_flags(&mut self) -> String {
        let mut flags = String::new();
        while let Some(c @ ('i' | 'm' | 'x')) = self.peek() {
            self.bump();
            flags.push(c);
        }
        flags
    }

    fn next_token(&mut self, after_dot: bool, prev: &[Token], space: bool) -> Option<Tok> {
        let start = self.pos;
        let c = self.peek().expect("not at end");

        if c == ';' {
            self.bump();
            return Some(Tok::Newline);
        }
        if c.is_ascii_digit() {
            return Some(self.number());
        }
        if is_ident_start(c) || c.is_ascii_uppercase() {
            return Some(self.word(after_dot));
        }
        match c {
            '"' => {
                self.bump();
                let parts = self.string_parts(Some('"'), start);
                return Some(Tok::Str(parts));
            }
            '\'' => return Some(self.char_lit()),
            '@' => {
                if self.peek_at(1) == Some('[') {
                    self.pos += 2;
                    return Some(Tok::AnnotationStart);
                }
                if self.peek_at(1) == Some('@') {
                    self.pos += 2;
                    let name = self.ident_chars();
                    self.error(
                        Diagnostic::new(&E0108, "class variables (`@@x`) aren't in Rain")
                            .at(self.span(start, self.pos))
                            .help("they are shared mutable state; use a constant or an explicit `Shared(T)`"),
                    );
                    return Some(Tok::Field(name));
                }
                if self.peek_at(1).is_some_and(is_ident_start) {
                    self.bump();
                    let name = self.ident_chars();
                    return Some(Tok::Field(name));
                }
            }
            '$' if self
                .peek_at(1)
                .is_some_and(|c| is_ident_char(c) || c == '~' || c == '?') =>
            {
                self.bump();
                let name = self.ident_chars();
                self.error(
                    Diagnostic::new(
                        &E0108,
                        format!("global variables (`${name}`) aren't in Rain"),
                    )
                    .at(self.span(start, self.pos))
                    .help("pass the value as a parameter, or use a constant"),
                );
                return Some(Tok::Ident(name));
            }
            '{' if matches!(self.peek_at(1), Some('{' | '%')) => {
                self.error(
                    Diagnostic::new(&E0108, "macros aren't in Rain")
                        .at(self.span(start, start + 2))
                        .help("derives (`@[Derive(...)]`) and built-in keywords cover what macros were used for"),
                );
                self.pos += 2;
                return Some(Tok::Op("{"));
            }
            ':' => {
                let next = self.peek_at(1);
                let prev_value = prev.last().is_some_and(|t| {
                    matches!(
                        t.tok,
                        Tok::Ident(_)
                            | Tok::Const(_)
                            | Tok::Field(_)
                            | Tok::Int(_)
                            | Tok::Float(_)
                            | Tok::Str(_)
                            | Tok::Char(_)
                    ) || t.is_op(")")
                        || t.is_op("]")
                });
                if next.is_some_and(is_ident_start) && (space || !prev_value) {
                    self.bump();
                    let mut name = self.ident_chars();
                    if matches!(self.peek(), Some('?' | '!')) && self.peek_at(1) != Some('=') {
                        name.push(self.bump().expect("peeked"));
                    }
                    return Some(Tok::Symbol(name));
                }
            }
            '%' if self.peek_at(1) == Some('r')
                && matches!(self.peek_at(2), Some('{' | '(' | '[' | '<' | '|')) =>
            {
                return Some(self.percent_regex());
            }
            '/' if regex_allowed(prev, space, self.peek_at(1)) => {
                return Some(self.slash_regex());
            }
            '<' if self.rest().starts_with("<<-")
                && self
                    .src
                    .get(self.pos + 3..)
                    .and_then(|s| s.chars().next())
                    .is_some_and(|c| c.is_ascii_uppercase() || c == '\'') =>
            {
                return Some(self.heredoc_start(prev.len()));
            }
            _ => {}
        }
        for op in OPERATORS {
            if self.rest().starts_with(op) {
                if *op == "&."
                    && !self.src[self.pos + 2..]
                        .starts_with(|c: char| is_ident_start(c) || c == '@')
                {
                    continue;
                }
                self.pos += op.len();
                return Some(Tok::Op(op));
            }
        }
        self.bump();
        let what = if c.is_ascii() {
            format!("unexpected character `{c}`")
        } else {
            format!(
                "unexpected character `{c}` (U+{:04X}); only ASCII is allowed outside strings and comments",
                c as u32
            )
        };
        self.error(Diagnostic::new(&E0105, what).at(self.span(start, self.pos)));
        None
    }

    fn ident_chars(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(is_ident_char) {
            self.bump();
        }
        self.src[start..self.pos].to_string()
    }

    fn word(&mut self, after_dot: bool) -> Tok {
        let mut text = self.ident_chars();
        let constant = text.starts_with(|c: char| c.is_ascii_uppercase());
        let mut suffixed = false;
        if !constant && matches!(self.peek(), Some('?' | '!')) && self.peek_at(1) != Some('=') {
            text.push(self.bump().expect("peeked"));
            suffixed = true;
        }
        // `name:` is a label unless it's `name::`.
        if self.peek() == Some(':') && self.peek_at(1) != Some(':') && !suffixed {
            self.bump();
            return Tok::Label(text);
        }
        if suffixed && self.peek() == Some(':') && self.peek_at(1) != Some(':') {
            // `empty?:` as a label: allowed for named arguments matching `?` params.
            self.bump();
            return Tok::Label(text);
        }
        if constant {
            return Tok::Const(text);
        }
        if matches!(text.as_str(), "__FILE__" | "__LINE__" | "__DIR__") {
            return Tok::Magic(text);
        }
        if (!after_dot || text == "self")
            && !suffixed
            && let Some(kw) = KEYWORDS.iter().find(|k| **k == text)
        {
            return Tok::Kw(kw);
        }
        Tok::Ident(text)
    }

    fn number(&mut self) -> Tok {
        let start = self.pos;
        let mut float = false;
        let radix_prefix = self.rest().starts_with("0x")
            || self.rest().starts_with("0o")
            || self.rest().starts_with("0b");
        if radix_prefix {
            self.pos += 2;
            while self
                .peek()
                .is_some_and(|c| c.is_ascii_hexdigit() || c == '_')
            {
                // Stop before a suffix such as `_u8` in `0b1010_u8`.
                if self.peek() == Some('_') && self.peek_at(1).is_some_and(|c| c == 'i' || c == 'u')
                {
                    break;
                }
                self.bump();
            }
        } else {
            self.digits();
            if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
                float = true;
                self.bump();
                self.digits();
            }
            if matches!(self.peek(), Some('e' | 'E'))
                && (self.peek_at(1).is_some_and(|c| c.is_ascii_digit())
                    || (matches!(self.peek_at(1), Some('+' | '-'))
                        && self.peek_at(2).is_some_and(|c| c.is_ascii_digit())))
            {
                float = true;
                self.bump();
                if matches!(self.peek(), Some('+' | '-')) {
                    self.bump();
                }
                self.digits();
            }
        }
        // Suffix.
        let suffix_start = self.pos;
        if self.peek() == Some('_') {
            self.bump();
        }
        if self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            let word_start = self.pos;
            while self.peek().is_some_and(|c| c.is_ascii_alphanumeric()) {
                self.bump();
            }
            let suffix = &self.src[word_start..self.pos];
            const INT: &[&str] = &[
                "i8", "i16", "i32", "i64", "i128", "u8", "u16", "u32", "u64", "u128",
            ];
            if suffix == "f32" || suffix == "f64" {
                float = true;
            } else if !INT.contains(&suffix) || float {
                self.error(
                    Diagnostic::new(&E0103, format!("invalid number suffix `{suffix}`"))
                        .at(self.span(suffix_start, self.pos))
                        .help("integer suffixes are i8..i128 and u8..u128; float suffixes are f32 and f64"),
                );
            }
        } else {
            self.pos = suffix_start;
        }
        let text = self.src[start..self.pos].to_string();
        if text.contains("__") || text.ends_with('_') {
            self.error(
                Diagnostic::new(&E0103, format!("invalid number `{text}`"))
                    .at(self.span(start, self.pos))
                    .help("use single `_` separators between digits"),
            );
        }
        if float {
            Tok::Float(text)
        } else {
            Tok::Int(text)
        }
    }

    fn digits(&mut self) {
        while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '_') {
            if self.peek() == Some('_')
                && !self
                    .peek_at(1)
                    .is_some_and(|c| c.is_ascii_digit() || c == '_')
            {
                break;
            }
            self.bump();
        }
    }

    /// Decodes one escape after a `\`; `start` is the backslash's offset.
    fn escape(&mut self, start: usize) -> Option<char> {
        let c = self.bump()?;
        Some(match c {
            '\\' => '\\',
            '"' => '"',
            '\'' => '\'',
            '#' => '#',
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            '0' => '\0',
            'e' => '\x1b',
            'f' => '\x0c',
            'v' => '\x0b',
            'a' => '\x07',
            'b' => '\x08',
            'u' => {
                let (digits, braced) = if self.peek() == Some('{') {
                    self.bump();
                    let s = self.pos;
                    while self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                        self.bump();
                    }
                    let d = self.src[s..self.pos].to_string();
                    if self.peek() == Some('}') {
                        self.bump();
                    } else {
                        self.bad_escape(start);
                        return None;
                    }
                    (d, true)
                } else {
                    let s = self.pos;
                    for _ in 0..4 {
                        if self.peek().is_some_and(|c| c.is_ascii_hexdigit()) {
                            self.bump();
                        }
                    }
                    (self.src[s..self.pos].to_string(), false)
                };
                let valid_len = if braced {
                    (1..=6).contains(&digits.len())
                } else {
                    digits.len() == 4
                };
                match u32::from_str_radix(&digits, 16)
                    .ok()
                    .filter(|_| valid_len)
                    .and_then(char::from_u32)
                {
                    Some(ch) => ch,
                    None => {
                        self.bad_escape(start);
                        return None;
                    }
                }
            }
            _ => {
                self.bad_escape(start);
                return None;
            }
        })
    }

    fn bad_escape(&mut self, start: usize) {
        let text = self.src[start..self.pos].to_string();
        self.error(
            Diagnostic::new(&E0104, format!("invalid escape `{text}`"))
                .at(self.span(start, self.pos))
                .help(r#"escapes are \\ \" \' \# \n \t \r \0 \e \uXXXX and \u{X...}; write \\ for a backslash"#),
        );
    }

    /// Lexes string contents up to the closing `close` quote (consumed), or
    /// to the end of the line when `close` is `None`. `open` is the offset of
    /// the opening quote, for errors.
    fn string_parts(&mut self, close: Option<char>, open: usize) -> Vec<LexPart> {
        let mut parts = Vec::new();
        let mut text = String::new();
        loop {
            let Some(c) = self.peek() else {
                if close.is_some() {
                    self.error(
                        Diagnostic::new(&E0102, "unterminated string")
                            .at(self.span(open, open + 1))
                            .label("this string is never closed"),
                    );
                }
                break;
            };
            if close.is_none() && c == '\n' {
                break;
            }
            if Some(c) == close {
                self.bump();
                break;
            }
            match c {
                '\\' => {
                    let s = self.pos;
                    self.bump();
                    if close.is_some() && self.peek() == Some('\n') {
                        // A backslash-newline inside a string continues it.
                        self.bump();
                        continue;
                    }
                    if let Some(ch) = self.escape(s) {
                        text.push(ch);
                    }
                }
                '#' if self.peek_at(1) == Some('{') && self.interp_depth >= MAX_INTERP_DEPTH => {
                    let at = self.pos;
                    self.error(
                        Diagnostic::new(&E0101, format!("string interpolations nested more than {MAX_INTERP_DEPTH} levels deep"))
                            .at(self.span(at, at + 2))
                            .help("build the string in steps with local variables"),
                    );
                    self.pos += 2;
                    text.push_str("#{");
                }
                '#' if self.peek_at(1) == Some('{') => {
                    if !text.is_empty() {
                        parts.push(LexPart::Text(std::mem::take(&mut text)));
                    }
                    let s = self.pos;
                    self.pos += 2;
                    self.interp_depth += 1;
                    let toks = self.tokens(true);
                    self.interp_depth -= 1;
                    if !self.interp_closed {
                        self.error(
                            Diagnostic::new(&E0102, "unterminated interpolation")
                                .at(self.span(s, s + 2))
                                .label("this `#{` is never closed"),
                        );
                    }
                    parts.push(LexPart::Interp(toks));
                }
                _ => {
                    self.bump();
                    text.push(c);
                }
            }
        }
        if !text.is_empty() || parts.is_empty() {
            parts.push(LexPart::Text(text));
        }
        parts
    }

    fn char_lit(&mut self) -> Tok {
        let start = self.pos;
        self.bump();
        let value = match self.peek() {
            Some('\\') => {
                let s = self.pos;
                self.bump();
                self.escape(s)
            }
            Some('\'') | Some('\n') | None => None,
            Some(c) => {
                self.bump();
                Some(c)
            }
        };
        if self.peek() == Some('\'') {
            self.bump();
        } else {
            // Skip to the closing quote on this line, if any.
            let line_end = self
                .rest()
                .find('\n')
                .map_or(self.src.len(), |i| self.pos + i);
            if let Some(i) = self.src[self.pos..line_end].find('\'') {
                self.pos += i + 1;
                self.error(
                    Diagnostic::new(&E0102, "a char literal holds exactly one character")
                        .at(self.span(start, self.pos))
                        .help("use double quotes for a string"),
                );
            } else {
                self.error(
                    Diagnostic::new(&E0102, "unterminated char literal")
                        .at(self.span(start, start + 1))
                        .label("never closed"),
                );
            }
            return Tok::Char('\0');
        }
        match value {
            Some(c) => Tok::Char(c),
            None => {
                if self.src[start..self.pos] == *"''" {
                    self.error(
                        Diagnostic::new(&E0102, "empty char literal")
                            .at(self.span(start, self.pos))
                            .help("a char literal holds exactly one character"),
                    );
                }
                Tok::Char('\0')
            }
        }
    }

    fn heredoc_start(&mut self, token_index: usize) -> Tok {
        let start = self.pos;
        self.pos += 3;
        let raw = self.peek() == Some('\'');
        if raw {
            self.bump();
        }
        let id_start = self.pos;
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            self.bump();
        }
        let id = self.src[id_start..self.pos].to_string();
        if raw {
            if self.peek() == Some('\'') {
                self.bump();
            } else {
                self.error(
                    Diagnostic::new(&E0102, "unterminated heredoc name")
                        .at(self.span(start, self.pos)),
                );
            }
        }
        self.pending_heredocs.push(PendingHeredoc {
            token: token_index,
            id,
            raw,
            opener: self.span(start, self.pos),
        });
        Tok::Heredoc {
            parts: Vec::new(),
            body: self.span(self.pos, self.pos),
        }
    }

    /// Reads the bodies of heredocs opened on the line just ended.
    fn heredoc_bodies(&mut self, out: &mut [Token]) {
        for h in std::mem::take(&mut self.pending_heredocs) {
            let body_start = self.pos;
            // Find the terminator line.
            let mut lines: Vec<(usize, usize)> = Vec::new(); // (start, end) of each body line
            let mut at = self.pos;
            let mut terminator: Option<(usize, usize, usize)> = None; // (line start, indent, line end)
            while at < self.src.len() {
                let end = self.src[at..].find('\n').map_or(self.src.len(), |i| at + i);
                let line = &self.src[at..end];
                if line.trim() == h.id {
                    let indent = line.len() - line.trim_start_matches(' ').len();
                    terminator = Some((at, indent, end));
                    break;
                }
                lines.push((at, end));
                at = (end + 1).min(self.src.len());
                if end == self.src.len() {
                    break;
                }
            }
            let Some((term_start, indent, term_end)) = terminator else {
                self.error(
                    Diagnostic::new(&E0102, format!("heredoc `{}` is never terminated", h.id))
                        .at(h.opener)
                        .help(format!("end it with a line holding only `{}`", h.id)),
                );
                self.pos = self.src.len();
                return;
            };
            let mut parts: Vec<LexPart> = Vec::new();
            // An interpolation in the body is lexed only up to the
            // terminator, and lines it spans aren't lexed again as body
            // text: re-lexing the rest of the file from each line made
            // unclosed `#{`s in nested heredocs exponential (6 KB of input
            // took 8 s and 2 GB).
            let full = self.src;
            self.src = &full[..term_start];
            let mut consumed = 0;
            for (n, &(ls, le)) in lines.iter().enumerate() {
                if ls < consumed {
                    continue;
                }
                if n > 0 {
                    push_text(&mut parts, "\n");
                }
                let line = &self.src[ls..le];
                if line.trim().is_empty() {
                    continue;
                }
                let lead = line.len() - line.trim_start_matches(' ').len();
                if lead < indent {
                    self.error(
                        Diagnostic::new(
                            &E0102,
                            "heredoc line is indented less than its terminator",
                        )
                        .at(self.span(ls, ls + lead.max(1).min(line.len())))
                        .help(format!(
                            "indent every line at least as far as the closing `{}`",
                            h.id
                        )),
                    );
                }
                let content_start = ls + lead.min(indent);
                if h.raw {
                    push_text(&mut parts, &self.src[content_start..le]);
                } else {
                    self.pos = content_start;
                    for p in self.string_parts(None, content_start) {
                        match p {
                            LexPart::Text(t) => push_text(&mut parts, &t),
                            interp => parts.push(interp),
                        }
                    }
                    consumed = self.pos;
                }
            }
            self.src = full;
            if parts.is_empty() {
                parts.push(LexPart::Text(String::new()));
            }
            self.pos = (term_end + 1).min(self.src.len());
            let body = Span::new(self.file, body_start, term_end);
            if let Some(t) = out.get_mut(h.token) {
                t.tok = Tok::Heredoc { parts, body };
            }
        }
    }
}

fn push_text(parts: &mut Vec<LexPart>, s: &str) {
    if let Some(LexPart::Text(t)) = parts.last_mut() {
        t.push_str(s);
    } else {
        parts.push(LexPart::Text(s.to_string()));
    }
}

/// Whether a `/` starts a regex rather than dividing: when what came
/// before can't end a value (an operator, `(`, `,`, a keyword, the start
/// of a line; `split(//)` is an empty regex), or after a name with a space
/// before the `/` and none after it (`split /,/`, but `n // 2`).
fn regex_allowed(prev: &[Token], space: bool, next: Option<char>) -> bool {
    let Some(last) = prev.last() else {
        return true;
    };
    let value = match &last.tok {
        // `n // 2` divides; `split /,/` passes a regex.
        Tok::Ident(_) => {
            return space && !matches!(next, Some(' ' | '\t' | '=' | '\n' | '/') | None);
        }
        Tok::Const(_)
        | Tok::Field(_)
        | Tok::Int(_)
        | Tok::Float(_)
        | Tok::Char(_)
        | Tok::Str(_)
        | Tok::Heredoc { .. }
        | Tok::Symbol(_)
        | Tok::Regex { .. }
        | Tok::Magic(_) => true,
        // `def /(other)`: an operator method's name.
        Tok::Kw(k) => matches!(*k, "self" | "nil" | "true" | "false" | "end" | "def"),
        // `x./(y)`, `x&./(y)`: a call of the `/` method.
        Tok::Op(o) => matches!(*o, ")" | "]" | "}" | "." | "&."),
        _ => false,
    };
    !value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flood_of_errors_stops_at_the_cap() {
        let l = lex(FileId(0), &"{{".repeat(100_000));
        assert_eq!(l.errors.len(), MAX_ERRORS + 1);
        assert_eq!(
            l.errors[MAX_ERRORS].message,
            "more lexical errors follow; fix these first"
        );
        let l = lex(FileId(0), &"\x01".repeat(150));
        assert_eq!(l.errors.len(), MAX_ERRORS + 1);
        assert_eq!(
            lex(FileId(0), &"$a ".repeat(MAX_ERRORS)).errors.len(),
            MAX_ERRORS
        );
    }

    fn kinds(src: &str) -> Vec<String> {
        let l = lex(FileId(0), src);
        assert!(
            l.errors.is_empty(),
            "{:?}",
            l.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        l.tokens
            .iter()
            .map(|t| match &t.tok {
                Tok::Ident(s) => format!("id:{s}"),
                Tok::Const(s) => format!("const:{s}"),
                Tok::Field(s) => format!("@{s}"),
                Tok::Label(s) => format!("{s}:"),
                Tok::Kw(k) => format!("kw:{k}"),
                Tok::Int(s) => format!("int:{s}"),
                Tok::Float(s) => format!("float:{s}"),
                Tok::Char(c) => format!("char:{c:?}"),
                Tok::Str(p) => format!("str:{}", p.len()),
                Tok::Heredoc { parts, .. } => format!("heredoc:{}", parts.len()),
                Tok::Symbol(s) => format!(":{s}"),
                Tok::Regex { source, flags } => format!("regex:/{source}/{flags}"),
                Tok::Magic(s) => s.clone(),
                Tok::AnnotationStart => "@[".into(),
                Tok::Op(o) => o.to_string(),
                Tok::Newline => "NL".into(),
                Tok::Eof => "EOF".into(),
            })
            .collect()
    }

    #[test]
    fn identifiers_and_suffixes() {
        assert_eq!(
            kinds("list.empty? a!=b push!(x) x.end"),
            [
                "id:list",
                ".",
                "id:empty?",
                "id:a",
                "!=",
                "id:b",
                "id:push!",
                "(",
                "id:x",
                ")",
                "id:x",
                ".",
                "id:end",
                "EOF"
            ]
        );
    }

    #[test]
    fn labels_symbols_and_colons() {
        assert_eq!(
            kinds("f(a: 1) x : Int64 A::B render(:debug) c ? d : e"),
            [
                "id:f",
                "(",
                "a:",
                "int:1",
                ")",
                "id:x",
                ":",
                "const:Int64",
                "const:A",
                "::",
                "const:B",
                "id:render",
                "(",
                ":debug",
                ")",
                "id:c",
                "?",
                "id:d",
                ":",
                "id:e",
                "EOF"
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(
            kinds("1_000 0xff 7_i32 3.14 1e9 2.5_f32 0b1010_u8 1..2 1.abs"),
            [
                "int:1_000",
                "int:0xff",
                "int:7_i32",
                "float:3.14",
                "float:1e9",
                "float:2.5_f32",
                "int:0b1010_u8",
                "int:1",
                "..",
                "int:2",
                "int:1",
                ".",
                "id:abs",
                "EOF"
            ]
        );
        let l = lex(FileId(0), "1_x 1__0");
        assert_eq!(l.errors.len(), 2);
    }

    #[test]
    fn strings_and_interpolation() {
        let l = lex(FileId(0), r#""a #{b + "c#{d}"} e\n""#);
        assert!(l.errors.is_empty());
        let Tok::Str(parts) = &l.tokens[0].tok else {
            panic!()
        };
        assert_eq!(parts.len(), 3);
        let LexPart::Interp(inner) = &parts[1] else {
            panic!()
        };
        assert!(matches!(inner.last().unwrap().tok, Tok::Eof));
        let LexPart::Text(t) = &parts[2] else {
            panic!()
        };
        assert_eq!(t, " e\n");
    }

    #[test]
    fn heredoc() {
        let src = "x = <<-TEXT\n  Hi #{name},\n\n    bye\n  TEXT\nputs x\n";
        let l = lex(FileId(0), src);
        assert!(l.errors.is_empty(), "{:?}", l.errors);
        let Tok::Heredoc { parts, body } = &l.tokens[2].tok else {
            panic!("{:?}", l.tokens[2].tok)
        };
        let text: Vec<String> = parts
            .iter()
            .map(|p| match p {
                LexPart::Text(t) => t.clone(),
                LexPart::Interp(_) => "{}".into(),
            })
            .collect();
        assert_eq!(text.concat(), "Hi {},\n\n  bye");
        assert!(src[body.start as usize..body.end as usize].ends_with("TEXT"));
        assert_eq!(kinds(src)[3..], ["NL", "id:puts", "id:x", "NL", "EOF"]);
    }

    #[test]
    fn comments_are_collected() {
        let l = lex(FileId(0), "a # one\n# two\nb");
        assert_eq!(l.comments.len(), 2);
        assert_eq!(kinds("a # one\n# two\nb"), ["id:a", "NL", "id:b", "EOF"]);
    }

    #[test]
    fn rain_rejects() {
        for src in ["@@count", "$stdout", "{{ x }}", "x = é"] {
            assert!(!lex(FileId(0), src).errors.is_empty(), "{src}");
        }
        assert!(!lex(FileId(0), r#""\q""#).errors.is_empty());
        assert!(!lex(FileId(0), "\"open").errors.is_empty());
    }

    #[test]
    fn regex_or_division() {
        assert_eq!(kinds("x = /a+/i"), ["id:x", "=", "regex:/a+/i", "EOF"]);
        assert_eq!(kinds("a / b"), ["id:a", "/", "id:b", "EOF"]);
        assert_eq!(kinds("n // 2"), ["id:n", "//", "int:2", "EOF"]);
        assert_eq!(kinds("f(//)"), ["id:f", "(", "regex://", ")", "EOF"]);
        assert_eq!(kinds("split /,/"), ["id:split", "regex:/,/", "EOF"]);
        assert_eq!(kinds("x./(y)"), ["id:x", ".", "/", "(", "id:y", ")", "EOF"]);
        assert_eq!(kinds("def /(o)"), ["kw:def", "/", "(", "id:o", ")", "EOF"]);
        assert_eq!(kinds("(a) / 2"), ["(", "id:a", ")", "/", "int:2", "EOF"]);
        assert_eq!(kinds("%r{a/b}m"), ["regex:/a/b/m", "EOF"]);
        assert_eq!(kinds("%r{a{2}}"), ["regex:/a{2}/", "EOF"]);
        assert_eq!(kinds(r"/a\/b/"), ["regex:/a/b/", "EOF"]);
        assert_eq!(kinds(r"/\d+/"), [r"regex:/\d+/", "EOF"]);
    }
}
