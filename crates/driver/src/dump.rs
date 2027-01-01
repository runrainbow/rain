//! `rain dump LAYER [PATH]`: what one layer of the compiler made of a
//! program, as text, for comparing the Rust compiler with its port in Rain
//! (`selfhost/compare` runs both
//! compilers' dumps and prints the first difference). Hidden from `--help`:
//! the formats are the port's contract, not a public one.
//!
//! Every layer loads the program from source (no interface files, no
//! caches), so the output depends only on the source and the compiler.
//! The output starts with the files the source map holds, by id, since
//! spans name files by id.

use crate::{Severity, drop, render};
use rain_codegen_llvm as codegen;
use rain_diagnostics::SourceMap;
use std::path::Path;
use std::process::ExitCode;

/// A layer `rain dump` prints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Layer {
    /// The syntax tree of each file (`rain_syntax::dump`).
    Ast,
    /// The typed program (`rain_hir::dump`).
    Hir,
    /// The MIR of each function, after the ownership check.
    Mir,
    /// The LLVM IR of each codegen unit, as a build makes it.
    Ir,
    /// The object file LLVM makes of each codegen unit's IR (`Ir`'s text),
    /// as a build compiles it for LLVM's default triple: its size and
    /// SHA-256, so the port's objects can be compared with these.
    Obj,
    /// What a check saves as bytes, in hex: each checked body as the check
    /// cache and interface files keep it (`NameIndex::encode`, one index
    /// for the whole program, at the function's definition span), then each
    /// file's declarations as interface files keep them (`strip_file`,
    /// `encode_tree`).
    Codec,
    /// What the type checker is given (`rain_hir::Input`): every source
    /// file with its text, the drops and their files' requires, templates
    /// and embeds, the loading diagnostics and whether checking runs, and
    /// what the capability check reads of each drop (`project` lines), as a
    /// listing the port reads back (`rain dump hir --input LISTING` there),
    /// so its checker can be compared before its loader exists.
    Input,
    /// Every diagnostic, as `--format=json` prints them.
    Diagnostics,
    /// Each `.rn` file on its own, as the syntax crate sees it with no drop
    /// loading: its tokens, its tree, its lexical, syntax and naming
    /// diagnostics, and what `rain fmt` makes of it. The layer the port's
    /// first stage is checked by.
    Syntax,
}

