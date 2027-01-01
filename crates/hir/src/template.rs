//! Compile-time templates (SPEC §11): `template("page.ecr")` turns ECR text
//! into Rain statements that append to a string, checked where the call is,
//! so the template sees the caller's variables. `<%= x %>` appends
//! `x.to_s.html_escape`, `<%== x %>` appends `x.to_s`, `<% code %>` is code,
//! `<%# ... %>` is a comment, `<%%` writes `<%` and `%%>` writes `%>`;
//! `<%-` drops the spaces
//! before the tag on its line and `-%>` the line break after it.
//!
//! While generating, a small HTML tokenizer follows the literal text so each
//! `<%= %>` knows where it sits; [`Generated::lints`] lists the ones in a
//! place HTML escaping doesn't protect (E0221 where that is JavaScript or a
//! URL's start, L0006 elsewhere). It is conservative: what it
//! doesn't recognize counts as text, which is never flagged.

use rain_diagnostics::{FileId, Span};

/// One stretch of the generated source and where it came from in the
/// template: copied code keeps its columns, glue points at its tag.
struct Seg {
    g_start: u32,
    g_end: u32,
    t_start: u32,
    t_end: u32,
    verbatim: bool,
}

/// Rain source for a template, and how to find template positions for it.
pub struct Generated {
    /// The statements: `BUF = ""`, appends and code, then `BUF`.
    pub src: String,
    segs: Vec<Seg>,
    file: FileId,
    len: u32,
    /// `<%= %>` tags in a context HTML escaping doesn't protect, in order.
    pub lints: Vec<Lint>,
}

/// One `<%= x %>` in a context HTML escaping doesn't protect (L0006).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lint {
    /// The whole tag, `<%=` to `%>`, in the template.
    pub span: Span,
    /// Where it is.
    pub context: Context,
    /// The attribute it's in, lowercase, when there is one.
    pub attr: String,
}

/// Where in the HTML a `<%= %>` sits, for the ones HTML escaping doesn't
/// protect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    /// Inside `<script>` (other than a JSON type), as JavaScript code.
    Script,
    /// Inside `<style>`.
    Style,
    /// An `on*` attribute's value, which is JavaScript.
    EventHandler,
    /// A `style` attribute's value.
    StyleAttr,
    /// The start of a URL attribute's value (or of a meta refresh's URL).
    Url,
    /// An attribute value without quotes.
    Unquoted,
    /// Where an attribute name goes.
    AttrName,
    /// In a tag's name.
    TagName,
    /// `srcdoc`, whose value is HTML parsed again.
    Srcdoc,
    /// `srcdoc`, inside a tag, `<script>` or `<style>` of the frame's
    /// HTML, where escaping twice doesn't protect it either.
    SrcdocMarkup,
}

impl Lint {
    /// Whether this is an error (E0221) rather than a warning (L0006):
    /// inside `<script>`, an `on*` attribute or at the start of a URL, where
    /// a value that slips through is almost always XSS,
    /// and in `srcdoc`, whose value is decoded once and parsed as the
    /// frame's HTML (W-3).
    pub fn is_error(&self) -> bool {
        matches!(
            self.context,
            Context::Script
                | Context::EventHandler
                | Context::Url
                | Context::Srcdoc
                | Context::SrcdocMarkup
        )
    }

    /// The warning's message and help.
    pub fn message(&self) -> (String, String) {
        let a = &self.attr;
        match self.context {
            Context::Script => (
                "`<%= %>` inside `<script>`: HTML escaping doesn't protect JavaScript (a `\\` at its end escapes the closing quote, and outside a string it runs as code)".into(),
                "put it in a quoted string as `\"<%= x.js_escape %>\"`, or put the data in a `<script type=\"application/json\">` and parse it".into(),
            ),
            Context::Style => (
                "`<%= %>` inside `<style>`: HTML escaping doesn't protect CSS".into(),
                "choose the CSS in code from fixed values, or use a number".into(),
            ),
            Context::EventHandler => (
                format!("`<%= %>` in `{a}`, which is JavaScript: HTML escaping doesn't protect it (the browser decodes `&#39;` back to `'` before running it)"),
                "put it in a quoted string as `'<%= x.js_escape %>'`, or put the value in a `data-` attribute and read it from a script".into(),
            ),
            Context::StyleAttr => (
                "`<%= %>` in a `style` attribute: HTML escaping doesn't protect CSS".into(),
                "choose the CSS in code from fixed values, use a number, or set a `class`".into(),
            ),
            Context::Url => (
                format!("`<%= %>` at the start of the URL in `{a}`: HTML escaping lets `javascript:` URLs through"),
                "write `<%= x.safe_url %>`, which keeps only relative, http, https and mailto URLs, or start the URL in the template (`/users/<%= id %>`)".into(),
            ),
            Context::Unquoted => (
                format!("`<%= %>` in `{a}`'s value without quotes: a space in the value starts another attribute"),
                format!("quote the value: `{a}=\"<%= x %>\"`"),
            ),
            Context::AttrName => (
                "`<%= %>` where an attribute name goes: the value can add any attribute, such as `onmouseover`".into(),
                "write the attribute's name in the template and quote its value (`class=\"<%= x %>\"`), or build the tag in code and write it with `<%== %>`".into(),
            ),
            Context::TagName => (
                "`<%= %>` in a tag name: the value can add attributes, such as `onmouseover`".into(),
                "write the tag name in the template, or choose it in code from fixed names".into(),
            ),
            Context::Srcdoc => (
                "`<%= %>` in `srcdoc`, whose value is decoded once and parsed as the frame's HTML: escaping it once isn't enough".into(),
                "escape it twice: `<%= x.html_escape %>`, which shows the value as text in the frame".into(),
            ),
            Context::SrcdocMarkup => (
                "`<%= %>` inside a tag, `<script>` or `<style>` of `srcdoc`'s HTML: escaping it, even twice, doesn't protect it there".into(),
                "put the value in the frame's text (`<p><%= x.html_escape %></p>`), or give the frame a page of its own with `src`".into(),
            ),
        }
    }
}

