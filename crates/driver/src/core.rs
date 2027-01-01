//! The core library (`std/core`), embedded in the binary so checking never
//! depends on where the compiler is installed.

use crate::drop::{Drop, DropFile};
use rain_diagnostics::{Diagnostic, SourceMap};
use rain_syntax::ast;
use std::path::PathBuf;

/// `(path, source)` for each core file, entry first.
const FILES: &[(&str, &str)] = &[
    (
        "std/core/core.rn",
        include_str!("../../../std/core/core.rn"),
    ),
    (
        "std/core/comparable.rn",
        include_str!("../../../std/core/comparable.rn"),
    ),
    ("std/core/int.rn", include_str!("../../../std/core/int.rn")),
    (
        "std/core/float.rn",
        include_str!("../../../std/core/float.rn"),
    ),
    (
        "std/core/bool.rn",
        include_str!("../../../std/core/bool.rn"),
    ),
    (
        "std/core/char.rn",
        include_str!("../../../std/core/char.rn"),
    ),
    ("std/core/nil.rn", include_str!("../../../std/core/nil.rn")),
    (
        "std/core/atomic.rn",
        include_str!("../../../std/core/atomic.rn"),
    ),
    (
        "std/core/pointer.rn",
        include_str!("../../../std/core/pointer.rn"),
    ),
    (
        "std/core/libc.rn",
        include_str!("../../../std/core/libc.rn"),
    ),
    (
        "std/core/duration.rn",
        include_str!("../../../std/core/duration.rn"),
    ),
    (
        "std/core/hash.rn",
        include_str!("../../../std/core/hash.rn"),
    ),
    (
        "std/core/range.rn",
        include_str!("../../../std/core/range.rn"),
    ),
    (
        "std/core/iterator.rn",
        include_str!("../../../std/core/iterator.rn"),
    ),
    (
        "std/core/rounding.rn",
        include_str!("../../../std/core/rounding.rn"),
    ),
    (
        "std/core/math.rn",
        include_str!("../../../std/core/math.rn"),
    ),
    (
        "std/core/replace.rn",
        include_str!("../../../std/core/replace.rn"),
    ),
    (
        "std/core/tuple.rn",
        include_str!("../../../std/core/tuple.rn"),
    ),
    (
        "std/core/static_array.rn",
        include_str!("../../../std/core/static_array.rn"),
    ),
    (
        "std/alloc/string.rn",
        include_str!("../../../std/alloc/string.rn"),
    ),
    (
        "std/alloc/to_s.rn",
        include_str!("../../../std/alloc/to_s.rn"),
    ),
    (
        "std/alloc/array.rn",
        include_str!("../../../std/alloc/array.rn"),
    ),
    (
        "std/alloc/static_array.rn",
        include_str!("../../../std/alloc/static_array.rn"),
    ),
    (
        "std/alloc/arena.rn",
        include_str!("../../../std/alloc/arena.rn"),
    ),
    (
        "std/alloc/shared.rn",
        include_str!("../../../std/alloc/shared.rn"),
    ),
    (
        "std/alloc/box.rn",
        include_str!("../../../std/alloc/box.rn"),
    ),
    (
        "std/alloc/hash.rn",
        include_str!("../../../std/alloc/hash.rn"),
    ),
    (
        "std/alloc/set.rn",
        include_str!("../../../std/alloc/set.rn"),
    ),
    (
        "std/alloc/error.rn",
        include_str!("../../../std/alloc/error.rn"),
    ),
    (
        "std/alloc/range.rn",
        include_str!("../../../std/alloc/range.rn"),
    ),
    (
        "std/alloc/iterator.rn",
        include_str!("../../../std/alloc/iterator.rn"),
    ),
    (
        "std/alloc/regex.rn",
        include_str!("../../../std/alloc/regex.rn"),
    ),
    (
        "std/alloc/deque.rn",
        include_str!("../../../std/alloc/deque.rn"),
    ),
    ("std/os/fiber.rn", include_str!("../../../std/os/fiber.rn")),
    (
        "std/os/channel.rn",
        include_str!("../../../std/os/channel.rn"),
    ),
    (
        "std/os/ip_address.rn",
        include_str!("../../../std/os/ip_address.rn"),
    ),
    ("std/os/net.rn", include_str!("../../../std/os/net.rn")),
    ("std/os/os.rn", include_str!("../../../std/os/os.rn")),
    ("std/os/io.rn", include_str!("../../../std/os/io.rn")),
    (
        "std/os/io_module.rn",
        include_str!("../../../std/os/io_module.rn"),
    ),
    ("std/os/path.rn", include_str!("../../../std/os/path.rn")),
    ("std/os/file.rn", include_str!("../../../std/os/file.rn")),
    ("std/os/dir.rn", include_str!("../../../std/os/dir.rn")),
    ("std/os/env.rn", include_str!("../../../std/os/env.rn")),
    ("std/os/embed.rn", include_str!("../../../std/os/embed.rn")),
    (
        "std/os/random.rn",
        include_str!("../../../std/os/random.rn"),
    ),
    (
        "std/os/process.rn",
        include_str!("../../../std/os/process.rn"),
    ),
    (
        "std/os/signal.rn",
        include_str!("../../../std/os/signal.rn"),
    ),
    (
        "std/os/system.rn",
        include_str!("../../../std/os/system.rn"),
    ),
    (
        "std/os/test_gen.rn",
        include_str!("../../../std/os/test_gen.rn"),
    ),
    ("std/os/time.rn", include_str!("../../../std/os/time.rn")),
    (
        "std/os/path/front.rn",
        include_str!("../../../std/os/path/front.rn"),
    ),
    (
        "std/os/path/normal.rn",
        include_str!("../../../std/os/path/normal.rn"),
    ),
    ("std/os/glob.rn", include_str!("../../../std/os/glob.rn")),
    (
        "std/os/glob/braces.rn",
        include_str!("../../../std/os/glob/braces.rn"),
    ),
    (
        "std/os/glob/places.rn",
        include_str!("../../../std/os/glob/places.rn"),
    ),
    (
        "std/os/glob/simple.rn",
        include_str!("../../../std/os/glob/simple.rn"),
    ),
    (
        "std/os/glob/walk.rn",
        include_str!("../../../std/os/glob/walk.rn"),
    ),
    (
        "std/os/io/memory.rn",
        include_str!("../../../std/os/io/memory.rn"),
    ),
    (
        "std/os/io/line_search.rn",
        include_str!("../../../std/os/io/line_search.rn"),
    ),
    (
        "std/os/io/loan.rn",
        include_str!("../../../std/os/io/loan.rn"),
    ),
    (
        "std/os/io/window.rn",
        include_str!("../../../std/os/io/window.rn"),
    ),
    (
        "std/os/io/utf8.rn",
        include_str!("../../../std/os/io/utf8.rn"),
    ),
    (
        "std/os/file/open_file.rn",
        include_str!("../../../std/os/file/open_file.rn"),
    ),
    (
        "std/os/file/info.rn",
        include_str!("../../../std/os/file/info.rn"),
    ),
    (
        "std/os/file/paths.rn",
        include_str!("../../../std/os/file/paths.rn"),
    ),
    (
        "std/os/file/whole.rn",
        include_str!("../../../std/os/file/whole.rn"),
    ),
    (
        "std/os/time/wall.rn",
        include_str!("../../../std/os/time/wall.rn"),
    ),
    (
        "std/os/time/rounding.rn",
        include_str!("../../../std/os/time/rounding.rn"),
    ),
    (
        "std/os/time/zone_file.rn",
        include_str!("../../../std/os/time/zone_file.rn"),
    ),
    (
        "std/os/time/transition.rn",
        include_str!("../../../std/os/time/transition.rn"),
    ),
    (
        "std/os/time/yearly_changes.rn",
        include_str!("../../../std/os/time/yearly_changes.rn"),
    ),
    (
        "std/os/time/rule_text.rn",
        include_str!("../../../std/os/time/rule_text.rn"),
    ),
    (
        "std/os/time/moving.rn",
        include_str!("../../../std/os/time/moving.rn"),
    ),
    (
        "std/os/time/date.rn",
        include_str!("../../../std/os/time/date.rn"),
    ),
    (
        "std/os/time/span.rn",
        include_str!("../../../std/os/time/span.rn"),
    ),
    (
        "std/os/time/zone_table.rn",
        include_str!("../../../std/os/time/zone_table.rn"),
    ),
    (
        "std/os/time/errors.rn",
        include_str!("../../../std/os/time/errors.rn"),
    ),
    (
        "std/os/time/zone.rn",
        include_str!("../../../std/os/time/zone.rn"),
    ),
    (
        "std/os/time/change_date.rn",
        include_str!("../../../std/os/time/change_date.rn"),
    ),
    (
        "std/os/time/calendar.rn",
        include_str!("../../../std/os/time/calendar.rn"),
    ),
    (
        "std/os/time/location.rn",
        include_str!("../../../std/os/time/location.rn"),
    ),
    (
        "std/os/process/launch.rn",
        include_str!("../../../std/os/process/launch.rn"),
    ),
    (
        "std/os/process/pipe.rn",
        include_str!("../../../std/os/process/pipe.rn"),
    ),
    (
        "std/os/time_format.rn",
        include_str!("../../../std/os/time_format.rn"),
    ),
    (
        "std/os/time_format/calendar.rn",
        include_str!("../../../std/os/time_format/calendar.rn"),
    ),
    (
        "std/os/time_format/directive.rn",
        include_str!("../../../std/os/time_format/directive.rn"),
    ),
    (
        "std/os/time_format/found.rn",
        include_str!("../../../std/os/time_format/found.rn"),
    ),
    (
        "std/os/time_format/parser.rn",
        include_str!("../../../std/os/time_format/parser.rn"),
    ),
    (
        "std/os/time_format/reader.rn",
        include_str!("../../../std/os/time_format/reader.rn"),
    ),
    (
        "std/os/time_format/standards.rn",
        include_str!("../../../std/os/time_format/standards.rn"),
    ),
    (
        "std/os/time_format/writer.rn",
        include_str!("../../../std/os/time_format/writer.rn"),
    ),
];

