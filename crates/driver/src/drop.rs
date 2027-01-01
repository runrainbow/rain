//! Loading a drop: its manifest, entry file, and every file reached through
//! `require`, following the rules in SPEC §3 "Files and requires".
//!
//! Checked here: required files exist and stay inside `src/`, required drops
//! are dependencies, the entry file exists, only the entry file has
//! statements, and every file under `src/` is reached. Whether a file uses
//! only names from files it requires directly needs name resolution and is
//! checked from M2.

use crate::manifest::{self, Manifest, Source};
use rain_diagnostics::codes::{
    E0001, E0210, E0211, E0212, E0214, E0217, E0218, E0219, E0220, E0807, E0808, E0809, E0810,
    L0001,
};
use rain_diagnostics::suggest::closest;
use rain_diagnostics::{Applicability, Diagnostic, FileId, SourceMap, Span};
use rain_syntax::ast;
use std::path::{Component, Path, PathBuf};

/// A parsed source file in a drop.
pub struct DropFile {
    /// Its id in the source map.
    pub id: FileId,
    /// Path as shown in messages.
    pub path: PathBuf,
    /// The syntax tree.
    pub ast: std::rc::Rc<ast::File>,
    /// Files of the same drop it requires directly (normalized paths).
    pub requires: Vec<PathBuf>,
    /// Drops it requires directly, by name.
    pub drop_requires: Vec<String>,
    /// Templates it reads: the path as written, the loaded file and where
    /// it is (watched by `rain dev`).
    pub templates: Vec<(String, FileId, PathBuf)>,
    /// Its `embed` and `embed_text` calls, each pattern once, with the
    /// files they matched (SPEC §11).
    pub embeds: Vec<crate::embed::EmbedCall>,
}

/// A loaded drop.
#[derive(Default)]
pub struct Drop {
    /// Drop name.
    pub name: String,
    /// Namespace: the name in CamelCase.
    pub namespace: String,
    /// Files in the order they were reached, entry first.
    pub files: Vec<DropFile>,
    /// Its `rain.yml`, if it has one (a single file run on its own doesn't).
    pub manifest: Option<Manifest>,
    /// A standard drop (`require "http"`), embedded in the compiler.
    pub std: bool,
    /// Its folder (where its `rain.yml` is), for a drop with one.
    pub root: Option<PathBuf>,
    /// Where it is, for its interface file's name ([`crate::iface::paths`]):
    /// its folder's canonical path, or `std`.
    pub place: Option<String>,
    /// Its `rain.yml` in the source map.
    pub manifest_file: Option<FileId>,
    /// Its interface file, if one was found for it (docs/interfaces.md),
    /// up to date or not: its records serve the check cache either way.
    pub interface: Option<std::rc::Rc<crate::iface::Loaded>>,
    /// Its files' trees came from [`Drop::interface`], not from parsing.
    pub from_interface: bool,
    /// Its interface hash ([`crate::iface::hashes`]): what other drops
    /// see of it, once loaded with interface files.
    pub iface_hash: String,
    /// The hash of all its declarations, private ones included: what its
    /// own records are keyed by.
    pub decl_hash: String,
    /// The `test/` folder's drop (`NAME_test`).
    pub tests: bool,
}

/// Everything loaded for one `rain check`.
#[derive(Default)]
pub struct Project {
    /// All source files, including `rain.yml` files.
    pub map: SourceMap,
    /// The checked drop first, then its dependencies.
    pub drops: Vec<Drop>,
    /// Problems found, in a stable order.
    pub diagnostics: Vec<Diagnostic>,
    /// The core library, when loaded with interface files (which it may
    /// come from too); else the checker loads it.
    pub core: Option<Drop>,
}

/// Loads the drop at `path`: a directory inside a drop, its `rain.yml`, or a
/// single `.rn` file (a one-file drop).
/// The main drop's `panic: abort` (rain.yml), from its last load: what
/// `crate::panic_abort` falls back on without `--panic`.
pub static MAIN_PANIC_ABORT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn load(path: &Path) -> Project {
    load_with(path, &mut ParseCache::default())
}

/// [`load`], reusing (and filling) `cache`.
pub fn load_with(path: &Path, cache: &mut ParseCache) -> Project {
    load_inner(path, cache, false)
}

/// [`load`], reading dependencies (and the core library and standard
/// drops) from their interface files where those are up to date
/// (docs/interfaces.md): their files aren't parsed. For `rain check`,
/// `rain build`, `rain run` and `rain test`.
pub fn load_with_interfaces(path: &Path) -> Project {
    load_full(path, &mut ParseCache::default(), false, Mode::checking())
}

/// [`load_with`] with interface files ([`load_with_interfaces`]).
pub fn load_with_interfaces_cached(path: &Path, cache: &mut ParseCache) -> Project {
    load_full(path, cache, false, Mode::checking())
}

/// [`load_tests`] with interface files ([`load_with_interfaces`]).
pub fn load_tests_with_interfaces(path: &Path) -> Project {
    load_full(path, &mut ParseCache::default(), true, Mode::checking())
}

/// [`load_with_interfaces`] reading every drop from source: when a drop's
/// interface file turned out not to load into the program after all.
pub fn load_from_source(path: &Path, tests: bool) -> Project {
    load_full(path, &mut ParseCache::default(), tests, Mode::Source)
}

/// How a load treats interface files.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// As before them: the core library is left to the checker.
    Plain,
    /// For checking: the core library is loaded, each drop's interface
    /// hash worked out, but every drop is read from source.
    Source,
    /// For checking, with dependencies read from interface files.
    Interfaces,
}

impl Mode {
    /// [`Mode::Interfaces`], unless `RAIN_INTERFACES=0`.
    fn checking() -> Mode {
        if crate::iface::enabled() {
            Mode::Interfaces
        } else {
            Mode::Source
        }
    }
}

/// [`load`] for `rain test`: also loads the drop's `test/` folder (SPEC
/// §14, decided for M11) as a drop of its own named `NAME_test`, whose
/// files see only the main drop's public API (they require it without
/// saying so). Its tests run with the main drop's. `test/corpus/` holds
/// fuzzing inputs, not code.
pub fn load_tests(path: &Path) -> Project {
    load_inner(path, &mut ParseCache::default(), true)
}