impl Generated {
    /// The template span for bytes `start..end` of `src`.
    pub fn map(&self, start: u32, end: u32) -> Span {
        let found = self
            .segs
            .iter()
            .find(|s| s.g_start <= start && start < s.g_end)
            .or_else(|| self.segs.iter().rev().find(|s| s.g_start <= start));
        match found {
            Some(s) if s.verbatim => {
                let a = s.t_start + (start - s.g_start);
                let b = s.t_start + (end.min(s.g_end).max(start) - s.g_start);
                Span::new(self.file, a as usize, b.min(s.t_end) as usize)
            }
            Some(s) => Span::new(self.file, s.t_start as usize, s.t_end as usize),
            None => Span::new(self.file, 0, (self.len.min(1)) as usize),
        }
    }
}

/// Turns template `text` (file `file`) into Rain statements appending to
/// the local `buf`. An unclosed tag is an error: its message and offset.
pub fn generate(text: &str, file: FileId, buf: &str) -> Result<Generated, (String, usize)> {
    let mut g = Generated {
        src: String::new(),
        segs: Vec::new(),
        file,
        len: text.len() as u32,
        lints: Vec::new(),
    };
    let mut html = Html::default();
    glue(&mut g, &format!("{buf} = \"\"\n"), 0, 0);
    let bytes = text.as_bytes();
    let mut lit = String::new();
    let mut lit_start = 0usize;
    let mut pos = 0usize;
    while pos < bytes.len() {
        let Some(off) = text[pos..].find("<%") else {
            lit.push_str(&text[pos..].replace("%%>", "%>"));
            break;
        };
        let k = pos + off;
        lit.push_str(&text[pos..k].replace("%%>", "%>"));
        if text[k..].starts_with("<%%") {
            lit.push_str("<%");
            pos = k + 3;
            continue;
        }
        let mut cs = k + 2;
        let trim_left = text[cs..].starts_with('-');
        if trim_left {
            cs += 1;
        }
        let kind = if text[cs..].starts_with("==") {
            cs += 2;
            "raw"
        } else if text[cs..].starts_with('=') {
            cs += 1;
            "out"
        } else if text[cs..].starts_with('#') {
            "comment"
        } else {
            "code"
        };
        let Some(close) = text[cs..].find("%>") else {
            return Err(("this tag has no closing `%>`".into(), k));
        };
        let j = cs + close;
        let trim_right = j > cs && bytes[j - 1] == b'-';
        let ce = if trim_right { j - 1 } else { j };
        if trim_left {
            let kept = lit.trim_end_matches([' ', '\t']).len();
            if kept == 0 || lit[..kept].ends_with('\n') {
                lit.truncate(kept);
            }
        }
        html.feed(&lit);
        flush(&mut g, &mut lit, buf, lit_start, k);
        let code = &text[cs..ce];
        if kind == "out"
            && let Some(context) = html.context(code)
        {
            g.lints.push(Lint {
                span: Span::new(file, k, j + 2),
                context,
                attr: html.attr.clone(),
            });
        }
        if kind == "out" || kind == "raw" {
            html.output();
        }
        match kind {
            "out" | "raw" => {
                glue(&mut g, &format!("{buf} << ("), k, j + 2);
                verbatim(&mut g, code, cs);
                let tail = if kind == "out" {
                    ").to_s.html_escape\n"
                } else {
                    ").to_s\n"
                };
                glue(&mut g, tail, k, j + 2);
            }
            "code" => {
                verbatim(&mut g, code, cs);
                glue(&mut g, "\n", k, j + 2);
            }
            _ => {}
        }
        pos = j + 2;
        if trim_right {
            if text[pos..].starts_with("\r\n") {
                pos += 2;
            } else if text[pos..].starts_with('\n') {
                pos += 1;
            }
        }
        lit_start = pos;
    }
    let end = bytes.len();
    flush(&mut g, &mut lit, buf, lit_start, end);
    glue(&mut g, &format!("{buf}\n"), end, end);
    Ok(g)
}

