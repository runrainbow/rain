//! Prints a file's syntax tree (for debugging the parser).
fn main() {
    let path = std::env::args().nth(1).expect("a .rn file");
    let text = std::fs::read_to_string(&path).expect("readable");
    let parsed = rain_syntax::parse(rain_diagnostics::FileId(0), &text);
    for e in &parsed.errors {
        eprintln!("error: {}", e.message);
    }
    print!("{}", rain_syntax::dump::file(&parsed.file));
}