/// [`load`] for `rain update`: resolves git dependencies again (all of
/// them, or those named) instead of using the commits in `rain.lock`, and
/// writes the new lockfile. Also returns the lockfile's entries before.
pub fn load_updating(
    path: &Path,
    names: Option<std::collections::BTreeSet<String>>,
) -> (
    Project,
    std::collections::BTreeMap<String, crate::lock::Entry>,
) {
    UPDATE.with(|u| *u.borrow_mut() = Some(names));
    let old = find_manifest(path)
        .and_then(|m| m.parent().map(Path::to_path_buf))
        .and_then(|root| crate::lock::Lock::read(&root).ok())
        .map(|l| l.entries)
        .unwrap_or_default();
    let p = load_inner(path, &mut ParseCache::default(), false);
    UPDATE.with(|u| *u.borrow_mut() = None);
    (p, old)
}

thread_local! {
    /// Set by [`load_updating`] for the load it runs.
    static UPDATE: std::cell::RefCell<Option<Option<std::collections::BTreeSet<String>>>> =
        const { std::cell::RefCell::new(None) };
}

/// The name of a drop's `test/` folder drop.
pub fn test_drop_name(main: &str) -> String {
    format!("{main}_test")
}

/// One `require` of the file `rain context` describes.
pub struct ContextRequire {
    /// The path or name as written.
    pub text: String,
    /// The string literal.
    pub span: Span,
    /// What it names, or `None` when it can't be loaded (the error is in
    /// the project's diagnostics, at `span`).
    pub target: Option<RequireTarget>,
}

/// What a `require` names.
pub enum RequireTarget {
    /// A file of the same drop (normalized path, as loaded).
    File(PathBuf),
    /// A dependency, by name.
    Drop(String),
    /// A standard drop, by name.
    Std(String),
}

/// What [`load_context`] loaded.
pub struct ContextLoad {
    /// The file's drop first (with the file as its only entry, so files
    /// it doesn't reach aren't loaded), then what it requires.
    pub project: Project,
    /// The file, if it could be read.
    pub entry: Option<FileId>,
    /// Its requires in the order written, each once. When the file doesn't
    /// parse, lines `require "..."` the parser missed are added.
    pub requires: Vec<ContextRequire>,
    /// Each drop with a `rain.yml`, by name: its folder as loaded.
    pub roots: Vec<(String, PathBuf)>,
}

/// Loads what `rain context FILE` needs: `file` as the entry of its drop
/// (the drop whose `rain.yml` is above it, else a one-file drop), the files
/// it reaches through requires, and the drops they require. Writes
/// nothing: `rain.lock` is read, not updated.
pub fn load_context(file: &Path) -> ContextLoad {
    let mut l = Loader {
        interfaces: false,
        no_interface: false,
        map: SourceMap::new(),
        drops: Vec::new(),
        diagnostics: Vec::new(),
        loaded_roots: Vec::new(),
        cache: ParseCache::default(),
        main_root: None,
        lock: None,
        roots: Vec::new(),
        context: Some((normalize(file), Vec::new())),
    };
    let root = project_root(file);
    if root == file {
        let dir = file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        l.load_files(
            "main",
            vec![file.to_path_buf()],
            &dir,
            None,
            None,
            false,
            None,
        );
    } else {
        l.load_manifest_drop_from(&root.join("rain.yml"), None, Some(file));
    }
    l.check_cycles();
    let entry = l.drops.first().and_then(|d| {
        d.files
            .iter()
            .find(|f| f.path == normalize(file))
            .map(|f| f.id)
    });
    let mut requires = l.context.take().map(|c| c.1).unwrap_or_default();
    requires.sort_by_key(|r| r.span.start);
    ContextLoad {
        project: Project {
            map: l.map,
            drops: l.drops,
            diagnostics: l.diagnostics,
            core: None,
        },
        entry,
        requires,
        roots: l.roots,
    }
}

fn load_inner(path: &Path, cache: &mut ParseCache, tests: bool) -> Project {
    load_full(path, cache, tests, Mode::Plain)
}

fn load_full(path: &Path, cache: &mut ParseCache, tests: bool, mode: Mode) -> Project {
    let interfaces = mode == Mode::Interfaces;
    let mut l = Loader {
        interfaces,
        no_interface: false,
        map: SourceMap::new(),
        drops: Vec::new(),
        diagnostics: Vec::new(),
        loaded_roots: Vec::new(),
        cache: std::mem::take(cache),
        main_root: None,
        lock: None,
        roots: Vec::new(),
        context: None,
    };
    if path.extension().is_some_and(|e| e == "rn") {
        let name = path
            .file_stem()
            .map_or("main".into(), |s| s.to_string_lossy().into_owned());
        // A file named like a standard drop (`log.rn`) mustn't hide it from
        // its own `require "log"`.
        let name = if crate::core::is_std_drop(&name) {
            "main".to_string()
        } else {
            name
        };
        let dir = path.parent().map_or_else(
            || PathBuf::from("."),
            |p| {
                if p.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    p.to_path_buf()
                }
            },
        );
        l.load_files(
            &name,
            vec![path.to_path_buf()],
            &dir,
            None,
            None,
            false,
            None,
        );
    } else {
        l.load_manifest_drop(path, None);
    }
    l.check_cycles();
    if tests {
        l.load_test_folder();
    }
    if let Some(lock) = &mut l.lock
        && let Err(e) = lock.finish()
    {
        l.diagnostics.push(Diagnostic::new(
            &E0807,
            format!("can't write `{}`: {}", display(&lock.file), io_reason(&e)),
        ));
    }
    *cache = l.cache;
    let mut project = Project {
        map: l.map,
        drops: l.drops,
        diagnostics: l.diagnostics,
        core: None,
    };
    if mode != Mode::Plain {
        let (core, diags) = crate::core::load_with(&mut project.map, interfaces);
        project.diagnostics.extend(diags);
        project.core = Some(core);
        crate::iface::settle(&mut project);
        crate::iface::report(&project);
    }
    project
}

struct Loader {
    /// Dependencies may come from their interface files.
    interfaces: bool,
    /// While the `test/` folder loads: not from interface files.
    no_interface: bool,
    map: SourceMap,
    drops: Vec<Drop>,
    diagnostics: Vec<Diagnostic>,
    loaded_roots: Vec<PathBuf>,
    cache: ParseCache,
    /// The main drop's folder (where its `rain.yml` is).
    main_root: Option<PathBuf>,
    /// The main drop's `rain.lock`, read before its dependencies load.
    lock: Option<crate::lock::Lock>,
    /// Each drop with a `rain.yml`, by name: its folder as loaded.
    roots: Vec<(String, PathBuf)>,
    /// For [`load_context`]: the file it describes, and its requires.
    context: Option<(PathBuf, Vec<ContextRequire>)>,
}

