//! The `rain.yml` drop manifest. Format: `docs/manifest.md`.

use crate::yaml::{self, Entry, Node, Value};
use rain_diagnostics::codes::{E0213, E0802, E0803, E0804, E0805, E0806};
use rain_diagnostics::suggest::closest;
use rain_diagnostics::{Applicability, Diagnostic, FileId, SourceMap, Span};

/// Editions this compiler understands, oldest first.
pub const EDITIONS: &[&str] = &["2026"];

/// The edition new drops are created with.
pub const CURRENT_EDITION: &str = "2026";

/// Something a drop may be granted permission to do (SPEC §12).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Capability {
    /// Read files and directories.
    FsRead,
    /// Create, change and delete files.
    FsWrite,
    /// Network connections and listening sockets.
    Net,
    /// Environment variables.
    Env,
    /// Starting processes.
    Exec,
    /// C code and `unsafe` blocks.
    Ffi,
}

impl Capability {
    /// Every capability, in the order the spec lists them.
    pub const ALL: [Capability; 6] = [
        Capability::FsRead,
        Capability::FsWrite,
        Capability::Net,
        Capability::Env,
        Capability::Exec,
        Capability::Ffi,
    ];

    /// The name used in `rain.yml`.
    pub fn name(self) -> &'static str {
        match self {
            Capability::FsRead => "fs.read",
            Capability::FsWrite => "fs.write",
            Capability::Net => "net",
            Capability::Env => "env",
            Capability::Exec => "exec",
            Capability::Ffi => "ffi",
        }
    }

    /// The capability with this `rain.yml` name.
    pub fn from_name(name: &str) -> Option<Capability> {
        Capability::ALL.into_iter().find(|c| c.name() == name)
    }
}

/// A parsed, validated `rain.yml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    /// Drop name, `snake_case`.
    pub name: String,
    /// One of [`EDITIONS`].
    pub edition: String,
    /// Capabilities for this drop's own code, in source order.
    pub capabilities: Vec<Capability>,
    /// Dependencies, in source order.
    pub dependencies: Vec<Dependency>,
    /// `test: jobs:`, how many tests `rain test` runs at once when
    /// `--jobs` isn't given. `None` is one per core.
    pub test_jobs: Option<usize>,
    /// `test: cached: true`: `rain test` skips tests whose inputs haven't
    /// changed since they last passed, as `--cached` does (docs/testing.md,
    /// "Cached tests").
    pub test_cached: bool,
    /// `test: cache_outside: [...]`: the kinds of outside-world use
    /// ([`OUTSIDE_KINDS`]) a cached test may reach and still be skipped.
    pub test_cache_outside: Vec<String>,
    /// `panic: abort`: a panic ends the process, with no unwinding (SPEC
    /// §7); `panic: unwind`, the default, unwinds the fiber.
    pub panic_abort: bool,
    /// `contracts: release: dev-only`: the drop's contract clauses are
    /// checked only in dev and test builds, as if each were marked `dev`
    /// (SPEC §3, "Contracts"); `rain audit` says so. The default,
    /// `release: checked`, keeps them in release builds.
    pub contracts_dev_only: bool,
    /// `doc_examples: false`: the doc-example lint (L0004) isn't reported
    /// for this drop. True, the default, reports it for a library drop.
    pub doc_examples: bool,
    /// `unneeded_clones: false`: the clone lint (L0010) isn't reported for
    /// this drop. True, the default, reports it.
    pub unneeded_clones: bool,
}

/// The `test` mapping's settings.
#[derive(Default)]
struct TestSettings {
    jobs: Option<usize>,
    cached: bool,
    cache_outside: Vec<String>,
}

/// One entry under `dependencies`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dependency {
    /// Name the dependency is required by, `snake_case`.
    pub name: String,
    /// Where the name is written in `rain.yml`.
    pub name_span: Span,
    /// Where it comes from.
    pub source: Source,
    /// Capabilities granted to it. Empty (pure) when omitted.
    pub capabilities: Vec<Capability>,
}