/// A core file's `require` (`./int`, `../alloc/string`) as a path like
/// `std/core/int.rn`.
fn resolve(from: &str, req: &str) -> PathBuf {
    let mut parts: Vec<&str> = from.split('/').collect();
    parts.pop();
    for seg in req.split('/') {
        match seg {
            "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    PathBuf::from(format!("{}.rn", parts.join("/")))
}

/// The core library's C names for a target whose `long` is 32 bits
/// (Windows' LLP64), in place of `std/core/libc.rn`.
const LIBC_LLP64: (&str, &str) = (
    "std/core/libc_llp64.rn",
    include_str!("../../../std/core/libc_llp64.rn"),
);

/// Whether this command builds for a target whose C `long` is 32 bits
/// (Windows): set once by the driver before anything is loaded.
static LLP64: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Makes this process load the core library for an LLP64 target
/// (`LibC::Long` is `Int32`), and keep its embedded drops' interface
/// files apart from the host's ([`std_place`]).
pub fn set_llp64() {
    LLP64.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Where the embedded drops are, for their interface files: `std`, or
/// `std-llp64` for a Windows build, whose core library differs, so
/// building for Windows and for the host doesn't make each other's
/// interface files stale.
fn std_place() -> &'static str {
    if LLP64.load(std::sync::atomic::Ordering::Relaxed) {
        "std-llp64"
    } else {
        "std"
    }
}

/// The core library's files for this command's target.
fn core_files() -> std::borrow::Cow<'static, [(&'static str, &'static str)]> {
    if !LLP64.load(std::sync::atomic::Ordering::Relaxed) {
        return std::borrow::Cow::Borrowed(FILES);
    }
    std::borrow::Cow::Owned(
        FILES
            .iter()
            .map(|f| {
                if f.0 == "std/core/libc.rn" {
                    LIBC_LLP64
                } else {
                    *f
                }
            })
            .collect(),
    )
}

/// Parses the core library into `map`. Errors here are compiler bugs, but
/// they're returned like any others.
pub fn load(map: &mut SourceMap) -> (Drop, Vec<Diagnostic>) {
    load_with(map, false)
}

/// [`load`], with the trees of the core library's interface file instead
/// of parsing it when `interfaces` and the file is up to date
/// (docs/interfaces.md).
pub fn load_with(map: &mut SourceMap, interfaces: bool) -> (Drop, Vec<Diagnostic>) {
    embedded("core", "Core", &core_files(), map, interfaces)
}

/// Loads an embedded drop's files into `map`: from its interface file's
/// trees when `interfaces` and every file's text is what it was written
/// from, else parsed.
fn embedded(
    name: &str,
    namespace: &str,
    sources: &[(&str, &str)],
    map: &mut SourceMap,
    interfaces: bool,
) -> (Drop, Vec<Diagnostic>) {
    #[cfg(debug_assertions)]
    for problem in stale(name, sources) {
        eprintln!("warning: {problem}");
    }
    let candidate = interfaces
        .then(|| crate::iface::read(name, std_place()))
        .flatten()
        .filter(|c| c.header().manifest_hash.is_none() && c.header().files.len() == sources.len());
    let ids: Vec<rain_diagnostics::FileId> = sources
        .iter()
        .map(|(path, text)| map.add(*path, *text))
        .collect();
    // All of them from the interface file, or none.
    let trees: Option<Vec<ast::File>> = candidate.as_ref().and_then(|c| {
        sources
            .iter()
            .zip(&ids)
            .enumerate()
            .map(|(k, ((path, text), id))| {
                let meta = &c.header().files[k];
                (meta.path == *path && meta.text_hash == crate::iface::hash(text.as_bytes()))
                    .then(|| c.tree(k, *id, text))
                    .flatten()
            })
            .collect()
    });
    let from_interface = trees.is_some();
    let mut trees = trees.map(|t| t.into_iter());
    let mut diags = Vec::new();
    let mut files = Vec::new();
    for ((path, text), id) in sources.iter().zip(ids) {
        let tree = match trees.as_mut().and_then(Iterator::next) {
            Some(t) => t,
            None => {
                let parsed = rain_syntax::parse(id, text);
                diags.extend(parsed.errors);
                parsed.file
            }
        };
        let mut requires = Vec::new();
        let mut drop_requires = Vec::new();
        for i in &tree.items {
            if let ast::ExprKind::Require { path: r, .. } = &i.kind {
                if r.starts_with('.') {
                    requires.push(resolve(path, r));
                } else {
                    drop_requires.push(r.clone());
                }
            }
        }
        files.push(DropFile {
            id,
            path: PathBuf::from(path),
            ast: std::rc::Rc::new(tree),
            requires,
            drop_requires,
            templates: Vec::new(),
            embeds: Vec::new(),
        });
    }
    (
        Drop {
            name: name.into(),
            namespace: namespace.into(),
            files,
            manifest: None,
            std: true,
            place: Some(std_place().into()),
            interface: candidate,
            from_interface,
            ..Drop::default()
        },
        diags,
    )
}

/// The standard drops a program gets with `require "name"` when it has no
/// dependency of that name (SPEC §14, the os layer): `(name, files)`, entry
/// file first.
const STD_DROPS: &[(&str, &[(&str, &str)])] = &[
    (
        "base64",
        &[(
            "std/base64/base64.rn",
            include_str!("../../../std/base64/base64.rn"),
        )],
    ),
    (
        "bit_array",
        &[(
            "std/bit_array/bit_array.rn",
            include_str!("../../../std/bit_array/bit_array.rn"),
        )],
    ),
    (
        "big_decimal",
        &[
            (
                "std/big_decimal/big_decimal.rn",
                include_str!("../../../std/big_decimal/big_decimal.rn"),
            ),
            (
                "std/big_decimal/parse_error.rn",
                include_str!("../../../std/big_decimal/parse_error.rn"),
            ),
            (
                "std/big_decimal/reader.rn",
                include_str!("../../../std/big_decimal/reader.rn"),
            ),
            (
                "std/big_decimal/tens.rn",
                include_str!("../../../std/big_decimal/tens.rn"),
            ),
        ],
    ),
    (
        "big_int",
        &[
            (
                "std/big_int/big_int.rn",
                include_str!("../../../std/big_int/big_int.rn"),
            ),
            (
                "std/big_int/combine.rn",
                include_str!("../../../std/big_int/combine.rn"),
            ),
            (
                "std/big_int/divide.rn",
                include_str!("../../../std/big_int/divide.rn"),
            ),
            (
                "std/big_int/divisors.rn",
                include_str!("../../../std/big_int/divisors.rn"),
            ),
            (
                "std/big_int/limbs.rn",
                include_str!("../../../std/big_int/limbs.rn"),
            ),
            (
                "std/big_int/multiply.rn",
                include_str!("../../../std/big_int/multiply.rn"),
            ),
            (
                "std/big_int/parse_error.rn",
                include_str!("../../../std/big_int/parse_error.rn"),
            ),
            (
                "std/big_int/radix.rn",
                include_str!("../../../std/big_int/radix.rn"),
            ),
            (
                "std/big_int/rows.rn",
                include_str!("../../../std/big_int/rows.rn"),
            ),
            (
                "std/big_int/text.rn",
                include_str!("../../../std/big_int/text.rn"),
            ),
        ],
    ),
    (
        "big_rational",
        &[(
            "std/big_rational/big_rational.rn",
            include_str!("../../../std/big_rational/big_rational.rn"),
        )],
    ),
    (
        "compress",
        &[
            (
                "std/compress/compress.rn",
                include_str!("../../../std/compress/compress.rn"),
            ),
            (
                "std/compress/bytes.rn",
                include_str!("../../../std/compress/bytes.rn"),
            ),
            (
                "std/compress/defaults.rn",
                include_str!("../../../std/compress/defaults.rn"),
            ),
            (
                "std/compress/deflate.rn",
                include_str!("../../../std/compress/deflate.rn"),
            ),
            (
                "std/compress/deflater.rn",
                include_str!("../../../std/compress/deflater.rn"),
            ),
            (
                "std/compress/errors.rn",
                include_str!("../../../std/compress/errors.rn"),
            ),
            (
                "std/compress/feed.rn",
                include_str!("../../../std/compress/feed.rn"),
            ),
            (
                "std/compress/gzip.rn",
                include_str!("../../../std/compress/gzip.rn"),
            ),
            (
                "std/compress/gzip/header.rn",
                include_str!("../../../std/compress/gzip/header.rn"),
            ),
            (
                "std/compress/inflater.rn",
                include_str!("../../../std/compress/inflater.rn"),
            ),
            (
                "std/compress/intake.rn",
                include_str!("../../../std/compress/intake.rn"),
            ),
            (
                "std/compress/lib.rn",
                include_str!("../../../std/compress/lib.rn"),
            ),
            (
                "std/compress/output.rn",
                include_str!("../../../std/compress/output.rn"),
            ),
            (
                "std/compress/packer.rn",
                include_str!("../../../std/compress/packer.rn"),
            ),
            (
                "std/compress/unpacker.rn",
                include_str!("../../../std/compress/unpacker.rn"),
            ),
            (
                "std/compress/whole.rn",
                include_str!("../../../std/compress/whole.rn"),
            ),
            (
                "std/compress/wrapping.rn",
                include_str!("../../../std/compress/wrapping.rn"),
            ),
            (
                "std/compress/zip.rn",
                include_str!("../../../std/compress/zip.rn"),
            ),
            (
                "std/compress/zip/archive.rn",
                include_str!("../../../std/compress/zip/archive.rn"),
            ),
            (
                "std/compress/zip/contents.rn",
                include_str!("../../../std/compress/zip/contents.rn"),
            ),
            (
                "std/compress/zip/directory.rn",
                include_str!("../../../std/compress/zip/directory.rn"),
            ),
            (
                "std/compress/zip/dos_time.rn",
                include_str!("../../../std/compress/zip/dos_time.rn"),
            ),
            (
                "std/compress/zip/ending.rn",
                include_str!("../../../std/compress/zip/ending.rn"),
            ),
            (
                "std/compress/zip/entry.rn",
                include_str!("../../../std/compress/zip/entry.rn"),
            ),
            (
                "std/compress/zip/file.rn",
                include_str!("../../../std/compress/zip/file.rn"),
            ),
            (
                "std/compress/zip/label.rn",
                include_str!("../../../std/compress/zip/label.rn"),
            ),
            (
                "std/compress/zip/reader.rn",
                include_str!("../../../std/compress/zip/reader.rn"),
            ),
            (
                "std/compress/zip/record.rn",
                include_str!("../../../std/compress/zip/record.rn"),
            ),
            (
                "std/compress/zip/storage.rn",
                include_str!("../../../std/compress/zip/storage.rn"),
            ),
            (
                "std/compress/zip/writer.rn",
                include_str!("../../../std/compress/zip/writer.rn"),
            ),
            (
                "std/compress/zip/written.rn",
                include_str!("../../../std/compress/zip/written.rn"),
            ),
            (
                "std/compress/zlib.rn",
                include_str!("../../../std/compress/zlib.rn"),
            ),
        ],
    ),
    (
        "crypto",
        &[
            (
                "std/crypto/crypto.rn",
                include_str!("../../../std/crypto/crypto.rn"),
            ),
            (
                "std/crypto/aes_gcm.rn",
                include_str!("../../../std/crypto/aes_gcm.rn"),
            ),
            (
                "std/crypto/bcrypt.rn",
                include_str!("../../../std/crypto/bcrypt.rn"),
            ),
            (
                "std/crypto/blowfish_tables.rn",
                include_str!("../../../std/crypto/blowfish_tables.rn"),
            ),
            (
                "std/crypto/ed25519.rn",
                include_str!("../../../std/crypto/ed25519.rn"),
            ),
            (
                "std/crypto/eksblowfish.rn",
                include_str!("../../../std/crypto/eksblowfish.rn"),
            ),
            (
                "std/crypto/error.rn",
                include_str!("../../../std/crypto/error.rn"),
            ),
            (
                "std/crypto/lib.rn",
                include_str!("../../../std/crypto/lib.rn"),
            ),
            (
                "std/crypto/password.rn",
                include_str!("../../../std/crypto/password.rn"),
            ),
            (
                "std/crypto/pkcs5.rn",
                include_str!("../../../std/crypto/pkcs5.rn"),
            ),
            (
                "std/crypto/secret.rn",
                include_str!("../../../std/crypto/secret.rn"),
            ),
            (
                "std/crypto/subtle.rn",
                include_str!("../../../std/crypto/subtle.rn"),
            ),
        ],
    ),
    (
        "csv",
        &[
            ("std/csv/csv.rn", include_str!("../../../std/csv/csv.rn")),
            (
                "std/csv/builder.rn",
                include_str!("../../../std/csv/builder.rn"),
            ),
            (
                "std/csv/defaults.rn",
                include_str!("../../../std/csv/defaults.rn"),
            ),
            (
                "std/csv/error.rn",
                include_str!("../../../std/csv/error.rn"),
            ),
            (
                "std/csv/lead_byte.rn",
                include_str!("../../../std/csv/lead_byte.rn"),
            ),
            (
                "std/csv/lexer.rn",
                include_str!("../../../std/csv/lexer.rn"),
            ),
            (
                "std/csv/parser.rn",
                include_str!("../../../std/csv/parser.rn"),
            ),
            (
                "std/csv/place.rn",
                include_str!("../../../std/csv/place.rn"),
            ),
            (
                "std/csv/token.rn",
                include_str!("../../../std/csv/token.rn"),
            ),
        ],
    ),
    (
        "digest",
        &[
            (
                "std/digest/digest.rn",
                include_str!("../../../std/digest/digest.rn"),
            ),
            (
                "std/digest/sha512.rn",
                include_str!("../../../std/digest/sha512.rn"),
            ),
            (
                "std/digest/md5.rn",
                include_str!("../../../std/digest/md5.rn"),
            ),
            (
                "std/digest/hex.rn",
                include_str!("../../../std/digest/hex.rn"),
            ),
        ],
    ),
    (
        "file_utils",
        &[
            (
                "std/file_utils/file_utils.rn",
                include_str!("../../../std/file_utils/file_utils.rn"),
            ),
            (
                "std/file_utils/copy.rn",
                include_str!("../../../std/file_utils/copy.rn"),
            ),
            (
                "std/file_utils/entry.rn",
                include_str!("../../../std/file_utils/entry.rn"),
            ),
            (
                "std/file_utils/path.rn",
                include_str!("../../../std/file_utils/path.rn"),
            ),
        ],
    ),
    (
        "http",
        &[
            (
                "std/http/http.rn",
                include_str!("../../../std/http/http.rn"),
            ),
            (
                "std/http/websocket.rn",
                include_str!("../../../std/http/websocket.rn"),
            ),
            (
                "std/http/connection.rn",
                include_str!("../../../std/http/connection.rn"),
            ),
            (
                "std/http/params.rn",
                include_str!("../../../std/http/params.rn"),
            ),
            (
                "std/http/gzip.rn",
                include_str!("../../../std/http/gzip.rn"),
            ),
            (
                "std/http/client/client.rn",
                include_str!("../../../std/http/client/client.rn"),
            ),
            (
                "std/http/client/errors.rn",
                include_str!("../../../std/http/client/errors.rn"),
            ),
            (
                "std/http/client/inbound.rn",
                include_str!("../../../std/http/client/inbound.rn"),
            ),
            (
                "std/http/client/request.rn",
                include_str!("../../../std/http/client/request.rn"),
            ),
            (
                "std/http/client/response.rn",
                include_str!("../../../std/http/client/response.rn"),
            ),
            (
                "std/http/client/text.rn",
                include_str!("../../../std/http/client/text.rn"),
            ),
            (
                "std/http/client/url.rn",
                include_str!("../../../std/http/client/url.rn"),
            ),
            (
                "std/http/cookie/attribute.rn",
                include_str!("../../../std/http/cookie/attribute.rn"),
            ),
            (
                "std/http/cookie/cookie.rn",
                include_str!("../../../std/http/cookie/cookie.rn"),
            ),
            (
                "std/http/cookie/cookies.rn",
                include_str!("../../../std/http/cookie/cookies.rn"),
            ),
            (
                "std/http/cookie/details.rn",
                include_str!("../../../std/http/cookie/details.rn"),
            ),
            (
                "std/http/cookie/grammar.rn",
                include_str!("../../../std/http/cookie/grammar.rn"),
            ),
            (
                "std/http/cookie/http_date.rn",
                include_str!("../../../std/http/cookie/http_date.rn"),
            ),
            (
                "std/http/cookie/instant.rn",
                include_str!("../../../std/http/cookie/instant.rn"),
            ),
        ],
    ),
    (
        "json",
        &[
            (
                "std/json/json.rn",
                include_str!("../../../std/json/json.rn"),
            ),
            ("std/json/any.rn", include_str!("../../../std/json/any.rn")),
            (
                "std/json/builder.rn",
                include_str!("../../../std/json/builder.rn"),
            ),
            (
                "std/json/builder/escapes.rn",
                include_str!("../../../std/json/builder/escapes.rn"),
            ),
            (
                "std/json/builder/numbers.rn",
                include_str!("../../../std/json/builder/numbers.rn"),
            ),
            (
                "std/json/bytes.rn",
                include_str!("../../../std/json/bytes.rn"),
            ),
            (
                "std/json/converters.rn",
                include_str!("../../../std/json/converters.rn"),
            ),
            (
                "std/json/error.rn",
                include_str!("../../../std/json/error.rn"),
            ),
            (
                "std/json/reader.rn",
                include_str!("../../../std/json/reader.rn"),
            ),
            (
                "std/json/reader/escapes.rn",
                include_str!("../../../std/json/reader/escapes.rn"),
            ),
            (
                "std/json/reader/fault.rn",
                include_str!("../../../std/json/reader/fault.rn"),
            ),
            (
                "std/json/reader/numbers.rn",
                include_str!("../../../std/json/reader/numbers.rn"),
            ),
        ],
    ),
    (
        "levenshtein",
        &[(
            "std/levenshtein/levenshtein.rn",
            include_str!("../../../std/levenshtein/levenshtein.rn"),
        )],
    ),
    (
        "log",
        &[
            ("std/log/log.rn", include_str!("../../../std/log/log.rn")),
            (
                "std/log/backend.rn",
                include_str!("../../../std/log/backend.rn"),
            ),
            (
                "std/log/builder.rn",
                include_str!("../../../std/log/builder.rn"),
            ),
            (
                "std/log/entry.rn",
                include_str!("../../../std/log/entry.rn"),
            ),
            (
                "std/log/metadata.rn",
                include_str!("../../../std/log/metadata.rn"),
            ),
            (
                "std/log/one_line.rn",
                include_str!("../../../std/log/one_line.rn"),
            ),
            (
                "std/log/severity.rn",
                include_str!("../../../std/log/severity.rn"),
            ),
            (
                "std/log/value.rn",
                include_str!("../../../std/log/value.rn"),
            ),
        ],
    ),
    (
        "mysql",
        &[
            (
                "std/mysql/mysql.rn",
                include_str!("../../../std/mysql/mysql.rn"),
            ),
            (
                "std/mysql/errors.rn",
                include_str!("../../../std/mysql/errors.rn"),
            ),
            (
                "std/mysql/bytes.rn",
                include_str!("../../../std/mysql/bytes.rn"),
            ),
            (
                "std/mysql/options.rn",
                include_str!("../../../std/mysql/options.rn"),
            ),
            (
                "std/mysql/wire.rn",
                include_str!("../../../std/mysql/wire.rn"),
            ),
            (
                "std/mysql/columns.rn",
                include_str!("../../../std/mysql/columns.rn"),
            ),
            (
                "std/mysql/text_form.rn",
                include_str!("../../../std/mysql/text_form.rn"),
            ),
            (
                "std/mysql/value.rn",
                include_str!("../../../std/mysql/value.rn"),
            ),
            (
                "std/mysql/rows.rn",
                include_str!("../../../std/mysql/rows.rn"),
            ),
            (
                "std/mysql/trust.rn",
                include_str!("../../../std/mysql/trust.rn"),
            ),
            (
                "std/mysql/login.rn",
                include_str!("../../../std/mysql/login.rn"),
            ),
            (
                "std/mysql/connection.rn",
                include_str!("../../../std/mysql/connection.rn"),
            ),
        ],
    ),
    (
        "oauth2",
        &[
            (
                "std/oauth2/oauth2.rn",
                include_str!("../../../std/oauth2/oauth2.rn"),
            ),
            (
                "std/oauth2/access_token.rn",
                include_str!("../../../std/oauth2/access_token.rn"),
            ),
            (
                "std/oauth2/address.rn",
                include_str!("../../../std/oauth2/address.rn"),
            ),
            (
                "std/oauth2/answer.rn",
                include_str!("../../../std/oauth2/answer.rn"),
            ),
            (
                "std/oauth2/client.rn",
                include_str!("../../../std/oauth2/client.rn"),
            ),
            (
                "std/oauth2/pkce.rn",
                include_str!("../../../std/oauth2/pkce.rn"),
            ),
            (
                "std/oauth2/session.rn",
                include_str!("../../../std/oauth2/session.rn"),
            ),
            (
                "std/oauth2/text.rn",
                include_str!("../../../std/oauth2/text.rn"),
            ),
        ],
    ),
    (
        "option_parser",
        &[
            (
                "std/option_parser/option_parser.rn",
                include_str!("../../../std/option_parser/option_parser.rn"),
            ),
            (
                "std/option_parser/declared.rn",
                include_str!("../../../std/option_parser/declared.rn"),
            ),
            (
                "std/option_parser/flag_value.rn",
                include_str!("../../../std/option_parser/flag_value.rn"),
            ),
            (
                "std/option_parser/found.rn",
                include_str!("../../../std/option_parser/found.rn"),
            ),
            (
                "std/option_parser/handler.rn",
                include_str!("../../../std/option_parser/handler.rn"),
            ),
            (
                "std/option_parser/match.rn",
                include_str!("../../../std/option_parser/match.rn"),
            ),
            (
                "std/option_parser/parse_error.rn",
                include_str!("../../../std/option_parser/parse_error.rn"),
            ),
            (
                "std/option_parser/result.rn",
                include_str!("../../../std/option_parser/result.rn"),
            ),
            (
                "std/option_parser/settings.rn",
                include_str!("../../../std/option_parser/settings.rn"),
            ),
        ],
    ),
    (
        "postgres",
        &[
            (
                "std/postgres/postgres.rn",
                include_str!("../../../std/postgres/postgres.rn"),
            ),
            (
                "std/postgres/errors.rn",
                include_str!("../../../std/postgres/errors.rn"),
            ),
            (
                "std/postgres/bytes.rn",
                include_str!("../../../std/postgres/bytes.rn"),
            ),
            (
                "std/postgres/options.rn",
                include_str!("../../../std/postgres/options.rn"),
            ),
            (
                "std/postgres/wire.rn",
                include_str!("../../../std/postgres/wire.rn"),
            ),
            (
                "std/postgres/type_names.rn",
                include_str!("../../../std/postgres/type_names.rn"),
            ),
            (
                "std/postgres/columns.rn",
                include_str!("../../../std/postgres/columns.rn"),
            ),
            (
                "std/postgres/value.rn",
                include_str!("../../../std/postgres/value.rn"),
            ),
            (
                "std/postgres/rows.rn",
                include_str!("../../../std/postgres/rows.rn"),
            ),
            (
                "std/postgres/trust.rn",
                include_str!("../../../std/postgres/trust.rn"),
            ),
            (
                "std/postgres/saslprep_tables.rn",
                include_str!("../../../std/postgres/saslprep_tables.rn"),
            ),
            (
                "std/postgres/saslprep.rn",
                include_str!("../../../std/postgres/saslprep.rn"),
            ),
            (
                "std/postgres/scram.rn",
                include_str!("../../../std/postgres/scram.rn"),
            ),
            (
                "std/postgres/login.rn",
                include_str!("../../../std/postgres/login.rn"),
            ),
            (
                "std/postgres/connection.rn",
                include_str!("../../../std/postgres/connection.rn"),
            ),
        ],
    ),
    (
        "string_scanner",
        &[(
            "std/string_scanner/string_scanner.rn",
            include_str!("../../../std/string_scanner/string_scanner.rn"),
        )],
    ),
    (
        "tls",
        &[
            ("std/tls/tls.rn", include_str!("../../../std/tls/tls.rn")),
            (
                "std/tls/client_hello.rn",
                include_str!("../../../std/tls/client_hello.rn"),
            ),
            (
                "std/tls/context.rn",
                include_str!("../../../std/tls/context.rn"),
            ),
            (
                "std/tls/engine.rn",
                include_str!("../../../std/tls/engine.rn"),
            ),
            (
                "std/tls/error.rn",
                include_str!("../../../std/tls/error.rn"),
            ),
            ("std/tls/lib.rn", include_str!("../../../std/tls/lib.rn")),
            (
                "std/tls/names.rn",
                include_str!("../../../std/tls/names.rn"),
            ),
            ("std/tls/rsa.rn", include_str!("../../../std/tls/rsa.rn")),
            (
                "std/tls/settings.rn",
                include_str!("../../../std/tls/settings.rn"),
            ),
            (
                "std/tls/socket.rn",
                include_str!("../../../std/tls/socket.rn"),
            ),
        ],
    ),
    (
        "uri",
        &[
            ("std/uri/uri.rn", include_str!("../../../std/uri/uri.rn")),
            (
                "std/uri/encoding.rn",
                include_str!("../../../std/uri/encoding.rn"),
            ),
            ("std/uri/host.rn", include_str!("../../../std/uri/host.rn")),
            (
                "std/uri/params.rn",
                include_str!("../../../std/uri/params.rn"),
            ),
            (
                "std/uri/parser.rn",
                include_str!("../../../std/uri/parser.rn"),
            ),
            (
                "std/uri/punycode.rn",
                include_str!("../../../std/uri/punycode.rn"),
            ),
            (
                "std/uri/resolve.rn",
                include_str!("../../../std/uri/resolve.rn"),
            ),
            (
                "std/uri/writing.rn",
                include_str!("../../../std/uri/writing.rn"),
            ),
        ],
    ),
    (
        "uuid",
        &[
            (
                "std/uuid/uuid.rn",
                include_str!("../../../std/uuid/uuid.rn"),
            ),
            (
                "std/uuid/namespace.rn",
                include_str!("../../../std/uuid/namespace.rn"),
            ),
            (
                "std/uuid/parse_error.rn",
                include_str!("../../../std/uuid/parse_error.rn"),
            ),
            (
                "std/uuid/text.rn",
                include_str!("../../../std/uuid/text.rn"),
            ),
            (
                "std/uuid/variant.rn",
                include_str!("../../../std/uuid/variant.rn"),
            ),
            (
                "std/uuid/version.rn",
                include_str!("../../../std/uuid/version.rn"),
            ),
        ],
    ),
    (
        "zstd",
        &[
            (
                "std/zstd/zstd.rn",
                include_str!("../../../std/zstd/zstd.rn"),
            ),
            ("std/zstd/lib.rn", include_str!("../../../std/zstd/lib.rn")),
        ],
    ),
    (
        "yaml",
        &[
            (
                "std/yaml/yaml.rn",
                include_str!("../../../std/yaml/yaml.rn"),
            ),
            ("std/yaml/any.rn", include_str!("../../../std/yaml/any.rn")),
            (
                "std/yaml/builder.rn",
                include_str!("../../../std/yaml/builder.rn"),
            ),
            (
                "std/yaml/builder/bytes.rn",
                include_str!("../../../std/yaml/builder/bytes.rn"),
            ),
            (
                "std/yaml/builder/numbers.rn",
                include_str!("../../../std/yaml/builder/numbers.rn"),
            ),
            (
                "std/yaml/builder/strings.rn",
                include_str!("../../../std/yaml/builder/strings.rn"),
            ),
            (
                "std/yaml/bytes.rn",
                include_str!("../../../std/yaml/bytes.rn"),
            ),
            (
                "std/yaml/converters.rn",
                include_str!("../../../std/yaml/converters.rn"),
            ),
            (
                "std/yaml/error.rn",
                include_str!("../../../std/yaml/error.rn"),
            ),
            (
                "std/yaml/message.rn",
                include_str!("../../../std/yaml/message.rn"),
            ),
            (
                "std/yaml/reader.rn",
                include_str!("../../../std/yaml/reader.rn"),
            ),
            (
                "std/yaml/reader/anchors.rn",
                include_str!("../../../std/yaml/reader/anchors.rn"),
            ),
            (
                "std/yaml/reader/block.rn",
                include_str!("../../../std/yaml/reader/block.rn"),
            ),
            (
                "std/yaml/reader/block_scalar.rn",
                include_str!("../../../std/yaml/reader/block_scalar.rn"),
            ),
            (
                "std/yaml/reader/flow.rn",
                include_str!("../../../std/yaml/reader/flow.rn"),
            ),
            (
                "std/yaml/reader/members.rn",
                include_str!("../../../std/yaml/reader/members.rn"),
            ),
            (
                "std/yaml/reader/places.rn",
                include_str!("../../../std/yaml/reader/places.rn"),
            ),
            (
                "std/yaml/reader/properties.rn",
                include_str!("../../../std/yaml/reader/properties.rn"),
            ),
            (
                "std/yaml/reader/quoted.rn",
                include_str!("../../../std/yaml/reader/quoted.rn"),
            ),
            (
                "std/yaml/reader/scalars.rn",
                include_str!("../../../std/yaml/reader/scalars.rn"),
            ),
            (
                "std/yaml/scalar.rn",
                include_str!("../../../std/yaml/scalar.rn"),
            ),
            (
                "std/yaml/scalar/numbers.rn",
                include_str!("../../../std/yaml/scalar/numbers.rn"),
            ),
            (
                "std/yaml/scalar/times.rn",
                include_str!("../../../std/yaml/scalar/times.rn"),
            ),
        ],
    ),
];

/// Whether `name` is a standard drop.
/// The standard drops' names (`http`, `json`, ...).
pub fn std_drop_names() -> Vec<&'static str> {
    STD_DROPS.iter().map(|(n, _)| *n).collect()
}