/// Files parsed by earlier loads (`rain dev` keeps one): a file whose text
/// and place in the source map are unchanged isn't parsed again.
#[derive(Default)]
pub struct ParseCache {
    files: std::collections::BTreeMap<String, Parsed>,
}

/// A file as parsed: where it was in the source map, its text, its tree,
/// and what parsing and the naming checks reported.
struct Parsed {
    id: FileId,
    /// The file's modification time and size when it was read: an
    /// unchanged stamp means its text is still `text`.
    stamp: Option<(std::time::SystemTime, u64)>,
    text: String,
    ast: std::rc::Rc<ast::File>,
    diagnostics: Vec<Diagnostic>,
    syntax_errors: bool,
}

/// Removes `.` components and resolves `..` lexically.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // `a/..` is `.`; `..` past the start stays (`../x`), and
                // past `/` stays at `/`.
                let at_parent = matches!(out.components().next_back(), Some(Component::ParentDir));
                if out.as_os_str().is_empty() || at_parent {
                    out.push("..");
                } else {
                    out.pop();
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn display(path: &Path) -> String {
    normalize(path).to_string_lossy().replace('\\', "/")
}

/// `.rn` files under `dir`, sorted.
fn rn_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            rn_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rn") {
            out.push(p);
        }
    }
}

impl Loader {
    /// Finds and validates `rain.yml`, then loads the drop's files.
    /// `required_at` is the `require` that led here, for errors.
    fn load_manifest_drop(
        &mut self,
        path: &Path,
        required: Option<(Span, &str)>,
    ) -> Option<String> {
        self.load_manifest_drop_from(path, required, None)
    }