/// Runs `rain dump`. `all_drops`: every drop (dependencies, the standard
/// drops and the core library), not only the one at `path`. `release`:
/// for `ir`, the release flavor instead of the dev one. `no_bodies`: for
/// `hir`, every body is left out ([`SkipBodies`]).
pub fn run(layer: Layer, path: &Path, all_drops: bool, release: bool, no_bodies: bool) -> ExitCode {
    if layer == Layer::Syntax {
        return syntax(path);
    }
    if layer == Layer::Input {
        return input(path);
    }
    let mut project = drop::load_from_source(path, false);
    let mut out = String::new();
    if layer == Layer::Ast {
        let core = (all_drops && project.core.is_none()).then(|| crate::take_core(&mut project));
        files(&mut out, &project.map);
        let drops = project.drops.iter().chain(core.as_ref());
        for (i, d) in drops.enumerate() {
            if i > 0 && !all_drops {
                break;
            }
            for f in &d.files {
                out.push_str(&format!("== file {} {}\n", f.id.0, d.name));
                out.push_str(&rain_syntax::dump::file(&f.ast));
                out.push('\n');
            }
        }
        print!("{out}");
        return status(&project);
    }
    if layer == Layer::Hir {
        let mut skip = SkipBodies;
        let cache = no_bodies.then_some(&mut skip as &mut dyn rain_hir::BodyCache);
        let program = crate::type_check(&mut project, cache);
        files(&mut out, &project.map);
        if let Some(p) = &program {
            let only = [0];
            out.push_str(&rain_hir::dump::program(
                p,
                (!all_drops).then_some(&only[..]),
            ));
        }
        print!("{out}");
        return status(&project);
    }
    if layer == Layer::Codec {
        let program = crate::type_check(&mut project, None);
        files(&mut out, &project.map);
        if let Some(p) = &program {
            let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
            let mut names = rain_hir::NameIndex::default();
            for i in 0..p.funcs.len() {
                if !all_drops && p.funcs[i].drop != 0 {
                    continue;
                }
                let id = rain_hir::FuncId(i as u32);
                let Some(def) = p.def_spans.get(i).copied().flatten() else {
                    continue;
                };
                if let Some(bytes) = names.encode(p, id, def) {
                    out.push_str(&format!("body {} {}\n", p.func_key(id), hex(&bytes)));
                }
            }
            let shown: Vec<&drop::Drop> = if all_drops {
                project.drops.iter().collect()
            } else {
                project.drops.iter().take(1).collect()
            };
            for d in shown {
                for f in &d.files {
                    let tree = rain_hir::strip_file(&f.ast);
                    match rain_hir::interface_file::encode_tree(&tree, f.id) {
                        Some(bytes) => out.push_str(&format!("tree {} {}\n", f.id.0, hex(&bytes))),
                        None => out.push_str(&format!("tree {} -\n", f.id.0)),
                    }
                }
            }
        }
        print!("{out}");
        return status(&project);
    }
    let analyzed = crate::analyze_both(&mut project, None);
    crate::mark_root_causes(&mut project.diagnostics);
    if layer == Layer::Diagnostics {
        files(&mut out, &project.map);
        out.push_str(&render::json(&project.map, &project.diagnostics));
        print!("{out}");
        return ExitCode::SUCCESS;
    }
    let Some((_, mir)) = analyzed else {
        eprint!("{}", render::human(&project.map, &project.diagnostics));
        return ExitCode::from(1);
    };
    files(&mut out, &project.map);
    match layer {
        Layer::Mir => {
            for f in &mir.funcs {
                if all_drops || f.drop == 0 {
                    out.push_str(&rain_mir::print_fn(&mir, f));
                    out.push('\n');
                }
            }
        }
        Layer::Ir | Layer::Obj => {
            let mut units = codegen::units(&mir, &project.map);
            for u in &mut units {
                u.dev = !release;
                u.panic_abort = crate::panic_abort();
            }
            let mut irs: Vec<String> = units
                .iter()
                .map(|u| codegen::unit_ir(&mir, &project.map, u, &units))
                .collect();
            if release {
                // As a release build of a program does: drop 0's functions
                // that only their unit calls get internal linkage.
                let own: Vec<usize> = (0..units.len()).filter(|&i| units[i].drop == 0).collect();
                let own_units: Vec<&codegen::Unit> = own.iter().map(|&i| &units[i]).collect();
                let mut own_irs: Vec<String> = own.iter().map(|&i| irs[i].clone()).collect();
                codegen::internalize(&mir, &own_units, &mut own_irs);
                for (&i, ir) in own.iter().zip(own_irs) {
                    irs[i] = ir;
                }
            }
            for (u, ir) in units.iter().zip(irs) {
                if all_drops || u.drop == 0 {
                    out.push_str(&format!("== unit {} drop {}\n", u.name, u.drop));
                    if layer == Layer::Obj {
                        out.push_str(&object_line(&ir, u, release));
                        continue;
                    }
                    out.push_str(&ir);
                    if !ir.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
        }
        Layer::Ast
        | Layer::Hir
        | Layer::Diagnostics
        | Layer::Syntax
        | Layer::Input
        | Layer::Codec => {
            unreachable!("handled above")
        }
    }
    print!("{out}");
    ExitCode::SUCCESS
}

/// The `obj` layer's line for one unit: the size and SHA-256 of the object
/// LLVM makes of its IR (dev or release flavor, LLVM's default triple), or
/// the error.
fn object_line(ir: &str, u: &codegen::Unit, release: bool) -> String {
    use sha2::{Digest, Sha256};
    let opts = codegen::Options {
        dev: !release,
        panic_abort: u.panic_abort,
        ..codegen::Options::default()
    };
    match codegen::compile(ir, &u.name, &opts) {
        Ok(obj) => {
            let hash: String = Sha256::digest(&obj)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            format!("object {} {hash}\n", obj.len())
        }
        Err(e) => format!("error {e}\n"),
    }
}

/// A body cache that leaves every body out: `rain dump hir --no-bodies`,
/// for comparing the port's signatures before its body checker exists.
struct SkipBodies;

impl rain_hir::BodyCache for SkipBodies {
    fn start(&mut self, _prog: &rain_hir::Program, _map: &SourceMap) {}

    fn skip(&self, _key: &str, _span: rain_diagnostics::Span, _map: &SourceMap) -> bool {
        true
    }
}

/// The source map's files, one per line: `file ID NAME`.
fn files(out: &mut String, map: &SourceMap) {
    for (i, f) in map.files().enumerate() {
        out.push_str(&format!("file {i} {}\n", f.name));
    }
}

/// 1 when the project has errors (the dump still printed what it could).
fn status(project: &drop::Project) -> ExitCode {
    if render::count(&project.diagnostics, Severity::Error) > 0 {
        eprint!("{}", render::human(&project.map, &project.diagnostics));
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// `rain dump syntax PATH`: a `.rn` file, or every `.rn` file under a
/// folder in path order, each parsed on its own as file 0.
fn syntax(path: &Path) -> ExitCode {
    let mut paths = Vec::new();
    if path.is_dir() {
        rn_files(path, &mut paths);
        paths.sort();
    } else {
        paths.push(path.to_path_buf());
    }
    let mut out = String::new();
    for p in &paths {
        let name = p.display().to_string();
        let text = match std::fs::read(p) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) => {
                eprintln!("error: can't read {name}: {e}");
                return ExitCode::from(1);
            }
        };
        out.push_str(&syntax_file(&name, &text));
    }
    print!("{out}");
    ExitCode::SUCCESS
}

fn rn_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            rn_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rn") {
            out.push(p);
        }
    }
}