pub fn is_std_drop(name: &str) -> bool {
    STD_DROPS.iter().any(|(n, _)| *n == name)
}

/// Parses the standard drop `name` into `map`.
pub fn load_std_drop(name: &str, map: &mut SourceMap) -> Option<(Drop, Vec<Diagnostic>)> {
    load_std_drop_with(name, map, false)
}

/// [`load_std_drop`], from its interface file's trees when `interfaces`
/// and it's up to date ([`load_with`]).
pub fn load_std_drop_with(
    name: &str,
    map: &mut SourceMap,
    interfaces: bool,
) -> Option<(Drop, Vec<Diagnostic>)> {
    let (_, sources) = STD_DROPS.iter().find(|(n, _)| *n == name)?;
    let namespace = rain_syntax::naming::to_camel_case(name);
    Some(embedded(name, &namespace, sources, map, interfaces))
}

/// The source tree this compiler was built from, when it's still there:
/// debug builds compare their embedded std with it ([`stale`]).
#[cfg(any(debug_assertions, test))]
fn source_root() -> Option<PathBuf> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.join("std/core/core.rn").is_file().then_some(root)
}

/// The directories an embedded drop's files come from: `std/NAME`, or
/// core's three layers.
#[cfg(any(debug_assertions, test))]
fn drop_dirs(name: &str) -> Vec<String> {
    if name == "core" {
        vec!["std/core".into(), "std/alloc".into(), "std/os".into()]
    } else {
        vec![format!("std/{name}")]
    }
}