    /// [`Loader::load_manifest_drop`], with `entry` instead of the drop's
    /// own entry file when given (`rain context`): only what it reaches is
    /// loaded.
    fn load_manifest_drop_from(
        &mut self,
        path: &Path,
        required: Option<(Span, &str)>,
        entry: Option<&Path>,
    ) -> Option<String> {
        let required_at = required.map(|(s, _)| s);
        let manifest_path = if path.is_dir() {
            match find_manifest(path) {
                Some(p) => p,
                None => {
                    let shown = display(&path.join("rain.yml"));
                    let mut d = Diagnostic::new(
                        &E0001,
                        format!("can't read `{shown}`: no such file"),
                    )
                    .help("run inside a drop (a directory with rain.yml), or pass a path to one");
                    if let Some(s) = required_at {
                        d = d.at(s);
                    }
                    self.diagnostics.push(d);
                    return None;
                }
            }
        } else {
            path.to_path_buf()
        };
        let text = match std::fs::read_to_string(&manifest_path) {
            Ok(t) => t,
            Err(e) => {
                let mut d = Diagnostic::new(
                    &E0001,
                    format!(
                        "can't read `{}`: {}",
                        display(&manifest_path),
                        io_reason(&e)
                    ),
                );
                if let Some(s) = required_at {
                    d = d.at(s);
                }
                self.diagnostics.push(d);
                return None;
            }
        };
        let file = self.map.add(display(&manifest_path), text);
        let m = match manifest::parse(&self.map, file) {
            Ok(m) => m,
            Err(errors) => {
                self.diagnostics.extend(errors);
                return None;
            }
        };
        if required_at.is_none() {
            MAIN_PANIC_ABORT.store(m.panic_abort, std::sync::atomic::Ordering::Relaxed);
        }
        let root = manifest_path.parent().map_or_else(
            || PathBuf::from("."),
            |p| {
                if p.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    p.to_path_buf()
                }
            },
        );
        if self.lock.is_none() && required_at.is_none() {
            match crate::lock::Lock::read(&root) {
                Ok(mut lock) => {
                    lock.update = UPDATE.with(|u| u.borrow().clone());
                    self.lock = Some(lock);
                }
                Err(msg) => {
                    self.diagnostics.push(
                        Diagnostic::new(&E0808, msg)
                            .help("delete rain.lock and it will be written again"),
                    );
                    self.lock = Some(crate::lock::Lock {
                        file: root.join("rain.lock"),
                        ..crate::lock::Lock::default()
                    });
                }
            }
        }
        let name = m.name.clone();
        // Drops are told apart by name, and capabilities are granted by
        // name (SPEC §12): a dependency listed under one name whose
        // rain.yml says another, or a second folder with a loaded drop's
        // name, would get another drop's grant (security review
        // 2026-10-30).
        if let Some((span, want)) = required {
            let clash = if name != want {
                Some(format!(
                    "the dependency `{want}` is a drop named `{name}` (its rain.yml at `{}`)",
                    display(&manifest_path)
                ))
            } else if crate::core::is_std_drop(&name) {
                // A dependency named like a standard drop is refused
                // wherever it is, not only when something else asks for the
                // standard drop: a reader seeing `require "uri"` then
                // always knows which drop it is (security audit 2026-11-14,
                // W-1, option 6b).
                Some(format!(
                    "`{name}` is a standard drop, so a dependency can't take its name (its rain.yml at `{}`)",
                    display(&manifest_path)
                ))
            } else if self.drops.iter().any(|d| d.name == name) {
                Some(format!(
                    "another folder is already the drop `{name}`; `{}` can't be too",
                    display(&manifest_path)
                ))
            } else {
                None
            };
            if let Some(msg) = clash {
                self.diagnostics.push(
                    Diagnostic::new(&E0809, msg)
                        .at(span)
                        .help("list each dependency under the `name` in its own rain.yml, and give each drop its own name"),
                );
                return None;
            }
        }
        self.roots.push((name.clone(), root.clone()));
        if required.is_none() {
            // A dependency that requires the main drop back finds it
            // loaded: a cycle (E0810), not a second drop of its name.
            self.loaded_roots
                .push(std::fs::canonicalize(&root).unwrap_or(root.clone()));
        }
        let src = root.join("src");
        if let Some(entry) = entry {
            // Bounded by `src/` when it's there, else by its own folder.
            let src = if normalize(entry).starts_with(normalize(&src)) {
                src
            } else {
                entry
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
            };
            let at = self.drops.len();
            self.load_files(
                &name,
                vec![entry.to_path_buf()],
                &src,
                Some(&m),
                Some(&root),
                false,
                Some(file),
            );
            self.drops[at].manifest = Some(m);
            self.main_root = Some(root);
            return Some(name);
        }
        if !src.is_dir() {
            // A manifest without sources (for example the compiler's own
            // repository before the stdlib exists) has nothing more to check.
            self.drops.push(Drop {
                namespace: rain_syntax::naming::to_camel_case(&name),
                name: name.clone(),
                files: Vec::new(),
                manifest: Some(m),
                std: false,
                root: Some(root.clone()),
                manifest_file: Some(file),
                ..Drop::default()
            });
            return Some(name);
        }
        let main = src.join("main.rn");
        let lib = src.join(format!("{name}.rn"));
        let entry = match (main.is_file(), lib.is_file()) {
            (true, false) => main,
            (false, true) => lib,
            (true, true) => {
                self.diagnostics.push(
                    Diagnostic::new(
                        &E0214,
                        format!("drop `{name}` has both `{}` and `{}`", display(&main), display(&lib)),
                    )
                    .at(Span::at(file, 0))
                    .help("keep `src/main.rn` for a program or `src/<name>.rn` for a library, not both"),
                );
                return Some(name);
            }
            (false, false) => {
                self.diagnostics.push(
                    Diagnostic::new(&E0214, format!("drop `{name}` has no entry file"))
                        .at(Span::at(file, 0))
                        .help(format!(
                            "add `{}` for a program or `{}` for a library",
                            display(&main),
                            display(&lib)
                        )),
                );
                return Some(name);
            }
        };
        let at = self.drops.len();
        self.load_files(
            &name,
            vec![entry],
            &src,
            Some(&m),
            Some(&root),
            true,
            Some(file),
        );
        self.drops[at].manifest = Some(m);
        // The drop the command started from: its dependencies are loaded
        // while its files are, so the first drop to finish isn't it.
        if required_at.is_none() && self.main_root.is_none() {
            self.main_root = Some(root);
        }
        Some(name)
    }

    /// Loads the main drop's `test/` folder, if it has one, as a drop of
    /// its own (see [`load_tests`]).
    fn load_test_folder(&mut self) {
        let (Some(root), Some(main)) = (self.main_root.clone(), self.drops.first()) else {
            return;
        };
        let main_name = main.name.clone();
        let manifest = main.manifest.clone();
        let dir = root.join("test");
        let mut entries = Vec::new();
        rn_files(&dir, &mut entries);
        let corpus = normalize(&dir.join("corpus"));
        entries.retain(|p| !normalize(p).starts_with(&corpus));
        if entries.is_empty() {
            return;
        }
        let at = self.drops.len();
        self.no_interface = true;
        self.load_files(
            &test_drop_name(&main_name),
            entries,
            &dir,
            manifest.as_ref(),
            Some(&root),
            false,
            None,
        );
        self.no_interface = false;
        for f in &mut self.drops[at].files {
            if !f.drop_requires.contains(&main_name) {
                f.drop_requires.push(main_name.clone());
            }
        }
    }

    /// Loads files from `entries` through relative requires. `src` bounds
    /// where they may live; `check_unreached` reports `.rn` files under
    /// `src` that nothing requires. Only the first entry may have
    /// statements, and only when there is one.
    #[allow(clippy::too_many_arguments)]
    fn load_files(
        &mut self,
        name: &str,
        entries: Vec<PathBuf>,
        src: &Path,
        manifest: Option<&Manifest>,
        root: Option<&Path>,
        check_unreached: bool,
        manifest_file: Option<FileId>,
    ) {
        let mut files: Vec<DropFile> = Vec::new();
        // A dependency's interface file, if it has one: its trees stand
        // for its files while each one's text is what it was written from.
        let place = root.map(crate::iface::place_of);
        let candidate = if self.interfaces && !self.no_interface && !self.drops.is_empty() {
            place.as_deref().and_then(|p| crate::iface::read(name, p))
        } else {
            None
        };
        let manifest_hash =
            manifest_file.map(|m| crate::iface::hash(self.map.file(m).text.as_bytes()));
        let mut usable = candidate
            .as_ref()
            .is_some_and(|c| c.header().manifest_hash == manifest_hash);
        let mut from_tree: Vec<usize> = Vec::new();
        let single = entries.len() == 1;
        let mut queue: std::collections::VecDeque<PathBuf> =
            entries.iter().map(|e| normalize(e)).collect();
        let mut seen: std::collections::BTreeSet<PathBuf> = queue.iter().cloned().collect();
        let mut deps_to_load: Vec<(PathBuf, Span, String)> = Vec::new();
        let mut std_to_load: Vec<(String, Span)> = Vec::new();
        let src_norm = normalize(src);
        while let Some(path) = queue.pop_front() {
            let key = display(&path);
            let stamp = std::fs::metadata(&path)
                .ok()
                .and_then(|m| Some((m.modified().ok()?, m.len())));
            let known = self
                .cache
                .files
                .get(&key)
                .filter(|c| stamp.is_some() && c.stamp == stamp)
                .map(|c| c.text.clone());
            let read = match known {
                Some(t) => Ok(t),
                None => std::fs::read_to_string(&path),
            };
            let text = match read {
                Ok(t) => t,
                Err(e) => {
                    self.diagnostics.push(Diagnostic::new(
                        &E0001,
                        format!("can't read `{}`: {}", display(&path), io_reason(&e)),
                    ));
                    continue;
                }
            };
            let id = self.map.add(key.clone(), text);
            let saved_tree = candidate.as_ref().filter(|_| usable).and_then(|c| {
                let k = files.len();
                let meta = c.header().files.get(k)?;
                let text = &self.map.file(id).text;
                (meta.path == crate::iface::rel_path(&path, root)
                    && meta.text_hash == crate::iface::hash(text.as_bytes()))
                .then(|| c.tree(k, id, text))
                .flatten()
            });
            if saved_tree.is_none() {
                usable = false;
            }
            let reuse = self
                .cache
                .files
                .get(&key)
                .filter(|c| c.id == id && c.text == self.map.file(id).text);
            let (tree, file_diags, had_syntax_errors) = match (saved_tree, reuse) {
                (Some(t), _) => {
                    from_tree.push(files.len());
                    (std::rc::Rc::new(t), Vec::new(), false)
                }
                (None, reuse) => match reuse {
                    Some(c) => (
                        std::rc::Rc::clone(&c.ast),
                        c.diagnostics.clone(),
                        c.syntax_errors,
                    ),
                    None => {
                        let parsed = rain_syntax::parse(id, &self.map.file(id).text);
                        let had = !parsed.errors.is_empty();
                        let mut d = parsed.errors;
                        d.extend(rain_syntax::naming::check(&parsed.file));
                        d.sort_by_key(|d| d.span.map(|s| (s.start, s.end)));
                        let tree = std::rc::Rc::new(parsed.file);
                        self.cache.files.insert(
                            key,
                            Parsed {
                                id,
                                stamp,
                                text: self.map.file(id).text.clone(),
                                ast: std::rc::Rc::clone(&tree),
                                diagnostics: d.clone(),
                                syntax_errors: had,
                            },
                        );
                        (tree, d, had)
                    }
                },
            };
            self.diagnostics.extend(file_diags);
            let is_entry = single && files.is_empty();
            let dir = path
                .parent()
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
            let mut requires = Vec::new();
            let mut drop_requires = Vec::new();
            let context_entry =
                files.is_empty() && self.context.as_ref().is_some_and(|(p, _)| *p == path);
            // `rain context` on a file that doesn't parse: requires the
            // parser missed, from lines that are only `require "..."`.
            let mut scanned = Vec::new();
            if context_entry && had_syntax_errors {
                let written: Vec<&str> = tree
                    .items
                    .iter()
                    .filter_map(|i| match &i.kind {
                        ast::ExprKind::Require { path, .. } => Some(path.as_str()),
                        _ => None,
                    })
                    .collect();
                for (req, span) in scan_requires(id, &self.map.file(id).text) {
                    if !written.contains(&req.as_str()) {
                        scanned.push(ast::Expr {
                            kind: ast::ExprKind::Require {
                                path: req,
                                path_span: span,
                            },
                            span,
                        });
                    }
                }
            }
            for item in tree.items.iter().chain(&scanned) {
                match &item.kind {
                    ast::ExprKind::Require {
                        path: req,
                        path_span,
                    } => {
                        let target = self.resolve(req, *path_span, &dir, &src_norm, manifest, root);
                        if context_entry
                            && let Some((_, list)) = &mut self.context
                            && !list.iter().any(|r| r.text == *req)
                        {
                            list.push(ContextRequire {
                                text: req.clone(),
                                span: *path_span,
                                target: target.as_ref().map(|t| match t {
                                    Target::File(p) => RequireTarget::File(p.clone()),
                                    Target::Drop(_) => RequireTarget::Drop(req.clone()),
                                    Target::Std => RequireTarget::Std(req.clone()),
                                }),
                            });
                        }
                        if let Some(target) = target {
                            match target {
                                Target::File(p) => {
                                    requires.push(p.clone());
                                    if seen.insert(p.clone()) {
                                        queue.push_back(p);
                                    }
                                }
                                Target::Drop(dir) => {
                                    drop_requires.push(req.clone());
                                    deps_to_load.push((dir, *path_span, req.clone()));
                                }
                                Target::Std => {
                                    drop_requires.push(req.clone());
                                    std_to_load.push((req.clone(), *path_span));
                                }
                            }
                        }
                    }
                    _ if !is_entry && !had_syntax_errors && !item.is_declaration() => {
                        self.diagnostics.push(
                            Diagnostic::new(&E0212, "only the entry file can contain statements")
                                .at(item.span)
                                .label("a statement in a required file")
                                .help("move it into the entry file, or into a method the entry file calls"),
                        );
                    }
                    _ => {}
                }
            }
            let mut calls = Vec::new();
            for item in &tree.items {
                template_calls(item, &mut calls);
            }
            let mut templates = Vec::new();
            for (lit, span) in calls {
                if templates
                    .iter()
                    .any(|(l, _, _): &(String, FileId, PathBuf)| *l == lit)
                {
                    continue;
                }
                let tpath = normalize(&dir.join(&lit));
                if let Err(why) = template_inside(&lit, &tpath, root.unwrap_or(src)) {
                    self.diagnostics.push(
                        Diagnostic::new(&E0218, why)
                            .at(span)
                            .label("outside the drop")
                            .help("templates are read when the program is built, so they must be files inside the drop's folder"),
                    );
                    continue;
                }
                match std::fs::read_to_string(&tpath) {
                    Ok(text) => {
                        let tid = self.map.add(display(&tpath), text);
                        templates.push((lit, tid, tpath));
                    }
                    Err(e) => self.diagnostics.push(
                        Diagnostic::new(
                            &E0217,
                            format!(
                                "can't read template `{}`: {}",
                                display(&tpath),
                                io_reason(&e)
                            ),
                        )
                        .at(span)
                        .label("no such template")
                        .help("the path is relative to this file, like `require \"./x\"`"),
                    ),
                }
            }
            let mut calls = Vec::new();
            for item in &tree.items {
                embed_calls(item, &mut calls);
            }
            let mut embeds: Vec<crate::embed::EmbedCall> = Vec::new();
            for (lit, text, span) in calls {
                if embeds.iter().any(|e| e.pattern == lit && e.text == text) {
                    continue;
                }
                match crate::embed::resolve(&dir, &lit, text, name, root.unwrap_or(src)) {
                    Ok(call) => embeds.push(call),
                    Err(e) => {
                        let (code, label) = if e.missing {
                            (&E0219, "nothing to embed")
                        } else {
                            (&E0220, "can't embed this")
                        };
                        self.diagnostics.push(
                            Diagnostic::new(code, e.message)
                                .at(span)
                                .label(label)
                                .help("patterns are relative to this file, use `Dir.glob`'s syntax and stay inside the drop's folder"),
                        );
                    }
                }
            }
            files.push(DropFile {
                id,
                path,
                ast: tree,
                requires,
                drop_requires,
                templates,
                embeds,
            });
        }

        if check_unreached {
            let mut all = Vec::new();
            rn_files(src, &mut all);
            for p in all {
                let n = normalize(&p);
                if !seen.contains(&n) {
                    let text = std::fs::read_to_string(&p).unwrap_or_default();
                    let id = self.map.add(display(&p), text);
                    self.diagnostics.push(
                        Diagnostic::new(&L0001, format!("`{}` is never required", display(&p)))
                            .at(Span::at(id, 0))
                            .help("require it from the file that uses it, or delete it"),
                    );
                }
            }
        }

        // The interface file stands for the drop only if every file it
        // lists was reached, and nothing else; files already given its
        // trees are parsed after all if it doesn't.
        if usable
            && candidate
                .as_ref()
                .is_some_and(|c| c.header().files.len() != files.len())
        {
            usable = false;
        }
        if !usable {
            for i in from_tree {
                let f = &mut files[i];
                let parsed = rain_syntax::parse(f.id, &self.map.file(f.id).text);
                self.diagnostics.extend(parsed.errors);
                self.diagnostics
                    .extend(rain_syntax::naming::check(&parsed.file));
                f.ast = std::rc::Rc::new(parsed.file);
            }
        }
        self.drops.push(Drop {
            name: name.to_string(),
            namespace: rain_syntax::naming::to_camel_case(name),
            files,
            manifest: None,
            std: false,
            root: root.map(Path::to_path_buf),
            place,
            manifest_file,
            interface: candidate,
            from_interface: usable,
            tests: self.no_interface,
            ..Drop::default()
        });
        for (name, span) in std_to_load {
            self.load_std(&name, &name, span);
        }
        for (dir, span, want) in deps_to_load {
            let key = std::fs::canonicalize(&dir).unwrap_or(dir.clone());
            if self.loaded_roots.contains(&key) {
                continue;
            }
            self.loaded_roots.push(key);
            self.load_manifest_drop(&dir, Some((span, want.as_str())));
        }
    }

    /// Drops that require each other in a cycle are E0810, at the
    /// dependency in `rain.yml` that closes it, naming the path from the
    /// main drop (`app -> b -> c -> b`; SPEC §13). Files within a drop may
    /// still require each other. Each cycle is reported once.
    fn check_cycles(&mut self) {
        use std::collections::{BTreeMap, BTreeSet};
        let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for d in &self.drops {
            if !d.std && !d.tests && d.manifest.is_some() {
                edges.entry(d.name.as_str()).or_default();
            }
        }
        for d in &self.drops {
            if !edges.contains_key(d.name.as_str()) {
                continue;
            }
            let to: BTreeSet<&str> = d
                .files
                .iter()
                .flat_map(|f| f.drop_requires.iter())
                .map(String::as_str)
                .filter(|r| *r != d.name && edges.contains_key(r))
                .collect();
            edges.insert(d.name.as_str(), to);
        }
        // Depth first from the main drop, then the rest by name.
        let mut starts: Vec<&str> = self
            .drops
            .first()
            .map(|d| d.name.as_str())
            .into_iter()
            .collect();
        starts.extend(edges.keys().copied());
        let mut done: BTreeSet<&str> = BTreeSet::new();
        let mut seen: BTreeSet<BTreeSet<&str>> = BTreeSet::new();
        let mut cycles: Vec<Vec<&str>> = Vec::new();
        fn visit<'n>(
            n: &'n str,
            edges: &BTreeMap<&'n str, BTreeSet<&'n str>>,
            stack: &mut Vec<&'n str>,
            done: &mut BTreeSet<&'n str>,
            seen: &mut BTreeSet<BTreeSet<&'n str>>,
            cycles: &mut Vec<Vec<&'n str>>,
        ) {
            stack.push(n);
            for &m in &edges[n] {
                if let Some(at) = stack.iter().position(|x| *x == m) {
                    if seen.insert(stack[at..].iter().copied().collect()) {
                        let mut path = stack.clone();
                        path.push(m);
                        cycles.push(path);
                    }
                } else if !done.contains(m) {
                    visit(m, edges, stack, done, seen, cycles);
                }
            }
            stack.pop();
            done.insert(n);
        }
        for s in starts {
            if edges.contains_key(s) && !done.contains(s) {
                visit(
                    s,
                    &edges,
                    &mut Vec::new(),
                    &mut done,
                    &mut seen,
                    &mut cycles,
                );
            }
        }
        let mut found = Vec::new();
        for path in cycles {
            let (from, to) = (path[path.len() - 2], path[path.len() - 1]);
            let at = self
                .drops
                .iter()
                .find(|d| d.name == from)
                .and_then(|d| d.manifest.as_ref())
                .and_then(|m| m.dependencies.iter().find(|x| x.name == to))
                .map(|x| x.name_span);
            let mut d = Diagnostic::new(
                &E0810,
                format!("drops require each other in a cycle: {}", path.join(" -> ")),
            )
            .help("a drop can't depend on a drop that depends on it: move what they share into a drop of its own that both require, or merge them into one drop, whose files may require each other");
            if let Some(s) = at {
                d = d.at(s);
            }
            found.push(d);
        }
        self.diagnostics.extend(found);
    }

    /// Loads a standard drop (and the standard drops it requires), once.
    /// `wanted` is the standard drop a file required at `span` (`name` is
    /// it or one of the standard drops it requires in turn).
    ///
    /// A dependency can't be named like a standard drop (E0809 where it's
    /// listed), but the main drop can be: then nothing may bind to it in
    /// the standard drop's place. Drops are found by name, so every
    /// `require "uri"` meant for the standard drop (std `http`'s own among
    /// them) would get the other drop's code, without any capability
    /// (security audit 2026-11-14, W-1). It's E0809 here too.
    fn load_std(&mut self, name: &str, wanted: &str, span: Span) {
        if let Some(d) = self.drops.iter().find(|d| d.name == name) {
            if !d.std {
                let at = d.root.as_ref().map_or_else(
                    || "another folder".to_string(),
                    |r| format!("`{}`", display(r)),
                );
                let msg = if name == wanted {
                    format!(
                        "`{name}` is a standard drop, but the drop at {at} already took its name"
                    )
                } else {
                    format!(
                        "the standard drop `{wanted}` requires the standard drop `{name}`, but the drop at {at} already took its name"
                    )
                };
                if !self
                    .diagnostics
                    .iter()
                    .any(|x| x.code.id == E0809.id && x.message == msg)
                {
                    self.diagnostics.push(
                        Diagnostic::new(&E0809, msg)
                            .at(span)
                            .label("would get that drop's code")
                            .help("a drop can't stand in for a standard drop: give it a name of its own (the `name` in its rain.yml)"),
                    );
                }
            }
            return;
        }
        let Some((drop, diags)) =
            crate::core::load_std_drop_with(name, &mut self.map, self.interfaces)
        else {
            return;
        };
        self.diagnostics.extend(diags);
        let more: Vec<String> = drop
            .files
            .iter()
            .flat_map(|f| f.drop_requires.iter().cloned())
            .collect();
        self.drops.push(drop);
        for m in more {
            self.load_std(&m, wanted, span);
        }
    }

    /// Resolves one `require`. Reports and returns `None` on errors.
    fn resolve(
        &mut self,
        req: &str,
        span: Span,
        dir: &Path,
        src: &Path,
        manifest: Option<&Manifest>,
        root: Option<&Path>,
    ) -> Option<Target> {
        if req.starts_with("./") || req.starts_with("../") {
            let mut rel = req.to_string();
            if let Some(stripped) = req.strip_suffix(".rn") {
                let inner = Span::new(span.file, span.start as usize + 1, span.end as usize - 1);
                let ext = Span::new(span.file, inner.end as usize - 3, inner.end as usize);
                self.diagnostics.push(
                    Diagnostic::new(&E0210, "require paths leave out `.rn`")
                        .at(span)
                        .fix("remove `.rn`", ext, "", Applicability::Auto),
                );
                rel = stripped.to_string();
            }
            let path = normalize(&dir.join(format!("{rel}.rn")));
            if !path.starts_with(src) && src != Path::new(".") {
                self.diagnostics.push(
                    Diagnostic::new(
                        &E0210,
                        format!("`{req}` is outside the drop's `src/` directory"),
                    )
                    .at(span)
                    .help("files of another drop are reached by requiring that drop by name"),
                );
                return None;
            }
            if !path.is_file() {
                let mut d = Diagnostic::new(&E0210, format!("can't find `{}`", display(&path)))
                    .at(span)
                    .label("no such file");
                let parent = path.parent().unwrap_or(Path::new("."));
                let mut candidates = Vec::new();
                if let Ok(entries) = std::fs::read_dir(parent) {
                    for e in entries.flatten() {
                        let p = e.path();
                        if p.extension().is_some_and(|x| x == "rn")
                            && let Some(stem) = p.file_stem()
                        {
                            candidates.push(stem.to_string_lossy().into_owned());
                        }
                    }
                }
                candidates.sort();
                let stem = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let refs: Vec<&str> = candidates.iter().map(String::as_str).collect();
                if let Some(c) = closest(&stem, &refs) {
                    let fixed = format!("\"{}{c}\"", &rel[..rel.len() - stem.len()]);
                    d = d.fix(
                        format!("require `{c}` instead"),
                        span,
                        fixed,
                        Applicability::Suggestion,
                    );
                }
                self.diagnostics.push(d);
                return None;
            }
            return Some(Target::File(path));
        }
        // Another drop.
        let deps: Vec<&manifest::Dependency> = manifest
            .map(|m| m.dependencies.iter().collect())
            .unwrap_or_default();
        if !deps.iter().any(|d| d.name == req) && crate::core::is_std_drop(req) {
            return Some(Target::Std);
        }
        if let Some(dep) = deps.iter().find(|d| d.name == req) {
            return match &dep.source {
                Source::Path(p) => {
                    if let Some(lock) = &mut self.lock {
                        lock.path_dep(&dep.name, p, root.unwrap_or(Path::new(".")));
                    }
                    Some(Target::Drop(root.unwrap_or(Path::new(".")).join(p)))
                }
                Source::Git { url, pin } => {
                    let lock = self.lock.get_or_insert_with(crate::lock::Lock::default);
                    match lock.git_dep(&dep.name, url, pin) {
                        Ok(dir) => Some(Target::Drop(dir)),
                        Err(e) => {
                            use crate::lock::GitError;
                            let (code, help) = match &e {
                                GitError::Mismatch(_) => (
                                    &E0808,
                                    "run `rain update` to lock what the repository has now",
                                ),
                                GitError::Offline(_) => (
                                    &E0807,
                                    "run `rain update` once without RAIN_OFFLINE (or any command that loads the drop, such as `rain check`) to fetch it into the cache; `rain mcp` runs its commands offline unless it was started with --allow-writes",
                                ),
                                GitError::Failed(_) => (
                                    &E0807,
                                    "check the URL and pin in rain.yml, and that git can reach the repository",
                                ),
                            };
                            self.diagnostics.push(
                                Diagnostic::new(
                                    code,
                                    format!("can't load `{req}`: {}", e.message()),
                                )
                                .at(span)
                                .help(help),
                            );
                            None
                        }
                    }
                }
            };
        }
        let mut d = Diagnostic::new(&E0211, format!("`{req}` isn't a dependency of this drop"))
            .at(span)
            .label("unknown drop");
        let names: Vec<&str> = deps.iter().map(|d| d.name.as_str()).collect();
        if let Some(c) = closest(req, &names) {
            d = d.fix(
                format!("require `{c}`"),
                span,
                format!("\"{c}\""),
                Applicability::Suggestion,
            );
        } else if manifest.is_some() {
            d = d.help(format!("add it under `dependencies` in rain.yml, or write `require \"./{req}\"` for a file in this drop"));
        } else {
            d = d.help(format!("a single file can only require files (`require \"./{req}\"`); put it in a drop with a rain.yml to use dependencies"));
        }
        if req.contains('/') {
            d = d.help("require a drop by its name alone; its files come with it");
        }
        self.diagnostics.push(d);
        None
    }
}