/// One file's `syntax` dump.
pub fn syntax_file(name: &str, text: &str) -> String {
    use rain_syntax::lexer;
    let mut map = SourceMap::new();
    let id = map.add(name, text);
    let mut out = format!("== file {name}\n== tokens\n");
    let lexed = lexer::lex(id, text);
    for t in &lexed.tokens {
        token(&mut out, 0, t);
    }
    for c in &lexed.comments {
        out.push_str(&format!("comment @{}-{}\n", c.span.start, c.span.end));
    }
    let parsed = rain_syntax::parse(id, text);
    out.push_str(&format!("== ast complete {}\n", parsed.complete));
    out.push_str(&rain_syntax::dump::file(&parsed.file));
    out.push('\n');
    let mut diags = parsed.errors.clone();
    if parsed.complete {
        diags.extend(rain_syntax::naming::check(&parsed.file));
    }
    out.push_str("== diagnostics\n");
    out.push_str(&render::json(&map, &diags));
    out.push('\n');
    out.push_str("== fmt\n");
    match rain_syntax::fmt::format_source(id, text) {
        Ok(f) => out.push_str(&f),
        Err(e) => out.push_str(&format!("error: {e}\n")),
    }
    out
}

/// One token, and the tokens inside its interpolations one level deeper:
/// kind, payload, span, then `s` for space before and `l` for the first
/// token on its line.
fn token(out: &mut String, depth: usize, t: &rain_syntax::lexer::Token) {
    use rain_syntax::lexer::Tok;
    let head = match &t.tok {
        Tok::Ident(s) => format!("ident {s}"),
        Tok::Const(s) => format!("const {s}"),
        Tok::Field(s) => format!("field {s}"),
        Tok::Label(s) => format!("label {s}"),
        Tok::Kw(k) => format!("kw {k}"),
        Tok::Int(s) => format!("int {s}"),
        Tok::Float(s) => format!("float {s}"),
        Tok::Char(c) => format!("char {c:?}"),
        Tok::Str(_) => "str".to_string(),
        Tok::Heredoc { body, .. } => format!("heredoc body @{}-{}", body.start, body.end),
        Tok::Symbol(s) => format!("symbol {s}"),
        Tok::Regex { source, flags } => format!("regex {source:?} {flags:?}"),
        Tok::Magic(s) => format!("magic {s}"),
        Tok::AnnotationStart => "annotation".to_string(),
        Tok::Op(o) => format!("op {o}"),
        Tok::Newline => "newline".to_string(),
        Tok::Eof => "eof".to_string(),
    };
    let flags = match (t.space_before, t.line_start) {
        (true, true) => " s l",
        (true, false) => " s",
        (false, true) => " l",
        (false, false) => "",
    };
    out.push_str(&"  ".repeat(depth));
    out.push_str(&format!("{head} @{}-{}{flags}\n", t.span.start, t.span.end));
    if let Tok::Str(parts) | Tok::Heredoc { parts, .. } = &t.tok {
        for p in parts {
            match p {
                rain_syntax::lexer::LexPart::Text(s) => {
                    out.push_str(&"  ".repeat(depth + 1));
                    out.push_str(&format!("text {s:?}\n"));
                }
                rain_syntax::lexer::LexPart::Interp(ts) => {
                    out.push_str(&"  ".repeat(depth + 1));
                    out.push_str("interp\n");
                    for t in ts {
                        token(out, depth + 2, t);
                    }
                }
            }
        }
    }
}