/// Where a dependency's source lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A directory, relative to the manifest.
    Path(String),
    /// A git repository, optionally pinned.
    Git {
        /// Repository URL.
        url: String,
        /// Revision, tag or branch.
        pin: Option<GitPin>,
    },
}

/// How a git dependency is pinned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitPin {
    /// A commit.
    Rev(String),
    /// A tag.
    Tag(String),
    /// A branch.
    Branch(String),
}

const TOP_FIELDS: &[&str] = &[
    "name",
    "edition",
    "capabilities",
    "dependencies",
    "test",
    "panic",
    "doc_examples",
    "unneeded_clones",
    "contracts",
];
const CONTRACT_FIELDS: &[&str] = &["release"];
const DEP_FIELDS: &[&str] = &["path", "git", "rev", "tag", "branch", "capabilities"];
const TEST_FIELDS: &[&str] = &["jobs", "cached", "cache_outside"];

/// What a test can reach of the world outside the program, by kind
/// (docs/testing.md, "Cached tests"): the capabilities, the clock,
/// randomness and the process's surroundings.
pub const OUTSIDE_KINDS: &[&str] = &[
    "fs.read", "fs.write", "net", "env", "exec", "ffi", "time", "random", "process",
];

/// Parses and validates the manifest in `file`. Reports every problem found,
/// not only the first.
pub fn parse(map: &SourceMap, file: FileId) -> Result<Manifest, Vec<Diagnostic>> {
    let text = &map.file(file).text;
    let root = yaml::parse(file, text).map_err(|d| vec![d])?;
    let mut v = Validator {
        file,
        text,
        errors: Vec::new(),
    };
    let manifest = v.manifest(&root);
    match manifest {
        Some(m) if v.errors.is_empty() => Ok(m),
        _ => Err(v.errors),
    }
}

/// Whether `name` is `snake_case`: `[a-z][a-z0-9]*(_[a-z0-9]+)*`.
pub fn is_snake_case(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.split('_').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Best-effort conversion to `snake_case`: `WeatherApp` → `weather_app`,
/// `json-parser` → `json_parser`, `HTTPClient` → `http_client`.
pub fn to_snake_case(name: &str) -> String {
    rain_syntax::naming::words(name).join("_")
}

struct Validator<'a> {
    file: FileId,
    text: &'a str,
    errors: Vec<Diagnostic>,
}