enum Target {
    File(PathBuf),
    Drop(PathBuf),
    /// A standard drop (see `core::is_std_drop`).
    Std,
}

/// Finds `rain.yml` in `start` or its parents. Returns a path relative to
/// `start` as given (e.g. `../rain.yml`), so messages don't show where the
/// repository lives. A file starts from its folder: `src/a.rn/../rain.yml`
/// goes through a file, which macOS resolves but Linux refuses (ENOTDIR),
/// so `rain query definitions src/a.rn` listed nothing there and `rain dev`
/// watched a manifest path it couldn't open.
pub fn find_manifest(start: &Path) -> Option<PathBuf> {
    let mut absolute = std::env::current_dir().ok()?.join(start);
    let mut shown = start.to_path_buf();
    if absolute.is_file() {
        absolute.pop();
        shown = match start.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
    }
    for dir in absolute.ancestors() {
        if dir.join("rain.yml").is_file() {
            return Some(shown.join("rain.yml"));
        }
        shown.push("..");
    }
    None
}

/// The project a path belongs to: for a `.rn` file, the nearest folder
/// above it with a `rain.yml` (else the file itself, run on its own); for a
/// folder, the folder.
pub fn project_root(path: &Path) -> PathBuf {
    if path.extension().is_none_or(|e| e != "rn") {
        return path.to_path_buf();
    }
    let mut dir = path.parent();
    while let Some(d) = dir {
        let here = if d.as_os_str().is_empty() {
            Path::new(".")
        } else {
            d
        };
        if here.join("rain.yml").is_file() {
            return here.to_path_buf();
        }
        if d.as_os_str().is_empty() {
            break;
        }
        dir = d.parent();
    }
    path.to_path_buf()
}