/// A string in the input listing: its length in bytes, `:`, the bytes
/// (always UTF-8 text here: an embedded file's bytes are written in hex).
fn lp(s: &[u8]) -> String {
    format!("{}:{}", s.len(), String::from_utf8_lossy(s))
}

fn span_text(s: rain_diagnostics::Span) -> String {
    format!("{} {} {}", s.file.0, s.start, s.end)
}

/// One diagnostic in the listing.
fn diag_text(d: &rain_diagnostics::Diagnostic) -> String {
    let opt = |o: &Option<String>| match o {
        Some(t) => format!("1 {}", lp(t.as_bytes())),
        None => "0".to_string(),
    };
    let mut out = format!(
        "diag {} {} span {} label {} secondary {}",
        lp(d.code.id.as_bytes()),
        lp(d.message.as_bytes()),
        d.span
            .map_or("0".to_string(), |s| format!("1 {}", span_text(s))),
        opt(&d.label),
        d.secondary.len()
    );
    for l in &d.secondary {
        out.push_str(&format!(
            " {} {}",
            span_text(l.span),
            lp(l.message.as_bytes())
        ));
    }
    out.push_str(&format!(" notes {}", d.notes.len()));
    for n in &d.notes {
        out.push_str(&format!(" {}", lp(n.as_bytes())));
    }
    out.push_str(&format!(" help {} fix ", opt(&d.help)));
    match &d.fix {
        None => out.push('0'),
        Some(f) => {
            let app = match f.applicability {
                rain_diagnostics::Applicability::Auto => "auto",
                rain_diagnostics::Applicability::Suggestion => "suggestion",
            };
            out.push_str(&format!(
                "1 {} {app} {}",
                lp(f.message.as_bytes()),
                f.edits.len()
            ));
            for e in &f.edits {
                out.push_str(&format!(
                    " {} {}",
                    span_text(e.span),
                    lp(e.replacement.as_bytes())
                ));
            }
        }
    }
    out.push_str(&format!(" root {}\n", u8::from(d.root_cause)));
    out
}