/// Appends pending literal text as one `<<` of a string literal.
fn flush(g: &mut Generated, lit: &mut String, buf: &str, from: usize, to: usize) {
    if lit.is_empty() {
        return;
    }
    let mut s = format!("{buf} << \"");
    for c in lit.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '#' => s.push_str("\\#"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            '\t' => s.push_str("\\t"),
            c => s.push(c),
        }
    }
    s.push_str("\"\n");
    glue(g, &s, from, to);
    lit.clear();
}

fn glue(g: &mut Generated, s: &str, t_start: usize, t_end: usize) {
    let start = g.src.len() as u32;
    g.src.push_str(s);
    g.segs.push(Seg {
        g_start: start,
        g_end: g.src.len() as u32,
        t_start: t_start as u32,
        t_end: t_end.max(t_start) as u32,
        verbatim: false,
    });
}

fn verbatim(g: &mut Generated, code: &str, t_start: usize) {
    let start = g.src.len() as u32;
    g.src.push_str(code);
    g.segs.push(Seg {
        g_start: start,
        g_end: g.src.len() as u32,
        t_start: t_start as u32,
        t_end: (t_start + code.len()) as u32,
        verbatim: true,
    });
}

/// Where the HTML tokenizer is (a small part of the HTML standard's).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum St {
    #[default]
    Text,
    TagName,
    BeforeAttr,
    AttrName,
    AfterAttrName,
    BeforeValue,
    /// In an attribute's value: its quote, or none.
    Value(Option<u8>),
    /// Inside `<script>`, `<style>`, `<textarea>` and the like, up to the
    /// closing tag.
    RawText,
    Comment,
    /// `<!DOCTYPE ...>`, `<?...>` and other bogus comments, up to `>`.
    Bogus,
}

/// Elements whose content isn't parsed as tags until their closing tag.
const RAW_ELEMENTS: &[&str] = &[
    "script", "style", "textarea", "title", "xmp", "iframe", "noembed", "noframes", "noscript",
];

/// Attributes whose value is a URL (Go's html/template's list, plus
/// `xlink:href` and `srcset`).
const URL_ATTRS: &[&str] = &[
    "action",
    "archive",
    "background",
    "cite",
    "classid",
    "codebase",
    "data",
    "formaction",
    "href",
    "icon",
    "longdesc",
    "manifest",
    "ping",
    "poster",
    "profile",
    "src",
    "srcset",
    "usemap",
    "xlink:href",
    "xmlns",
];

/// `<script type>` values that are data, not JavaScript.
const DATA_SCRIPTS: &[&str] = &[
    "application/json",
    "application/ld+json",
    "importmap",
    "speculationrules",
];

/// The HTML context of a template's literal text, followed as it is
/// generated. Tags (`<% %>`) between literal pieces are taken as written in
/// order, so branches and loops read as their text runs.
#[derive(Default)]
struct Html {
    st: St,
    /// The tag being read or last read, lowercase.
    tag: String,
    end_tag: bool,
    /// The attribute being read, lowercase.
    attr: String,
    /// Its value so far; a template output counts as [`OUTPUT`].
    value: String,
    /// The tag has `http-equiv="refresh"`.
    refresh: bool,
    /// The tag's `type`, lowercase.
    script_type: String,
    /// The raw-text element we're inside.
    raw: String,
    /// Inside `<script>` holding data (JSON), not code.
    data_script: bool,
    /// Inside `<script>`: 0 as usual, 1 after `<!--` (the HTML standard's
    /// "script data escaped" state), 2 after `<!--<script>` ("double
    /// escaped"), where `</script>` doesn't end the element.
    script_esc: u8,
    /// Characters read since `<!--` began a comment (`<!-->` ends it).
    comment_len: u32,
    /// A character reference being read in an event handler's value: the
    /// browser decodes it before the JavaScript runs.
    ent: String,
    js: Js,
}

/// Stands for a template output in [`Html::value`].
const OUTPUT: char = '\u{fffc}';

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0c)
}

