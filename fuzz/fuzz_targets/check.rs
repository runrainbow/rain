//! The whole checking pipeline on input that parses: type checking,
//! lowering and the ownership checker must never panic.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rain_diagnostics::{FileId, Severity, SourceMap, Span};
use rain_hir::{BodyCache, Input, InputDrop, InputFile, Program};
use rain_syntax::ast;
use std::sync::OnceLock;

/// The core and alloc layers (std/core, std/alloc), in the order
/// crates/driver/src/core.rs lists them; the os layer is left out to keep
/// each run short, so programs here use only what those two define.
const CORE: &[(&str, &str)] = &[
    ("std/core/core.rn", include_str!("../../std/core/core.rn")),
    (
        "std/core/comparable.rn",
        include_str!("../../std/core/comparable.rn"),
    ),
    ("std/core/int.rn", include_str!("../../std/core/int.rn")),
    ("std/core/float.rn", include_str!("../../std/core/float.rn")),
    ("std/core/bool.rn", include_str!("../../std/core/bool.rn")),
    ("std/core/char.rn", include_str!("../../std/core/char.rn")),
    ("std/core/nil.rn", include_str!("../../std/core/nil.rn")),
    (
        "std/core/atomic.rn",
        include_str!("../../std/core/atomic.rn"),
    ),
    (
        "std/core/pointer.rn",
        include_str!("../../std/core/pointer.rn"),
    ),
    ("std/core/libc.rn", include_str!("../../std/core/libc.rn")),
    (
        "std/core/duration.rn",
        include_str!("../../std/core/duration.rn"),
    ),
    ("std/core/hash.rn", include_str!("../../std/core/hash.rn")),
    ("std/core/range.rn", include_str!("../../std/core/range.rn")),
    (
        "std/core/rounding.rn",
        include_str!("../../std/core/rounding.rn"),
    ),
    (
        "std/core/replace.rn",
        include_str!("../../std/core/replace.rn"),
    ),
    ("std/core/tuple.rn", include_str!("../../std/core/tuple.rn")),
    (
        "std/alloc/string.rn",
        include_str!("../../std/alloc/string.rn"),
    ),
    ("std/alloc/to_s.rn", include_str!("../../std/alloc/to_s.rn")),
    (
        "std/alloc/array.rn",
        include_str!("../../std/alloc/array.rn"),
    ),
    (
        "std/alloc/arena.rn",
        include_str!("../../std/alloc/arena.rn"),
    ),
    (
        "std/alloc/shared.rn",
        include_str!("../../std/alloc/shared.rn"),
    ),
    ("std/alloc/hash.rn", include_str!("../../std/alloc/hash.rn")),
    ("std/alloc/set.rn", include_str!("../../std/alloc/set.rn")),
    (
        "std/alloc/error.rn",
        include_str!("../../std/alloc/error.rn"),
    ),
    (
        "std/alloc/range.rn",
        include_str!("../../std/alloc/range.rn"),
    ),
    (
        "std/alloc/regex.rn",
        include_str!("../../std/alloc/regex.rn"),
    ),
];

/// The core files parsed once; adding them to a fresh map in the same
/// order gives them the same ids every run.
fn core_asts() -> &'static Vec<ast::File> {
    static ASTS: OnceLock<Vec<ast::File>> = OnceLock::new();
    ASTS.get_or_init(|| {
        let mut map = SourceMap::new();
        CORE.iter()
            .map(|(name, text)| rain_syntax::parse(map.add(*name, *text), text).file)
            .collect()
    })
}

/// Leaves out every body outside the fuzzed file, as `rain check`'s cache
/// leaves out clean ones: core bodies are checked by the suites, and a
/// run takes about 80 ms instead of 600.
struct SkipCore(FileId);

impl BodyCache for SkipCore {
    fn start(&mut self, _prog: &Program, _map: &SourceMap) {}
    fn skip(&self, _key: &str, span: Span, _map: &SourceMap) -> bool {
        span.file != self.0
    }
}

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };
    let asts = core_asts();
    let mut map = SourceMap::new();
    let ids: Vec<_> = CORE
        .iter()
        .map(|(name, text)| map.add(*name, *text))
        .collect();
    let id = map.add("main.rn", src);
    let parsed = rain_syntax::parse(id, src);
    if !parsed.complete || !parsed.errors.is_empty() {
        return;
    }
    let all: Vec<usize> = (0..CORE.len()).collect();
    let input = Input {
        map: &map,
        drops: vec![
            InputDrop {
                name: "main".into(),
                namespace: "Main".into(),
                core: false,
                stripped: None,
                files: vec![InputFile {
                    id,
                    ast: &parsed.file,
                    requires: vec![],
                    drop_requires: vec![],
                    templates: vec![],
                    embeds: vec![],
                }],
            },
            InputDrop {
                name: "core".into(),
                namespace: "Core".into(),
                core: true,
                stripped: None,
                files: ids
                    .iter()
                    .zip(asts)
                    .map(|(id, f)| InputFile {
                        id: *id,
                        ast: f,
                        requires: all.clone(),
                        drop_requires: vec![],
                        templates: vec![],
                        embeds: vec![],
                    })
                    .collect(),
            },
        ],
        main_drop: Some(0),
        embeds: vec![],
    };
    let mut skip = SkipCore(id);
    let (program, diags, _) = rain_hir::check_timed(&input, Some(&mut skip));
    if diags.iter().any(|d| d.severity() == Severity::Error) {
        return;
    }
    let mir = rain_mir::lower::lower(&program);
    let _ = rain_mir::borrowck::check_where(&mir, |f| f.drop == 0);
});