impl Validator<'_> {
    fn manifest(&mut self, root: &Node) -> Option<Manifest> {
        let entries: &[Entry] = match &root.value {
            Value::Map(e) => e,
            Value::Null => &[],
            other => {
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!("rain.yml must be a mapping, found {}", other.kind()),
                    )
                    .at(root.span),
                );
                return None;
            }
        };

        let mut name = None;
        let mut edition = None;
        let mut capabilities = Vec::new();
        let mut dependencies = Vec::new();
        let mut test = TestSettings::default();
        let mut panic_abort = false;
        let mut doc_examples = true;
        let mut unneeded_clones = true;
        let mut contracts_dev_only = false;
        for entry in entries {
            match entry.key.as_str() {
                "name" => name = self.drop_name(&entry.value, "drop name"),
                "edition" => edition = self.edition(&entry.value),
                "capabilities" => capabilities = self.capabilities(&entry.value),
                "dependencies" => dependencies = self.dependencies(&entry.value),
                "test" => test = self.test_settings(&entry.value),
                "panic" => panic_abort = self.panic_setting(&entry.value),
                "doc_examples" => doc_examples = self.boolean(&entry.value, "doc_examples"),
                "unneeded_clones" => {
                    unneeded_clones = self.boolean(&entry.value, "unneeded_clones")
                }
                "contracts" => contracts_dev_only = self.contract_settings(&entry.value),
                _ => self.unknown_field(entry, TOP_FIELDS, "rain.yml"),
            }
        }

        let has = |key: &str| entries.iter().any(|e| e.key == key);
        if !has("name") {
            self.errors.push(
                Diagnostic::new(&E0802, "missing required field `name`")
                    .at(Span::at(self.file, 0))
                    .help("add `name: your_drop` at the top of rain.yml"),
            );
        }
        if !has("edition") {
            let (at, prefix) = self.end_of_file();
            self.errors.push(
                Diagnostic::new(&E0802, "missing required field `edition`")
                    .at(Span::at(self.file, at))
                    .fix(
                        format!("add `edition: \"{CURRENT_EDITION}\"`"),
                        Span::at(self.file, at),
                        format!("{prefix}edition: \"{CURRENT_EDITION}\"\n"),
                        Applicability::Auto,
                    ),
            );
        }
        Some(Manifest {
            name: name?,
            edition: edition?,
            capabilities,
            dependencies,
            test_jobs: test.jobs,
            test_cached: test.cached,
            test_cache_outside: test.cache_outside,
            panic_abort,
            doc_examples,
            unneeded_clones,
            contracts_dev_only,
        })
    }

    /// The `contracts` mapping: whether release builds leave the drop's
    /// clauses out (`release: dev-only`) or check them (`release: checked`,
    /// the default).
    fn contract_settings(&mut self, node: &Node) -> bool {
        let entries = match &node.value {
            Value::Map(e) => e,
            Value::Null => return false,
            other => {
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!("expected a mapping for `contracts`, found {}", other.kind()),
                    )
                    .at(node.span)
                    .help("write `release: dev-only` indented under `contracts:`"),
                );
                return false;
            }
        };
        let mut dev_only = false;
        for entry in entries {
            match entry.key.as_str() {
                "release" => match &entry.value.value {
                    Value::Scalar(s) if s == "dev-only" => dev_only = true,
                    Value::Scalar(s) if s == "checked" => dev_only = false,
                    v => {
                        let found = match v {
                            Value::Scalar(s) => format!("`{s}`"),
                            v => v.kind().to_string(),
                        };
                        self.errors.push(
                            Diagnostic::new(
                                &E0802,
                                format!("expected `checked` or `dev-only` for `contracts: release`, found {found}"),
                            )
                            .at(entry.value.span)
                            .help("`dev-only` leaves the drop's contract clauses out of release builds; `checked`, the default, keeps them (SPEC §3, \"Contracts\")"),
                        );
                    }
                },
                _ => self.unknown_field(entry, CONTRACT_FIELDS, "`contracts`"),
            }
        }
        dev_only
    }

    /// `panic:`, `unwind` (the default) or `abort`; whether it's `abort`.
    fn panic_setting(&mut self, node: &Node) -> bool {
        match &node.value {
            Value::Scalar(s) if s == "abort" => true,
            Value::Scalar(s) if s == "unwind" => false,
            v => {
                let found = match v {
                    Value::Scalar(s) => format!("`{s}`"),
                    v => v.kind().to_string(),
                };
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!("expected `unwind` or `abort` for `panic`, found {found}"),
                    )
                    .at(node.span)
                    .help("`panic: abort` ends the program at any panic, with smaller, faster code; leave it out to unwind the fiber (SPEC §7)"),
                );
                false
            }
        }
    }

    /// The `test` mapping.
    fn test_settings(&mut self, node: &Node) -> TestSettings {
        let entries = match &node.value {
            Value::Map(e) => e,
            Value::Null => return TestSettings::default(),
            other => {
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!("expected a mapping for `test`, found {}", other.kind()),
                    )
                    .at(node.span)
                    .help("write `jobs: 1` indented under `test:`"),
                );
                return TestSettings::default();
            }
        };
        let mut out = TestSettings::default();
        for entry in entries {
            match entry.key.as_str() {
                "jobs" => out.jobs = self.jobs(&entry.value),
                "cached" => out.cached = self.boolean(&entry.value, "test: cached"),
                "cache_outside" => out.cache_outside = self.outside_kinds(&entry.value),
                _ => self.unknown_field(entry, TEST_FIELDS, "`test`"),
            }
        }
        out
    }

    /// `true` or `false`.
    fn boolean(&mut self, node: &Node, what: &str) -> bool {
        match &node.value {
            Value::Scalar(s) if s == "true" => true,
            Value::Scalar(s) if s == "false" => false,
            v => {
                let found = match v {
                    Value::Scalar(s) => format!("`{s}`"),
                    v => v.kind().to_string(),
                };
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!("expected `true` or `false` for `{what}`, found {found}"),
                    )
                    .at(node.span),
                );
                false
            }
        }
    }

    /// `test: cache_outside:`, a list of [`OUTSIDE_KINDS`].
    fn outside_kinds(&mut self, node: &Node) -> Vec<String> {
        let items = match &node.value {
            Value::Seq(items) => items,
            Value::Null => return Vec::new(),
            other => {
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!(
                            "expected a list for `test: cache_outside`, found {}",
                            other.kind()
                        ),
                    )
                    .at(node.span)
                    .help(format!(
                        "for example `cache_outside: [fs.read]`; the kinds are {}",
                        OUTSIDE_KINDS.join(", ")
                    )),
                );
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for item in items {
            let Some(name) = self.string(item, "a kind of outside-world use") else {
                continue;
            };
            if OUTSIDE_KINDS.contains(&name) {
                if !out.iter().any(|x| x == name) {
                    out.push(name.to_string());
                }
            } else {
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!(
                            "unknown kind of outside-world use `{name}` in `test: cache_outside`"
                        ),
                    )
                    .at(item.span)
                    .help(format!("the kinds are {}", OUTSIDE_KINDS.join(", "))),
                );
            }
        }
        out
    }

    /// `test: jobs:`, a whole number of at least 1.
    fn jobs(&mut self, node: &Node) -> Option<usize> {
        let n = match &node.value {
            Value::Scalar(s) => s.parse::<usize>().ok().filter(|&n| n > 0),
            _ => None,
        };
        if n.is_none() {
            let found = match &node.value {
                Value::Scalar(s) => format!("`{s}`"),
                v => v.kind().to_string(),
            };
            self.errors.push(
                Diagnostic::new(
                    &E0802,
                    format!(
                        "expected a whole number of at least 1 for `test: jobs`, found {found}"
                    ),
                )
                .at(node.span)
                .help("`jobs: 1` runs tests one at a time; leave it out for one per core"),
            );
        }
        n
    }

    /// Offset to append at, and a newline to write first if the file lacks one.
    fn end_of_file(&self) -> (usize, &'static str) {
        let prefix = if self.text.is_empty() || self.text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        (self.text.len(), prefix)
    }

    fn string<'n>(&mut self, node: &'n Node, what: &str) -> Option<&'n str> {
        match &node.value {
            Value::Scalar(s) if !s.is_empty() => Some(s),
            other => {
                let found = match other {
                    Value::Scalar(_) => "an empty string",
                    v => v.kind(),
                };
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!("expected a string for {what}, found {found}"),
                    )
                    .at(node.span),
                );
                None
            }
        }
    }

    fn unknown_field(&mut self, entry: &Entry, known: &[&str], place: &str) {
        let mut d = Diagnostic::new(&E0802, format!("unknown field `{}` in {place}", entry.key))
            .at(entry.key_span)
            .note(format!(
                "known fields: {}",
                known
                    .iter()
                    .map(|f| format!("`{f}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        if let Some(s) = closest(&entry.key, known) {
            d = d.label(format!("did you mean `{s}`?")).fix(
                format!("rename to `{s}`"),
                entry.key_span,
                s,
                Applicability::Suggestion,
            );
        }
        self.errors.push(d);
    }

    fn drop_name(&mut self, node: &Node, what: &str) -> Option<String> {
        let name = self.string(node, what)?;
        self.check_name(name, node.span, what)
    }

    fn check_name(&mut self, name: &str, span: Span, what: &str) -> Option<String> {
        if is_snake_case(name) {
            return Some(name.to_string());
        }
        let mut d = Diagnostic::new(&E0803, format!("{what} `{name}` isn't snake_case"))
            .at(span)
            .label(
                "must be lowercase letters, digits and single underscores, starting with a letter",
            );
        let fixed = to_snake_case(name);
        if is_snake_case(&fixed) {
            d = d.fix(
                format!("rename to `{fixed}`"),
                span,
                fixed,
                Applicability::Auto,
            );
        }
        self.errors.push(d);
        None
    }

    fn edition(&mut self, node: &Node) -> Option<String> {
        let edition = self.string(node, "`edition`")?;
        if EDITIONS.contains(&edition) {
            return Some(edition.to_string());
        }
        let known = EDITIONS
            .iter()
            .map(|e| format!("`{e}`"))
            .collect::<Vec<_>>()
            .join(", ");
        self.errors.push(
            Diagnostic::new(&E0804, format!("unknown edition `{edition}`"))
                .at(node.span)
                .label(format!("this compiler knows {known}"))
                .help("if the drop was written for a newer edition, upgrade the compiler")
                .fix(
                    format!("use edition {CURRENT_EDITION}"),
                    node.span,
                    format!("\"{CURRENT_EDITION}\""),
                    Applicability::Suggestion,
                ),
        );
        None
    }

    fn capabilities(&mut self, node: &Node) -> Vec<Capability> {
        let items = match &node.value {
            Value::Seq(items) => items,
            Value::Null => return Vec::new(),
            other => {
                let mut d = Diagnostic::new(
                    &E0802,
                    format!("expected a list for `capabilities`, found {}", other.kind()),
                )
                .at(node.span);
                if let Value::Scalar(s) = other {
                    d = d.fix(
                        "wrap it in a list",
                        node.span,
                        format!("[{s}]"),
                        Applicability::Auto,
                    );
                }
                self.errors.push(d);
                return Vec::new();
            }
        };
        let names: Vec<&str> = Capability::ALL.iter().map(|c| c.name()).collect();
        let mut out: Vec<(Capability, Span)> = Vec::new();
        for item in items {
            let Some(name) = self.string(item, "a capability") else {
                continue;
            };
            match Capability::from_name(name) {
                Some(cap) => {
                    if let Some(&(_, first)) = out.iter().find(|(c, _)| *c == cap) {
                        self.errors.push(
                            Diagnostic::new(&E0805, format!("capability `{name}` is listed twice"))
                                .at(item.span)
                                .label("listed again here")
                                .secondary(first, "first listed here"),
                        );
                    } else {
                        out.push((cap, item.span));
                    }
                }
                None => {
                    let mut d = Diagnostic::new(&E0805, format!("unknown capability `{name}`"))
                        .at(item.span)
                        .note(format!(
                            "capabilities are {}",
                            names
                                .iter()
                                .map(|n| format!("`{n}`"))
                                .collect::<Vec<_>>()
                                .join(", ")
                        ));
                    if name == "fs" {
                        d = d.help("file access is split into `fs.read` and `fs.write`");
                    } else if let Some(s) = closest(name, &names) {
                        d = d.label(format!("did you mean `{s}`?")).fix(
                            format!("use `{s}`"),
                            item.span,
                            s,
                            Applicability::Suggestion,
                        );
                    }
                    self.errors.push(d);
                }
            }
        }
        out.into_iter().map(|(c, _)| c).collect()
    }

    fn dependencies(&mut self, node: &Node) -> Vec<Dependency> {
        let entries = match &node.value {
            Value::Map(e) => e,
            Value::Null => return Vec::new(),
            other => {
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!(
                            "expected a mapping for `dependencies`, found {}",
                            other.kind()
                        ),
                    )
                    .at(node.span)
                    .help(
                        "list each dependency as `name:` with `path:` or `git:` indented under it",
                    ),
                );
                return Vec::new();
            }
        };
        let deps: Vec<Dependency> = entries.iter().filter_map(|e| self.dependency(e)).collect();
        for (i, d) in deps.iter().enumerate() {
            let ns = rain_syntax::naming::to_camel_case(&d.name);
            if let Some(first) = deps[..i]
                .iter()
                .find(|o| rain_syntax::naming::to_camel_case(&o.name) == ns)
            {
                self.errors.push(
                    Diagnostic::new(
                        &E0213,
                        format!(
                            "dependencies `{}` and `{}` would both be the namespace `{ns}`",
                            first.name, d.name
                        ),
                    )
                    .at(d.name_span)
                    .secondary(first.name_span, "also this one")
                    .help("rename one of the dependency keys"),
                );
            }
        }
        deps
    }

    fn dependency(&mut self, entry: &Entry) -> Option<Dependency> {
        let name = self.check_name(&entry.key, entry.key_span, "dependency name");
        let fields: &[Entry] = match &entry.value.value {
            Value::Map(f) => f,
            Value::Null => &[],
            other => {
                self.errors.push(
                    Diagnostic::new(
                        &E0802,
                        format!(
                            "expected a mapping for dependency `{}`, found {}",
                            entry.key,
                            other.kind()
                        ),
                    )
                    .at(entry.value.span)
                    .help("put `path:` or `git:` on an indented line under the dependency's name"),
                );
                return None;
            }
        };

        let mut path = None;
        let mut git = None;
        let mut pins: Vec<(&Entry, GitPin)> = Vec::new();
        let mut capabilities = Vec::new();
        for field in fields {
            match field.key.as_str() {
                "path" => {
                    path = self
                        .string(&field.value, "`path`")
                        .map(|s| (field, s.to_string()))
                }
                "git" => {
                    git = self
                        .string(&field.value, "`git`")
                        .map(|s| (field, s.to_string()))
                }
                "rev" | "tag" | "branch" => {
                    if let Some(s) = self.string(&field.value, &format!("`{}`", field.key)) {
                        let pin = match field.key.as_str() {
                            "rev" => GitPin::Rev(s.to_string()),
                            "tag" => GitPin::Tag(s.to_string()),
                            _ => GitPin::Branch(s.to_string()),
                        };
                        pins.push((field, pin));
                    }
                }
                "capabilities" => capabilities = self.capabilities(&field.value),
                _ => self.unknown_field(field, DEP_FIELDS, &format!("dependency `{}`", entry.key)),
            }
        }

        let has = |key: &str| fields.iter().any(|f| f.key == key);
        let source = match (path, git) {
            (Some((p, _)), Some((g, _))) => {
                self.errors.push(
                    Diagnostic::new(
                        &E0806,
                        format!("dependency `{}` has both `path` and `git`", entry.key),
                    )
                    .at(g.key_span)
                    .secondary(p.key_span, "`path` given here")
                    .help("keep the one the drop should come from"),
                );
                None
            }
            (Some((_, p)), None) => {
                if let Some((field, _)) = pins.first() {
                    self.errors.push(
                        Diagnostic::new(
                            &E0806,
                            format!("`{}` only applies to git dependencies", field.key),
                        )
                        .at(field.key_span)
                        .help("remove it, or use `git:` instead of `path:`"),
                    );
                    None
                } else {
                    Some(Source::Path(p))
                }
            }
            (None, Some((_, url))) => {
                if pins.len() > 1 {
                    let (first, _) = pins[0];
                    let (second, _) = pins[1];
                    self.errors.push(
                        Diagnostic::new(
                            &E0806,
                            format!("dependency `{}` is pinned more than once", entry.key),
                        )
                        .at(second.key_span)
                        .secondary(first.key_span, "already pinned here")
                        .help("give at most one of `rev`, `tag` and `branch`"),
                    );
                    None
                } else {
                    Some(Source::Git {
                        url,
                        pin: pins.pop().map(|(_, p)| p),
                    })
                }
            }
            (None, None) => {
                // A bad `path:` or `git:` value was already reported.
                if !has("path") && !has("git") {
                    self.errors.push(
                        Diagnostic::new(
                            &E0806,
                            format!("dependency `{}` doesn't say where it comes from", entry.key),
                        )
                        .at(entry.key_span)
                        .help("add `path: ../dir` or `git: <url>` under it"),
                    );
                }
                None
            }
        };
        Some(Dependency {
            name: name?,
            name_span: entry.key_span,
            source: source?,
            capabilities,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(text: &str) -> Result<Manifest, Vec<Diagnostic>> {
        let mut map = SourceMap::new();
        let f = map.add("rain.yml", text);
        parse(&map, f)
    }

    fn codes(text: &str) -> Vec<(&'static str, String)> {
        check(text)
            .unwrap_err()
            .into_iter()
            .map(|d| (d.code.id, d.message))
            .collect()
    }

    #[test]
    fn full_manifest() {
        let m = check(
            "name: weather_app\nedition: 2026\ncapabilities: [net, fs.read]\ndependencies:\n  json_parser:\n    path: ../json_parser\n    capabilities: []\n  http_client:\n    git: https://example.com/http\n    tag: v1.0.0\n    capabilities: [net]\n",
        )
        .unwrap();
        assert_eq!(m.name, "weather_app");
        assert_eq!(m.edition, "2026");
        assert_eq!(m.capabilities, [Capability::Net, Capability::FsRead]);
        assert_eq!(m.dependencies.len(), 2);
        assert_eq!(
            m.dependencies[0].source,
            Source::Path("../json_parser".into())
        );
        assert!(m.dependencies[0].capabilities.is_empty());
        assert_eq!(
            m.dependencies[1].source,
            Source::Git {
                url: "https://example.com/http".into(),
                pin: Some(GitPin::Tag("v1.0.0".into()))
            }
        );
        assert_eq!(m.dependencies[1].capabilities, [Capability::Net]);
    }

    #[test]
    fn contracts_setting() {
        let m = check("name: app\nedition: \"2026\"\ncontracts:\n  release: dev-only\n").unwrap();
        assert!(m.contracts_dev_only);
        let m = check("name: app\nedition: \"2026\"\ncontracts:\n  release: checked\n").unwrap();
        assert!(!m.contracts_dev_only);
        let m = check("name: app\nedition: \"2026\"\n").unwrap();
        assert!(!m.contracts_dev_only);
    }

    #[test]
    fn panic_setting() {
        let m = check("name: app\nedition: \"2026\"\npanic: abort\n").unwrap();
        assert!(m.panic_abort);
        let m = check("name: app\nedition: \"2026\"\npanic: unwind\n").unwrap();
        assert!(!m.panic_abort);
        let m = check("name: app\nedition: \"2026\"\n").unwrap();
        assert!(!m.panic_abort);
        let errors = codes("name: app\nedition: \"2026\"\npanic: crash\n");
        assert_eq!(
            errors,
            vec![(
                "E0802",
                "expected `unwind` or `abort` for `panic`, found `crash`".to_string()
            )]
        );
    }

    #[test]
    fn doc_examples_setting() {
        let m = check("name: app\nedition: \"2026\"\n").unwrap();
        assert!(m.doc_examples);
        let m = check("name: app\nedition: \"2026\"\ndoc_examples: true\n").unwrap();
        assert!(m.doc_examples);
        let m = check("name: app\nedition: \"2026\"\ndoc_examples: false\n").unwrap();
        assert!(!m.doc_examples);
        let errors = codes("name: app\nedition: \"2026\"\ndoc_examples: [false]\n");
        assert_eq!(
            errors,
            [(
                "E0802",
                "expected `true` or `false` for `doc_examples`, found a list".to_string()
            )]
        );
    }

    #[test]
    fn test_cache_settings() {
        let m = check(
            "name: app\nedition: \"2026\"\ntest:\n  cached: true\n  cache_outside: [fs.read, time]\n",
        )
        .unwrap();
        assert!(m.test_cached);
        assert_eq!(m.test_cache_outside, ["fs.read", "time"]);
        let m = check("name: app\nedition: \"2026\"\n").unwrap();
        assert!(!m.test_cached);
        let errors =
            codes("name: app\nedition: \"2026\"\ntest:\n  cached: yes\n  cache_outside: [clock]\n");
        assert_eq!(
            errors,
            [
                (
                    "E0802",
                    "expected `true` or `false` for `test: cached`, found `yes`".to_string()
                ),
                (
                    "E0802",
                    "unknown kind of outside-world use `clock` in `test: cache_outside`"
                        .to_string()
                ),
            ]
        );
    }

    #[test]
    fn test_jobs() {
        let m = check("name: app\nedition: \"2026\"\ntest:\n  jobs: 1\n").unwrap();
        assert_eq!(m.test_jobs, Some(1));
        let m = check("name: app\nedition: \"2026\"\ntest:\n").unwrap();
        assert_eq!(m.test_jobs, None);
        let errors = codes("name: app\nedition: \"2026\"\ntest:\n  jobs: 0\n  job: 2\n");
        assert_eq!(
            errors,
            [
                (
                    "E0802",
                    "expected a whole number of at least 1 for `test: jobs`, found `0`".to_string()
                ),
                ("E0802", "unknown field `job` in `test`".to_string()),
            ]
        );
        assert_eq!(
            codes("name: app\nedition: \"2026\"\ntest: 4\n")[0].1,
            "expected a mapping for `test`, found a string"
        );
    }

    #[test]
    fn minimal_manifest() {
        let m = check("name: app\nedition: \"2026\"\n").unwrap();
        assert!(m.capabilities.is_empty() && m.dependencies.is_empty());
        assert_eq!(m.test_jobs, None);
    }

    #[test]
    fn reports_every_error() {
        let errors = codes(
            "name: WeatherApp\nedition: \"2025\"\ncapabilities: [fs, network, net, net]\ndependancies: {}\ndependencies:\n  json-parser:\n    path: ../j\n  a:\n    path: ../a\n    git: https://x\n  b:\n    capabilities: []\n  c:\n    git: https://c\n    tag: v1\n    rev: abc\n  d:\n    path: ../d\n    branch: main\n",
        );
        let ids: Vec<&str> = errors.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            ids,
            [
                "E0803", "E0804", "E0805", "E0805", "E0805", "E0802", "E0803", "E0806", "E0806",
                "E0806", "E0806"
            ],
            "{errors:#?}"
        );
    }

    #[test]
    fn missing_fields_get_fixes() {
        let mut map = SourceMap::new();
        let f = map.add("rain.yml", "name: app");
        let errors = parse(&map, f).unwrap_err();
        assert_eq!(errors.len(), 1);
        let fix = errors[0].fix.as_ref().unwrap();
        assert_eq!(fix.edits[0].replacement, "\nedition: \"2026\"\n");
        assert_eq!(fix.applicability, Applicability::Auto);

        let errors = codes("");
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn typo_suggestions() {
        let errors =
            check("name: app\nedition: \"2026\"\ndependancies: {}\ncapabilities: [nett]\n")
                .unwrap_err();
        assert_eq!(
            errors[0].fix.as_ref().unwrap().edits[0].replacement,
            "dependencies"
        );
        assert_eq!(errors[1].fix.as_ref().unwrap().edits[0].replacement, "net");
    }

    #[test]
    fn wrong_shapes() {
        let errors = check("name: [a]\nedition: \"2026\"\ncapabilities: net\ndependencies: [a]\n")
            .unwrap_err();
        let msgs: Vec<&str> = errors.iter().map(|d| d.message.as_str()).collect();
        assert_eq!(
            msgs,
            [
                "expected a string for drop name, found a list",
                "expected a list for `capabilities`, found a string",
                "expected a mapping for `dependencies`, found a list",
            ]
        );
        assert_eq!(
            errors[1].fix.as_ref().unwrap().edits[0].replacement,
            "[net]"
        );
    }

    #[test]
    fn namespace_collision() {
        let errors = codes(
            "name: app\nedition: \"2026\"\ndependencies:\n  json_2:\n    path: ../a\n  json2:\n    path: ../b\n",
        );
        assert_eq!(
            errors,
            [(
                "E0213",
                "dependencies `json_2` and `json2` would both be the namespace `Json2`".to_string()
            )]
        );
    }

    #[test]
    fn snake_case() {
        for ok in ["a", "app", "json_parser", "h2", "a1_b2"] {
            assert!(is_snake_case(ok), "{ok}");
        }
        for bad in ["", "App", "1a", "_a", "a_", "a__b", "json-parser", "a.b"] {
            assert!(!is_snake_case(bad), "{bad}");
        }
        assert_eq!(to_snake_case("WeatherApp"), "weather_app");
        assert_eq!(to_snake_case("json-parser"), "json_parser");
        assert_eq!(to_snake_case("HTTPClient"), "http_client");
        assert_eq!(to_snake_case("my__app_"), "my_app");
    }
}