impl Html {
    fn feed(&mut self, s: &str) {
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let c = b[i];
            let rest = &b[i + 1..];
            match self.st {
                St::Text => {
                    if c == b'<' {
                        if rest.starts_with(b"!--") {
                            self.st = St::Comment;
                            self.comment_len = 0;
                            i += 4;
                            continue;
                        }
                        match rest.first() {
                            Some(x) if x.is_ascii_alphabetic() => self.start_tag(false),
                            Some(b'/') if rest.get(1).is_some_and(u8::is_ascii_alphabetic) => {
                                self.start_tag(true);
                                i += 2;
                                continue;
                            }
                            Some(b'!' | b'?' | b'/') => self.st = St::Bogus,
                            _ => {}
                        }
                    }
                }
                St::TagName => match c {
                    _ if is_space(c) || c == b'/' => self.st = St::BeforeAttr,
                    b'>' => self.end_of_tag(),
                    _ => self.tag.push(c.to_ascii_lowercase() as char),
                },
                St::BeforeAttr => match c {
                    _ if is_space(c) || c == b'/' => {}
                    b'>' => self.end_of_tag(),
                    _ => self.start_attr(c),
                },
                St::AttrName => match c {
                    _ if is_space(c) => self.st = St::AfterAttrName,
                    b'/' => self.attr_done(St::BeforeAttr),
                    b'=' => self.st = St::BeforeValue,
                    b'>' => {
                        self.attr_done(St::BeforeAttr);
                        self.end_of_tag();
                    }
                    _ => self.attr.push(c.to_ascii_lowercase() as char),
                },
                St::AfterAttrName => match c {
                    _ if is_space(c) => {}
                    b'=' => self.st = St::BeforeValue,
                    b'/' => self.attr_done(St::BeforeAttr),
                    b'>' => {
                        self.attr_done(St::BeforeAttr);
                        self.end_of_tag();
                    }
                    _ => {
                        self.attr_done(St::BeforeAttr);
                        self.start_attr(c);
                    }
                },
                St::BeforeValue => match c {
                    _ if is_space(c) => {}
                    b'"' | b'\'' => {
                        self.value.clear();
                        self.js = Js::default();
                        self.st = St::Value(Some(c));
                    }
                    b'>' => {
                        self.attr_done(St::BeforeAttr);
                        self.end_of_tag();
                    }
                    _ => {
                        self.value.clear();
                        self.js = Js::default();
                        self.st = St::Value(None);
                        self.value_char(c);
                    }
                },
                St::Value(Some(q)) => {
                    if c == q {
                        self.attr_done(St::BeforeAttr);
                    } else {
                        self.value_char(c);
                    }
                }
                St::Value(None) => match c {
                    _ if is_space(c) => self.attr_done(St::BeforeAttr),
                    b'>' => {
                        self.attr_done(St::BeforeAttr);
                        self.end_of_tag();
                    }
                    _ => self.value_char(c),
                },
                St::RawText => {
                    let n = self.raw.len();
                    let mut closes = c == b'<'
                        && rest.first() == Some(&b'/')
                        && rest.len() > n
                        && rest[1..=n].eq_ignore_ascii_case(self.raw.as_bytes())
                        && rest
                            .get(n + 1)
                            .is_none_or(|&x| is_space(x) || x == b'/' || x == b'>');
                    if self.raw == "script" {
                        // The HTML standard's script data states: `<!--`
                        // escapes, `<script` inside that hides the next
                        // `</script>`, and `-->` ends both.
                        let opens = c == b'<'
                            && rest.len() > 6
                            && rest[..6].eq_ignore_ascii_case(b"script")
                            && rest
                                .get(6)
                                .is_none_or(|&x| is_space(x) || x == b'/' || x == b'>');
                        match self.script_esc {
                            0 if c == b'<' && rest.starts_with(b"!--") => self.script_esc = 1,
                            1 | 2 if c == b'-' && rest.starts_with(b"->") => self.script_esc = 0,
                            1 if opens => self.script_esc = 2,
                            2 if closes => {
                                self.script_esc = 1;
                                closes = false;
                            }
                            _ => {}
                        }
                    }
                    if closes {
                        let raw = std::mem::take(&mut self.raw);
                        self.start_tag(true);
                        self.tag = raw;
                        i += 2 + n;
                        continue;
                    }
                    self.js.feed(c);
                }
                St::Comment => {
                    // `<!-->` and `<!--->` are whole comments (abrupt
                    // closings), as browsers read them.
                    let first = self.comment_len == 0;
                    self.comment_len = self.comment_len.saturating_add(1);
                    if first && c == b'>' {
                        self.st = St::Text;
                        i += 1;
                        continue;
                    }
                    if first && c == b'-' && rest.first() == Some(&b'>') {
                        self.st = St::Text;
                        i += 2;
                        continue;
                    }
                    if c == b'-' && (rest.starts_with(b"->") || rest.starts_with(b"-!>")) {
                        self.st = St::Text;
                        i += if rest[1] == b'!' { 4 } else { 3 };
                        continue;
                    }
                }
                St::Bogus => {
                    if c == b'>' {
                        self.st = St::Text;
                    }
                }
            }
            i += 1;
        }
    }

    fn start_tag(&mut self, end: bool) {
        self.st = St::TagName;
        self.tag.clear();
        self.end_tag = end;
        self.refresh = false;
        self.script_type.clear();
    }

    fn start_attr(&mut self, c: u8) {
        self.attr.clear();
        self.attr.push(c.to_ascii_lowercase() as char);
        self.value.clear();
        self.st = St::AttrName;
    }

    fn value_char(&mut self, c: u8) {
        self.value
            .push(if c.is_ascii() { c as char } else { '\u{80}' });
        if !(self.attr.len() > 2 && self.attr.starts_with("on")) {
            self.js.feed(c);
            return;
        }
        // An event handler's value is decoded before it runs, so
        // `&#39;` is a quote to the JavaScript.
        if self.ent.is_empty() {
            if c == b'&' {
                self.ent.push('&');
            } else {
                self.js.feed(c);
            }
            return;
        }
        self.ent.push(c as char);
        if c == b';' {
            match decode_ref(&self.ent[1..self.ent.len() - 1]) {
                Some(d) => {
                    let mut buf = [0u8; 4];
                    for &b in d.encode_utf8(&mut buf).as_bytes() {
                        self.js.feed(b);
                    }
                }
                None => self.flush_ent(),
            }
            self.ent.clear();
        } else if !(c.is_ascii_alphanumeric() || c == b'#') || self.ent.len() > 32 {
            self.flush_ent();
        }
    }

    /// Feeds a character reference that didn't decode as it was written.
    fn flush_ent(&mut self) {
        let ent = std::mem::take(&mut self.ent);
        for &b in ent.as_bytes() {
            self.js.feed(b);
        }
    }

    /// The attribute ended: remember what later outputs in the tag depend on.
    fn attr_done(&mut self, next: St) {
        let v = self.value.trim_matches(|c: char| c.is_ascii_whitespace());
        if self.tag == "meta" && self.attr == "http-equiv" && v.eq_ignore_ascii_case("refresh") {
            self.refresh = true;
        }
        if self.attr == "type" {
            self.script_type = v.to_ascii_lowercase();
        }
        self.value.clear();
        self.ent.clear();
        self.st = next;
    }

    fn end_of_tag(&mut self) {
        self.st = St::Text;
        if !self.end_tag && RAW_ELEMENTS.contains(&self.tag.as_str()) {
            self.st = St::RawText;
            self.raw = self.tag.clone();
            self.data_script = DATA_SCRIPTS.contains(&self.script_type.as_str());
            self.script_esc = 0;
            self.js = Js::default();
        }
    }

    /// A `<%= code %>` here: the context, when HTML escaping doesn't
    /// protect it and `code` isn't one of the helpers that does.
    fn context(&self, code: &str) -> Option<Context> {
        let code = code.trim_end();
        let js_ok = code.ends_with(".js_escape") && self.js.in_string();
        match self.st {
            St::Text | St::Comment | St::Bogus => None,
            St::TagName => Some(Context::TagName),
            St::BeforeAttr | St::AttrName | St::AfterAttrName => Some(Context::AttrName),
            St::BeforeValue | St::Value(None) => Some(Context::Unquoted),
            St::RawText => match self.raw.as_str() {
                "script" if !self.data_script && !js_ok => Some(Context::Script),
                "style" => Some(Context::Style),
                _ => None,
            },
            St::Value(Some(_)) => {
                let a = self.attr.as_str();
                let v = self
                    .value
                    .trim_start_matches(|c: char| c.is_ascii_whitespace() || c < ' ');
                if a.len() > 2 && a.starts_with("on") {
                    (!js_ok).then_some(Context::EventHandler)
                } else if a == "style" {
                    Some(Context::StyleAttr)
                } else if a == "srcdoc" {
                    if srcdoc_markup(&self.value) {
                        Some(Context::SrcdocMarkup)
                    } else {
                        (!code.ends_with(".html_escape")).then_some(Context::Srcdoc)
                    }
                } else if code.ends_with(".safe_url") {
                    None
                } else if matches!(self.tag.as_str(), "animate" | "set")
                    && matches!(a, "to" | "from" | "by" | "values")
                {
                    // SVG animation can set an `href` to the value
                    // (`<animate attributeName="href" values="...">`), so
                    // any value here may become a link's URL.
                    Some(Context::Url)
                } else if URL_ATTRS.contains(&a) {
                    let start = scheme_open(v)
                        || (a == "srcset" && v.rsplit(',').next().is_some_and(scheme_open));
                    start.then_some(Context::Url)
                } else if self.tag == "meta" && a == "content" && self.refresh {
                    let v: String = v
                        .chars()
                        .filter(|c| !c.is_ascii_whitespace())
                        .collect::<String>()
                        .to_ascii_lowercase();
                    let start =
                        v.is_empty() || v.ends_with("url=") || v.ends_with(';') || v.ends_with(',');
                    start.then_some(Context::Url)
                } else {
                    None
                }
            }
        }
    }

    /// A `<%= %>` or `<%== %>` was written here.
    fn output(&mut self) {
        self.flush_ent();
        match self.st {
            St::BeforeValue => {
                self.value.clear();
                self.value.push(OUTPUT);
                self.st = St::Value(None);
            }
            St::Value(_) => self.value.push(OUTPUT),
            _ => {}
        }
    }
}

