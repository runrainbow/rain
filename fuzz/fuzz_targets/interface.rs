//! Interface files are untrusted input (docs/interfaces.md, "Safety"):
//! reading one, and decoding its trees, records and bodies, never panics,
//! overflows the stack or allocates without bound, whatever the bytes.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rain_diagnostics::{FileId, Span};
use rain_hir::interface_file::{File, decode_tree};
use rain_hir::{NameIndex, Program};

fn decode(data: &[u8]) {
    let text = "x".repeat(4096);
    let def = Span::new(FileId(0), 0, 4096);
    // As a whole file, past its checksums.
    if let Some(f) = File::read(data.to_vec()) {
        for t in f.trees().into_iter().flatten() {
            let _ = decode_tree(&t, FileId(0), &text);
        }
        let _ = f.records();
        let mut names = NameIndex::default();
        let mut prog = Program::default();
        for (_, _, b) in f.bodies().into_iter().flatten() {
            let _ = names.decode(&mut prog, &b, def);
        }
    }
    // Its pieces on their own, which a mutated whole file rarely reaches.
    let lossy = String::from_utf8_lossy(data);
    let _ = decode_tree(data, FileId(0), &lossy);
    let _ = decode_tree(data, FileId(0), &text);
    let _ = NameIndex::default().decode(&mut Program::default(), data, def);
}

fuzz_target!(|data: &[u8]| {
    // The compiler decodes on a 1 GB stack (its main thread's); so here.
    let data = data.to_vec();
    std::thread::Builder::new()
        .stack_size(1 << 30)
        .spawn(move || decode(&data))
        .expect("a thread")
        .join()
        .expect("decoding never panics");
});