/// One project drop in the listing, for the capability check: `project
/// NAME std 0|1 manifest 0`, or `manifest 1 caps N CAP... deps N (NAME
/// FILE START END N CAP...)...` with each capability by its `rain.yml`
/// name.
fn project_text(d: &drop::Drop) -> String {
    let caps = |cs: &[crate::manifest::Capability]| {
        let mut s = cs.len().to_string();
        for c in cs {
            s.push(' ');
            s.push_str(c.name());
        }
        s
    };
    let mut out = format!(
        "project {} std {} manifest ",
        lp(d.name.as_bytes()),
        u8::from(d.std)
    );
    match &d.manifest {
        None => out.push('0'),
        Some(m) => {
            out.push_str(&format!(
                "1 caps {} deps {}",
                caps(&m.capabilities),
                m.dependencies.len()
            ));
            for dep in &m.dependencies {
                out.push_str(&format!(
                    " {} {} {}",
                    lp(dep.name.as_bytes()),
                    span_text(dep.name_span),
                    caps(&dep.capabilities)
                ));
            }
        }
    }
    out.push('\n');
    out
}

/// `rain dump input PATH`: the type checker's input, as [`Layer::Input`]
/// says. Checking runs exactly when `rain dump hir` would check.
fn input(path: &Path) -> ExitCode {
    let mut project = drop::load_from_source(path, false);
    let structural = project
        .diagnostics
        .iter()
        .any(|d| d.severity() == Severity::Error && !d.code.id.starts_with("E020"));
    let check = !structural && !project.drops.iter().all(|d| d.files.is_empty());
    let core = check.then(|| crate::take_core(&mut project));
    let mut out = String::from("rain-input 1\n");
    for (i, f) in project.map.files().enumerate() {
        out.push_str(&format!(
            "file {i} {} {}\n",
            lp(f.name.as_bytes()),
            lp(f.text.as_bytes())
        ));
    }
    out.push_str(&format!("check {}\n", u8::from(check)));
    if let Some(core) = &core {
        let input = crate::hir_input(&project, core);
        for d in &input.drops {
            out.push_str(&format!(
                "drop {} {} core {} files {}\n",
                lp(d.name.as_bytes()),
                lp(d.namespace.as_bytes()),
                u8::from(d.core),
                d.files.len()
            ));
            for f in &d.files {
                let list = |v: &[usize]| v.iter().map(|x| format!(" {x}")).collect::<String>();
                out.push_str(&format!(
                    "dfile {} requires {}{} drop_requires {}{} templates {}",
                    f.id.0,
                    f.requires.len(),
                    list(&f.requires),
                    f.drop_requires.len(),
                    list(&f.drop_requires),
                    f.templates.len()
                ));
                for (lit, id) in &f.templates {
                    out.push_str(&format!(" {} {}", lp(lit.as_bytes()), id.0));
                }
                out.push_str(&format!(" embeds {}", f.embeds.len()));
                for (pattern, text, files) in &f.embeds {
                    out.push_str(&format!(
                        " {} {} {}",
                        lp(pattern.as_bytes()),
                        u8::from(*text),
                        files.len()
                    ));
                    for (key, id) in files {
                        out.push_str(&format!(" {} {}", lp(key.as_bytes()), lp(id.as_bytes())));
                    }
                }
                out.push('\n');
            }
        }
        out.push_str(&format!(
            "main_drop {}\n",
            input.main_drop.map_or("-".to_string(), |d| d.to_string())
        ));
        // What the capability check (`caps::check`, after lowering) reads
        // of each drop: whether it's a standard drop, and its `rain.yml`'s
        // capabilities and dependencies with the capabilities granted.
        for d in &project.drops {
            out.push_str(&project_text(d));
        }
        for e in &input.embeds {
            out.push_str(&format!(
                "embedded {} {} {}\n",
                lp(e.id.as_bytes()),
                lp(e.path.display().to_string().as_bytes()),
                lp(e.bytes
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
                    .as_bytes())
            ));
        }
    }
    for d in &project.diagnostics {
        out.push_str(&diag_text(d));
    }
    out.push_str("end\n");
    print!("{out}");
    ExitCode::SUCCESS
}