/// Whether a URL whose text so far is `v` can still get its scheme from
/// what comes next: nothing yet but spaces, controls and character
/// references a browser drops, or letters that begin `javascript`,
/// `vbscript` or `data` (`href="java<%= x %>"`). Browsers decode
/// references and drop leading spaces and controls, and tabs and line
/// breaks anywhere, before reading the scheme.
fn scheme_open(v: &str) -> bool {
    let d = decode_refs(v);
    let t: String = d
        .chars()
        .skip_while(|&c| c <= ' ')
        .filter(|&c| !matches!(c, '\t' | '\n' | '\r'))
        .collect::<String>()
        .to_ascii_lowercase();
    t.is_empty()
        || (t.chars().all(|c| c.is_ascii_alphabetic())
            && ["javascript", "vbscript", "data"]
                .iter()
                .any(|s| s.starts_with(t.as_str())))
}

/// Whether a `srcdoc` value whose text so far is `v` is, once decoded as
/// the attribute is, inside a tag of the frame's HTML (an attribute's
/// value or name) or inside its `<script>` or `<style>`: places where the
/// value escaped twice is still read as more than text (a `javascript:`
/// URL, JavaScript, CSS). Only the frame's text is safe with
/// `.html_escape` (W-3).
///
fn srcdoc_markup(v: &str) -> bool {
    let d = decode_refs(v).to_ascii_lowercase();
    let after = |open: Option<usize>, close: Option<usize>| match (open, close) {
        (Some(o), Some(c)) => o > c,
        (Some(_), None) => true,
        _ => false,
    };
    after(d.rfind('<'), d.rfind('>'))
        || ["script", "style"]
            .iter()
            .any(|t| after(d.rfind(&format!("<{t}")), d.rfind(&format!("</{t}"))))
}