/// The `.rn` files under `dir`, tests and their data left out, as paths
/// like `std/digest/hex.rn`, sorted.
#[cfg(any(debug_assertions, test))]
fn rn_files(root: &std::path::Path, dir: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_string()];
    while let Some(d) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&d)) else {
            continue;
        };
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            let path = format!("{d}/{n}");
            if e.path().is_dir() {
                if n != "test" {
                    todo.push(path);
                }
            } else if n.ends_with(".rn") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// How an embedded drop differs from the source tree it was built from:
/// a std file this compiler doesn't embed (it must be listed in core.rs,
/// and in selfhost/driver/src/driver/core.rn), or one changed since the
/// build. Without these, the first sign is E0402 for a type that's there
/// on disk. Empty when the tree is gone.
#[cfg(debug_assertions)]
fn stale(name: &str, sources: &[(&str, &str)]) -> Vec<String> {
    let Some(root) = source_root() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for dir in drop_dirs(name) {
        for path in rn_files(&root, &dir) {
            // One of the two files of C names, whichever this command uses.
            let c_names = path == LIBC_LLP64.0 || path == "std/core/libc.rn";
            if c_names || sources.iter().any(|(p, _)| *p == path) {
                continue;
            }
            out.push(format!(
                "{path} isn't in this rain: list it in crates/driver/src/core.rs and selfhost/driver/src/driver/core.rn, then `cargo build`"
            ));
        }
    }
    for (path, text) in sources {
        if let Ok(now) = std::fs::read_to_string(root.join(path))
            && now != *text
        {
            out.push(format!(
                "{path} changed since this rain was built: `cargo build` to use the new text"
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every std file is embedded, in the drop whose directory holds it.
    #[test]
    fn every_std_file_is_embedded() {
        let root = source_root().expect("the source tree");
        let mut missing = Vec::new();
        for (name, sources) in std::iter::once(("core", FILES)).chain(STD_DROPS.iter().copied()) {
            for dir in drop_dirs(name) {
                for path in rn_files(&root, &dir) {
                    if path != LIBC_LLP64.0 && !sources.iter().any(|(p, _)| *p == path) {
                        missing.push(path);
                    }
                }
            }
        }
        assert!(missing.is_empty(), "not embedded in core.rs: {missing:?}");
    }

    /// The selfhost driver embeds the same files.
    #[test]
    fn selfhost_lists_the_same_files() {
        let root = source_root().expect("the source tree");
        let text = std::fs::read_to_string(root.join("selfhost/driver/src/driver/core.rn"))
            .expect("selfhost core.rn");
        let mut theirs: Vec<&str> = text
            .split('"')
            .filter(|s| s.starts_with("std/") && s.ends_with(".rn"))
            .collect();
        let mut ours: Vec<&str> = FILES
            .iter()
            .chain(STD_DROPS.iter().flat_map(|(_, f)| f.iter()))
            .map(|(p, _)| *p)
            .chain(std::iter::once(LIBC_LLP64.0))
            .collect();
        theirs.sort();
        theirs.dedup();
        ours.sort();
        assert_eq!(
            ours, theirs,
            "core.rs and selfhost core.rn list different std files"
        );
    }
}