pub(crate) fn io_reason(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "no such file".to_string(),
        std::io::ErrorKind::PermissionDenied => "permission denied".to_string(),
        std::io::ErrorKind::InvalidData => "not valid UTF-8".to_string(),
        _ => e.to_string(),
    }
}

/// Lines of `text` that are only `require "PATH"` (and perhaps a comment):
/// each path and its string literal's span (with the quotes). For files
/// the parser gives up on.
fn scan_requires(file: FileId, text: &str) -> Vec<(String, Span)> {
    let mut out = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let start = at;
        at += line.len();
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("require") else {
            continue;
        };
        let rest_trimmed = rest.trim_start();
        if rest_trimmed.len() == rest.len() || !rest_trimmed.starts_with('"') {
            continue;
        }
        let Some(close) = rest_trimmed[1..].find('"') else {
            continue;
        };
        let path = &rest_trimmed[1..1 + close];
        let after = rest_trimmed[close + 2..].trim();
        if path.is_empty() || path.contains('\\') || !(after.is_empty() || after.starts_with('#')) {
            continue;
        }
        let lit = start + (line.len() - rest_trimmed.len());
        out.push((path.to_string(), Span::new(file, lit, lit + close + 2)));
    }
    out
}

/// Why `template(lit)`, resolved to `path`, can't be read: it must be a
/// relative path to a file inside the drop's folder `root`, also once
/// symlinks are followed, as `embed`'s are (security review: a
/// dependency could compile `~/.ssh/id_ed25519` into a program).
fn template_inside(lit: &str, path: &Path, root: &Path) -> Result<(), String> {
    let shown = display(root);
    if lit.starts_with('/') {
        return Err(format!(
            "template `{lit}` isn't a relative path: templates are relative to this file"
        ));
    }
    let abs = |p: &Path| normalize(&std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()));
    if !abs(path).starts_with(abs(root)) {
        return Err(format!(
            "template `{lit}` is outside the drop's folder (`{shown}`)"
        ));
    }
    // A file that isn't there is E0217's, when it's read.
    if let Ok(real) = std::fs::canonicalize(path) {
        let real_root = std::fs::canonicalize(root).unwrap_or_else(|_| abs(root));
        if !real.starts_with(&real_root) {
            return Err(format!(
                "template `{lit}` is outside the drop's folder (`{shown}`) once symlinks are followed"
            ));
        }
    }
    Ok(())
}

