//! Naming conventions (SPEC §3), checked on declarations only, so each wrong
//! name is reported once where it is introduced.
//!
//! - `snake_case`: methods (plus an optional `?`, `!` or `=`), locals,
//!   parameters, block parameters, fields, pattern bindings.
//! - `CamelCase`: structs, classes, modules, enums, enum members, aliases,
//!   `lib` blocks and generic parameters. Each word is one capital letter
//!   followed by lowercase letters and digits, so acronyms are one word.
//! - `SCREAMING_CASE`: constants.
//!
//! C names in `lib` blocks are exempt.

use crate::ast::*;
use rain_diagnostics::codes::{E0201, E0202, E0203};
use rain_diagnostics::{Applicability, Diagnostic, Span};

/// Built-in type names outside the CamelCase rule (SPEC §3).
pub const BUILTIN_EXCEPTIONS: &[&str] = &["UInt8", "UInt16", "UInt32", "UInt64", "UInt128"];

/// `[a-z][a-z0-9]*(_[a-z0-9]+)*`, optionally with one leading `_`, or `_`.
pub fn is_snake_case(name: &str) -> bool {
    if name == "_" {
        return true;
    }
    let body = name.strip_prefix('_').unwrap_or(name);
    body.starts_with(|c: char| c.is_ascii_lowercase())
        && body.split('_').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// One capital letter per word, no underscores, no two capitals in a row.
pub fn is_camel_case(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_uppercase()
        && b.iter().all(|c| c.is_ascii_alphanumeric())
        && !b
            .windows(2)
            .any(|w| w[0].is_ascii_uppercase() && w[1].is_ascii_uppercase())
}

/// `[A-Z][A-Z0-9]*(_[A-Z0-9]+)*`.
pub fn is_screaming_case(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
        && name.split('_').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        })
}

/// Splits a name into lowercase words: `HTTPServer` → `http`, `server`;
/// `parse_result` → `parse`, `result`; `wordCount2` → `word`, `count2`.
pub fn words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut words = Vec::new();
    let mut cur = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if c.is_ascii_uppercase() && !cur.is_empty() {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase());
            if prev.is_ascii_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_ascii_uppercase() && next_lower)
            {
                words.push(std::mem::take(&mut cur));
            }
        }
        cur.push(c.to_ascii_lowercase());
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// `wordCount` → `word_count`; keeps one leading `_`.
pub fn to_snake_case(name: &str) -> String {
    let lead = if name.starts_with('_') { "_" } else { "" };
    format!("{lead}{}", words(name).join("_"))
}

