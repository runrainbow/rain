//! Sets `RAIN_CODEGEN_BUILD`, a hash of the backend's sources and the
//! runtime's, which the driver puts in every object-cache key: a compiler
//! rebuilt with other code generation can't reuse objects an older build
//! made from the same IR (security review, finding 28). It changes only
//! when one of these files does, so ordinary rebuilds of the compiler keep
//! the cache.

use std::hash::{DefaultHasher, Hasher};
use std::path::Path;

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![
        root.join("../../runtime/rain_rt.c"),
        root.join("Cargo.toml"),
        // The checks the backend leaves out,
        // shared with `rain audit --panics`.
        root.join("../mir/src/proven.rs"),
    ];
    let mut src: Vec<_> = std::fs::read_dir(root.join("src"))
        .expect("codegen sources")
        .map(|e| e.expect("codegen source").path())
        .collect();
    src.sort();
    files.extend(src);
    let mut h = DefaultHasher::new();
    for f in &files {
        println!("cargo:rerun-if-changed={}", f.display());
        h.write(f.file_name().expect("file name").as_encoded_bytes());
        h.write(&std::fs::read(f).expect("codegen source"));
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=RAIN_CODEGEN_BUILD={:016x}", h.finish());
}