/// Every `template("...")` call with a plain string path in an item: the
/// path and its span.
/// The `embed("...")` and `embed_text("...")` calls under `e` with a plain
/// string (the checker reports others): the pattern, whether it's
/// `embed_text`, and the string's span.
fn embed_calls(e: &ast::Expr, out: &mut Vec<(String, bool, rain_diagnostics::Span)>) {
    if let ast::ExprKind::Call {
        recv: None,
        name,
        args,
        ..
    } = &e.kind
        && (name.text == "embed" || name.text == "embed_text")
        && let [ast::Arg::Pos(a)] = args.as_slice()
        && let ast::ExprKind::Str(l) = &a.kind
    {
        let text = match l.parts.as_slice() {
            [ast::StrPart::Text(t)] => Some(t.clone()),
            [] => Some(String::new()),
            _ => None,
        };
        if let Some(t) = text {
            out.push((t, name.text == "embed_text", a.span));
        }
    }
    for c in e.children() {
        embed_calls(c, out);
    }
}

fn template_calls(e: &ast::Expr, out: &mut Vec<(String, rain_diagnostics::Span)>) {
    if let ast::ExprKind::Call {
        recv: None,
        name,
        args,
        ..
    } = &e.kind
        && name.text == "template"
        && let [ast::Arg::Pos(a)] = args.as_slice()
        && let ast::ExprKind::Str(l) = &a.kind
        && let [ast::StrPart::Text(t)] = l.parts.as_slice()
    {
        out.push((t.clone(), a.span));
    }
    for c in e.children() {
        template_calls(c, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// From a file, the manifest is found from the file's folder, and the
    /// path never goes through the file (Linux can't open `a.rn/../x`).
    #[test]
    fn find_manifest_from_a_file_starts_at_its_folder() {
        let dir = std::env::temp_dir().join(format!("rain-find-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("rain.yml"), "name: a\n").unwrap();
        std::fs::write(dir.join("src/a.rn"), "").unwrap();
        let file = dir.join("src/a.rn");
        let m = find_manifest(&file).unwrap();
        assert!(!m.starts_with(&file), "{}", m.display());
        assert_eq!(
            std::fs::canonicalize(&m).unwrap(),
            std::fs::canonicalize(dir.join("rain.yml")).unwrap()
        );
        let m = find_manifest(&dir.join("src")).unwrap();
        assert_eq!(
            std::fs::canonicalize(&m).unwrap(),
            std::fs::canonicalize(dir.join("rain.yml")).unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_folds_parent_folders() {
        let n = |p: &str| normalize(Path::new(p));
        assert_eq!(n("src/../public"), PathBuf::from("public"));
        assert_eq!(n("src/.."), PathBuf::from("."));
        assert_eq!(n("../x"), PathBuf::from("../x"));
        assert_eq!(n("../../x/../y"), PathBuf::from("../../y"));
        assert_eq!(n("a/b/./../c"), PathBuf::from("a/c"));
        assert_eq!(n("/a/../.."), PathBuf::from("/"));
    }
}