/// `parse_result` → `ParseResult`, `HTTPServer` → `HttpServer`.
pub fn to_camel_case(name: &str) -> String {
    words(name)
        .iter()
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_ascii_uppercase().to_string() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// `MaxSize` → `MAX_SIZE`.
pub fn to_screaming_case(name: &str) -> String {
    words(name)
        .iter()
        .map(|w| w.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join("_")
}

/// Checks every declaration in a file.
pub fn check(file: &File) -> Vec<Diagnostic> {
    let mut c = Checker { out: Vec::new() };
    for item in &file.items {
        c.expr(item, true);
    }
    c.out
}

struct Checker {
    out: Vec<Diagnostic>,
}

impl Checker {
    fn snake(&mut self, name: &str, span: Span, what: &str) {
        let (base, suffix) = match name.strip_suffix(['?', '!', '=']) {
            Some(b) if what == "method" => (b, &name[b.len()..]),
            _ => (name, ""),
        };
        if is_snake_case(base) {
            return;
        }
        let fixed = format!("{}{suffix}", to_snake_case(base));
        let mut d = Diagnostic::new(&E0201, format!("{what} name `{name}` isn't snake_case"))
            .at(span)
            .label("use lowercase letters, digits and single underscores");
        if is_snake_case(fixed.trim_end_matches(['?', '!', '='])) {
            d = d
                .fix(
                    format!("rename to `{fixed}`"),
                    span,
                    fixed,
                    Applicability::Suggestion,
                )
                .note("uses of the name need the same rename");
        }
        self.out.push(d);
    }

    fn camel(&mut self, name: &str, span: Span, what: &str) {
        if is_camel_case(name) || BUILTIN_EXCEPTIONS.contains(&name) {
            return;
        }
        let fixed = to_camel_case(name);
        let mut d = Diagnostic::new(&E0202, format!("{what} name `{name}` isn't CamelCase"))
            .at(span)
            .label("capitalize each word and nothing else; acronyms count as one word");
        if is_camel_case(&fixed) {
            d = d
                .fix(
                    format!("rename to `{fixed}`"),
                    span,
                    fixed,
                    Applicability::Suggestion,
                )
                .note("uses of the name need the same rename");
        }
        self.out.push(d);
    }

    fn screaming(&mut self, name: &str, span: Span) {
        if is_screaming_case(name) {
            return;
        }
        let fixed = to_screaming_case(name);
        let mut d = Diagnostic::new(&E0203, format!("constant `{name}` isn't SCREAMING_CASE"))
            .at(span)
            .label("constants use capital letters, digits and underscores");
        if is_screaming_case(&fixed) {
            d = d
                .fix(
                    format!("rename to `{fixed}`"),
                    span,
                    fixed,
                    Applicability::Suggestion,
                )
                .note("uses of the name need the same rename");
        }
        self.out.push(d);
    }

    fn params(&mut self, params: &[Param]) {
        for p in params {
            self.snake(&p.name.text, p.name.span, "parameter");
        }
    }

    fn type_params(&mut self, params: &[TypeParam]) {
        for tp in params {
            self.camel(&tp.name.text, tp.name.span, "type parameter");
        }
    }

    fn pattern(&mut self, p: &Pattern) {
        match &p.kind {
            PatternKind::Bind(n) => self.snake(&n.text, n.span, "variable"),
            PatternKind::Destructure { fields, .. } => {
                for (_, f) in fields {
                    self.pattern(f);
                }
            }
            PatternKind::Tuple(ps) => {
                for f in ps {
                    self.pattern(f);
                }
            }
            _ => {}
        }
    }

    /// `decl_level`: a top-level or type-body position, where `Foo = 1` is a constant.
    fn expr(&mut self, e: &Expr, decl_level: bool) {
        match &e.kind {
            ExprKind::Def(d) => {
                let is_operator = !d
                    .name
                    .text
                    .starts_with(|c: char| c.is_ascii_alphabetic() || c == '_');
                if !is_operator {
                    self.snake(&d.name.text, d.name.span, "method");
                }
                self.params(&d.params);
                if let Some(b) = &d.block_param
                    && let Some(n) = &b.name
                {
                    self.snake(&n.text, n.span, "parameter");
                }
                self.type_params(&d.forall);
            }
            ExprKind::TypeDecl(t) => {
                self.camel(&t.name.text, t.name.span, t.keyword.text());
                self.type_params(&t.params);
            }
            ExprKind::Enum(en) => self.camel(&en.name.text, en.name.span, "enum"),
            ExprKind::EnumMember(m) => {
                self.camel(&m.name.text, m.name.span, "enum member");
                if let Some(f) = &m.fields {
                    self.params(f);
                }
            }
            ExprKind::Alias { name, .. } => self.camel(&name.text, name.span, "alias"),
            ExprKind::Lib { name, funs, .. } => {
                self.camel(&name.text, name.span, "lib");
                // A renamed C function's Rain name follows Rain's rules;
                // one that isn't renamed keeps its C name as it is.
                for f in funs.iter().filter(|f| f.c_name.is_some()) {
                    self.snake(&f.name.text, f.name.span, "C function");
                }
            }
            ExprKind::FieldDecl(f) => self.snake(&f.name.text, f.name.span, "field"),
            ExprKind::Assign { target, .. } | ExprKind::OpAssign { target, .. } => {
                match &target.kind {
                    ExprKind::Ident(n) => self.snake(n, target.span, "variable"),
                    ExprKind::Path(p) if decl_level && p.names.len() == 1 => {
                        self.screaming(&p.names[0].text, p.names[0].span)
                    }
                    _ => {}
                }
            }
            ExprKind::LocalDecl { name, .. } => self.snake(&name.text, name.span, "variable"),
            ExprKind::MultiAssign { targets, .. } => {
                for t in targets {
                    if let ExprKind::Ident(n) = &t.kind {
                        self.snake(n, t.span, "variable");
                    }
                }
            }
            ExprKind::Call { block: Some(b), .. } => {
                for p in &b.params {
                    self.snake(&p.name.text, p.name.span, "block parameter");
                }
            }
            ExprKind::Proc { params, .. } => self.params(params),
            ExprKind::CaseIn { arms, .. } => {
                for a in arms {
                    for p in &a.patterns {
                        self.pattern(p);
                    }
                }
            }
            _ => {}
        }
        // `private NAME = value` is a constant where it stands.
        let child_decl_level = matches!(e.kind, ExprKind::TypeDecl(_) | ExprKind::Enum(_))
            || (decl_level && matches!(e.kind, ExprKind::PrivateConst(_)));
        for c in e.children() {
            self.expr(c, child_decl_level);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rain_diagnostics::FileId;

    fn names(src: &str) -> Vec<(String, String)> {
        let p = crate::parse(FileId(0), src);
        assert!(
            p.errors.is_empty(),
            "{:?}",
            p.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
        check(&p.file)
            .into_iter()
            .map(|d| {
                (
                    d.code.id.to_string(),
                    d.fix
                        .map(|f| f.edits[0].replacement.clone())
                        .unwrap_or_default(),
                )
            })
            .collect()
    }

    #[test]
    fn predicates() {
        for ok in ["x", "add_line", "x2", "a_1", "_unused", "_"] {
            assert!(is_snake_case(ok), "{ok}");
        }
        for bad in ["addLine", "Add", "a__b", "a_", "__x"] {
            assert!(!is_snake_case(bad), "{bad}");
        }
        for ok in ["T", "Http", "HttpServer", "Int64", "Utf8", "X509Cert", "Io"] {
            assert!(is_camel_case(ok), "{ok}");
        }
        for bad in [
            "HTTP",
            "IO",
            "HTTPServer",
            "parse_result",
            "Parse_Result",
            "UInt8",
        ] {
            assert!(!is_camel_case(bad), "{bad}");
        }
        for ok in ["MAX", "MAX_SIZE", "V2", "X"] {
            assert!(is_screaming_case(ok), "{ok}");
        }
        assert!(!is_screaming_case("MaxSize"));
    }

    #[test]
    fn conversions() {
        assert_eq!(to_snake_case("wordCount"), "word_count");
        assert_eq!(to_snake_case("HTTPServer"), "http_server");
        assert_eq!(to_camel_case("HTTPServer"), "HttpServer");
        assert_eq!(to_camel_case("parse_result"), "ParseResult");
        assert_eq!(to_camel_case("IO"), "Io");
        assert_eq!(to_screaming_case("MaxSize"), "MAX_SIZE");
    }

    #[test]
    fn checks_declarations() {
        assert_eq!(
            names("def wordCount(maxLen : Int64)\nend"),
            [
                ("E0201".into(), "word_count".into()),
                ("E0201".into(), "max_len".into())
            ]
        );
        assert_eq!(
            names("def isEmpty? : Bool = true"),
            [("E0201".into(), "is_empty?".into())]
        );
        assert_eq!(
            names("class HTTPServer\nend"),
            [("E0202".into(), "HttpServer".into())]
        );
        assert_eq!(
            names("struct S\n  @lineCount : Int64\nend"),
            [("E0201".into(), "line_count".into())]
        );
        assert_eq!(names("MaxSize = 10"), [("E0203".into(), "MAX_SIZE".into())]);
        assert_eq!(names("myVar = 1"), [("E0201".into(), "my_var".into())]);
        assert_eq!(
            names("items.each do |anItem|\nend"),
            [("E0201".into(), "an_item".into())]
        );
        assert_eq!(
            names("enum Color\n  DARK_RED\nend"),
            [("E0202".into(), "DarkRed".into())]
        );
        assert!(names("def +(other : T) : T\nend").is_empty());
        assert!(names("lib LibC\n  fun SDL_Init(flags : UInt32) : Int32\nend").is_empty());
        assert!(names("case x\nin Circle(r) then r\nend").is_empty());
    }
}