/// `v` with the character references a browser would decode decoded
/// (numeric ones, and the named ones a URL's start or JavaScript cares
/// about); others are kept as written.
fn decode_refs(v: &str) -> String {
    let mut out = String::new();
    let mut rest = v;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let end = after.find(';').filter(|&e| e <= 32);
        match end.and_then(|e| decode_ref(&after[..e]).map(|c| (e, c))) {
            Some((e, c)) => {
                out.push(c);
                rest = &after[e + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The character `&NAME;` stands for, for numeric references and a few
/// named ones.
fn decode_ref(name: &str) -> Option<char> {
    if let Some(num) = name.strip_prefix('#') {
        let n = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return Some(char::from_u32(n).unwrap_or('\u{fffd}'));
    }
    Some(match name {
        "Tab" => '\t',
        "NewLine" => '\n',
        "nbsp" => '\u{a0}',
        "quot" | "QUOT" => '"',
        "apos" => '\'',
        "amp" | "AMP" => '&',
        "lt" | "LT" => '<',
        "gt" | "GT" => '>',
        "grave" => '`',
        "bsol" => '\\',
        "colon" => ':',
        "sol" => '/',
        "quest" => '?',
        "num" => '#',
        "lpar" => '(',
        "rpar" => ')',
        "dollar" => '$',
        "lbrace" | "lcub" => '{',
        "rbrace" | "rcub" => '}',
        _ => return None,
    })
}

/// Whether JavaScript text so far ends inside a quoted string. Regular
/// expression literals aren't recognized. `${...}` in a template literal is
/// code (security audit 2026-11-14, W-2), up to eight deep; past that the
/// text counts as never in a string.
#[derive(Clone, Copy, Default)]
struct Js {
    quote: Option<u8>,
    escaped: bool,
    line_comment: bool,
    block_comment: bool,
    prev: u8,
    /// Open braces inside each `${` being read, innermost last.
    braces: [u16; 8],
    depth: u8,
    lost: bool,
}

impl Js {
    fn feed(&mut self, c: u8) {
        let prev = std::mem::replace(&mut self.prev, c);
        if self.line_comment {
            self.line_comment = c != b'\n' && c != b'\r';
            return;
        }
        if self.block_comment {
            if prev == b'*' && c == b'/' {
                self.block_comment = false;
                self.prev = 0;
            }
            return;
        }
        match self.quote {
            Some(q) => {
                if self.escaped {
                    self.escaped = false;
                    // `\${` is text, not a substitution.
                    self.prev = 0;
                } else if q == b'`' && c == b'{' && prev == b'$' {
                    if (self.depth as usize) < self.braces.len() {
                        self.braces[self.depth as usize] = 0;
                        self.depth += 1;
                    } else {
                        self.lost = true;
                    }
                    self.quote = None;
                } else if c == b'\\' {
                    self.escaped = true;
                } else if c == q || ((c == b'\n' || c == b'\r') && q != b'`') {
                    self.quote = None;
                }
            }
            None => match c {
                b'{' if self.depth > 0 => {
                    let top = &mut self.braces[self.depth as usize - 1];
                    *top = top.saturating_add(1);
                }
                b'}' if self.depth > 0 => {
                    let top = &mut self.braces[self.depth as usize - 1];
                    if *top == 0 {
                        self.depth -= 1;
                        self.quote = Some(b'`');
                    } else {
                        *top -= 1;
                    }
                }
                b'"' | b'\'' | b'`' => self.quote = Some(c),
                b'/' if prev == b'/' => self.line_comment = true,
                b'*' if prev == b'/' => {
                    self.block_comment = true;
                    self.prev = 0;
                }
                _ => {}
            },
        }
    }

    fn in_string(&self) -> bool {
        self.quote.is_some() && !self.escaped && !self.lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(t: &str) -> String {
        generate(t, FileId(0), "b").expect("generates").src
    }

    #[test]
    fn literal_and_tags() {
        assert_eq!(
            src("<h1><%= t %></h1>\n"),
            "b = \"\"\nb << \"<h1>\"\nb << ( t ).to_s.html_escape\nb << \"</h1>\\n\"\nb\n"
        );
        assert_eq!(src("<%== x %>"), "b = \"\"\nb << ( x ).to_s\nb\n");
        assert_eq!(
            src("a<%# note %>b"),
            "b = \"\"\nb << \"a\"\nb << \"b\"\nb\n"
        );
        assert_eq!(src("<%% #{x}"), "b = \"\"\nb << \"<% \\#{x}\"\nb\n");
        assert_eq!(src("a %%> b"), "b = \"\"\nb << \"a %> b\"\nb\n");
    }

    #[test]
    fn trimming() {
        assert_eq!(
            src("<ul>\n  <%- xs.each do |x| -%>\n<li></li>\n<%- end -%>\n</ul>"),
            "b = \"\"\nb << \"<ul>\\n\"\n xs.each do |x| \nb << \"<li></li>\\n\"\n end \nb << \"</ul>\"\nb\n"
        );
    }

    #[test]
    fn unclosed() {
        assert!(generate("<%= x", FileId(0), "b").is_err());
    }

    fn contexts(t: &str) -> Vec<Context> {
        let g = generate(t, FileId(0), "b").expect("generates");
        g.lints.iter().map(|l| l.context).collect()
    }

    #[test]
    fn html_contexts() {
        use Context::*;
        assert_eq!(contexts("<p><%= x %></p>"), []);
        assert_eq!(contexts("<a href=\"<%= x %>\">"), [Url]);
        assert_eq!(contexts("<a href=\"/u/<%= x %>\" title=\"<%= x %>\">"), []);
        assert_eq!(contexts("<a href=\"<%= x.safe_url %>\">"), []);
        assert_eq!(contexts("<a href=\"<%== x %>\">"), []);
        assert_eq!(contexts("<a href=<%= x %>>"), [Unquoted]);
        assert_eq!(contexts("<a b <%= x %>>"), [AttrName]);
        assert_eq!(contexts("<a b=\"1\"<%= x %>>"), [AttrName]);
        assert_eq!(contexts("<h<%= x %>>"), [TagName]);
        assert_eq!(contexts("</h<%= x %>>"), [TagName]);
        assert_eq!(contexts("<a onclick=\"f('<%= x %>')\">"), [EventHandler]);
        assert_eq!(contexts("<a onclick=\"f('<%= x.js_escape %>')\">"), []);
        assert_eq!(
            contexts("<a onclick=\"f(<%= x.js_escape %>)\">"),
            [EventHandler]
        );
        assert_eq!(contexts("<a style='<%= x %>'>"), [StyleAttr]);
        assert_eq!(contexts("<iframe srcdoc='<%= x %>'>"), [Srcdoc]);
        assert_eq!(contexts("<iframe srcdoc='<%= x.html_escape %>'>"), []);
        // Escaping twice only protects the frame's text.
        assert_eq!(
            contexts("<iframe srcdoc=\"<a href='<%= x.html_escape %>'>\">"),
            [SrcdocMarkup]
        );
        assert_eq!(
            contexts("<iframe srcdoc=\"&lt;a href=&quot;<%= x.html_escape %>&quot;&gt;\">"),
            [SrcdocMarkup]
        );
        assert_eq!(
            contexts("<iframe srcdoc=\"<script>f('<%= x.html_escape %>')</script>\">"),
            [SrcdocMarkup]
        );
        assert_eq!(
            contexts("<iframe srcdoc=\"<style>a{}</style><p><%= x.html_escape %></p>\">"),
            []
        );
        // An error, not a warning (W-3).
        let g = generate("<iframe srcdoc=\"<p><%= x %></p>\">", FileId(0), "b").expect("generates");
        assert!(g.lints.iter().all(|l| l.context == Srcdoc && l.is_error()));
        assert_eq!(g.lints.len(), 1);
        assert_eq!(contexts("<style>a{<%= x %>}</style><p><%= x %>"), [Style]);
        assert_eq!(contexts("<!-- <script> <%= x %> -->"), []);
        assert_eq!(contexts("<!DOCTYPE html><p class=\"<%= x %>\">"), []);
        assert_eq!(contexts("<textarea><a href=<%= x %>></textarea>"), []);
        assert_eq!(contexts("a < b <%= x %> <= c"), []);
    }

    #[test]
    fn script_contexts() {
        use Context::*;
        assert_eq!(contexts("<script>f(<%= x %>)</script><%= x %>"), [Script]);
        assert_eq!(contexts("<script>f(\"<%= x.js_escape %>\")</script>"), []);
        assert_eq!(contexts("<script>f(`<%= x.js_escape %>`)</script>"), []);
        assert_eq!(
            contexts("<script>f(\"\\\"\", <%= x.js_escape %>)</script>"),
            [Script]
        );
        assert_eq!(
            contexts("<script>// it's\nf(<%= x.js_escape %>)</script>"),
            [Script]
        );
        assert_eq!(
            contexts("<script>/* it's */f(<%= x.js_escape %>)</script>"),
            [Script]
        );
        assert_eq!(
            contexts("<script>'a\nf(<%= x.js_escape %>)</script>"),
            [Script]
        );
        assert_eq!(contexts("<script>\"</SCRIPT ><%= x %>"), []);
        assert_eq!(contexts("<script>\"</scripts><%= x %>"), [Script]);
        assert_eq!(contexts("<script type=\"\"><%= x %></script>"), [Script]);
        assert_eq!(
            contexts("<script type=\"module\"><%= x %></script>"),
            [Script]
        );
        assert_eq!(
            contexts("<script type=application/json><%= x %></script>"),
            []
        );
        assert_eq!(
            contexts("<script type=\"Application/LD+JSON\"><%= x %></script>"),
            []
        );
    }

    #[test]
    fn url_starts() {
        use Context::*;
        assert_eq!(contexts("<a href=\" <%= x %>\">"), [Url]);
        assert_eq!(contexts("<a href=\"<%= x %><%= y %>\">"), [Url]);
        assert_eq!(contexts("<img srcset=\"a 1x, <%= x %> 2x\">"), [Url]);
        assert_eq!(contexts("<img srcset=\"a 1x, b<%= x %> 2x\">"), []);
        assert_eq!(
            contexts("<meta http-equiv=refresh content=\"0; URL = <%= x %>\">"),
            [Url]
        );
        assert_eq!(
            contexts("<meta http-equiv=refresh content=\"0;url=/a?<%= x %>\">"),
            []
        );
        assert_eq!(contexts("<meta name=x content=\"<%= x %>\">"), []);
        // The tag's attributes don't leak into the next tag.
        assert_eq!(
            contexts("<meta http-equiv=refresh><meta content=\"<%= x %>\">"),
            []
        );
        assert_eq!(
            contexts("<a <% if a %>href=\"/x\"<% end %> title=\"<%= x %>\">"),
            []
        );
    }

    /// Places the tokenizer read as text or a started URL while a browser
    /// runs the value (security audit 2026-11-14, W-2; each was run in
    /// Chromium from a rendered template).
    #[test]
    fn audit_holes() {
        use Context::*;
        // `<!-->` and `<!--->` are whole (empty) comments.
        assert_eq!(contexts("<!--> <a href=\"<%= x %>\">"), [Url]);
        assert_eq!(contexts("<!---> <a href=\"<%= x %>\">"), [Url]);
        assert_eq!(contexts("<!-- a --> <p><%= x %>"), []);
        // In `<script>`, `<!--<script>` hides the next `</script>`.
        assert_eq!(
            contexts("<script><!--<script></script>\n<%= x %>\n</script>"),
            [Script]
        );
        assert_eq!(contexts("<script><!-- f() --></script><p><%= x %>"), []);
        assert_eq!(contexts("<script><!--<script>--></script><p><%= x %>"), []);
        assert_eq!(contexts("<script><!-- f() </script><p><%= x %>"), []);
        // Character references and a scheme begun in the template.
        assert_eq!(contexts("<a href=\"&#32;<%= x %>\">"), [Url]);
        assert_eq!(contexts("<a href=\"&NewLine;&Tab;<%= x %>\">"), [Url]);
        assert_eq!(contexts("<a href=\"java<%= x %>\">"), [Url]);
        assert_eq!(contexts("<a href=\"JavaScript<%= x %>\">"), [Url]);
        assert_eq!(contexts("<a href=\"&#106;<%= x %>\">"), [Url]);
        assert_eq!(contexts("<a href=\"page-<%= x %>\">"), []);
        assert_eq!(contexts("<a href=\"&#47;u/<%= x %>\">"), []);
        // SVG animation that can set a link's URL.
        assert_eq!(
            contexts("<svg><a><animate attributeName=\"href\" values=\"<%= x %>\"/></a></svg>"),
            [Url]
        );
        assert_eq!(
            contexts("<svg><set attributeName=\"href\" to=\"<%= x %>\"/></svg>"),
            [Url]
        );
        assert_eq!(
            contexts("<svg><set attributeName=\"href\" to=\"<%= x.safe_url %>\"/></svg>"),
            []
        );
        // `${...}` in a template literal is code.
        assert_eq!(
            contexts("<script>f(`a ${<%= x.js_escape %>}`)</script>"),
            [Script]
        );
        assert_eq!(
            contexts("<script>f(`a ${g({b: 1})} <%= x.js_escape %>`)</script>"),
            []
        );
        // An event handler's text is decoded before it runs.
        assert_eq!(
            contexts("<a onclick=\"f('&#39;<%= x.js_escape %>')\">"),
            [EventHandler]
        );
        assert_eq!(
            contexts("<a onclick=\"f(&quot;<%= x.js_escape %>&quot;)\">"),
            []
        );
        assert_eq!(
            contexts("<a onclick=\"a &amp;&amp; f('<%= x.js_escape %>')\">"),
            []
        );
    }

    #[test]
    fn lint_spans_are_the_tag() {
        let g = generate("<a href=\"<%= u %>\">", FileId(2), "b").expect("generates");
        let l = &g.lints[0];
        assert_eq!((l.span.start, l.span.end, l.attr.as_str()), (9, 17, "href"));
    }

    #[test]
    fn maps_code_back() {
        let g = generate("ab<%= name %>", FileId(3), "b").expect("generates");
        let at = g.src.find("name").expect("copied") as u32;
        let sp = g.map(at, at + 4);
        assert_eq!((sp.start, sp.end), (6, 10));
    }
}
