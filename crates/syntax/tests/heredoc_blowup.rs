//! Found by fuzzing (fuzz/fuzz_targets/parse.rs): heredoc bodies whose
//! lines hold unclosed `#{`, nested inside one another, were lexed again
//! from every line to the end of the file. These 6 KB inputs took 8 s
//! and over 2 GB to lex; now they take milliseconds.

use rain_diagnostics::FileId;
use std::time::{Duration, Instant};

fn quick(src: &str) {
    let t = Instant::now();
    let lexed = rain_syntax::lexer::lex(FileId(0), src);
    let parsed = rain_syntax::parse(FileId(0), src);
    let _ = rain_syntax::fmt::format_source(FileId(0), src);
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "took {:?}",
        t.elapsed()
    );
    assert!(lexed.tokens.len() < 10 * src.len());
    assert!(!parsed.errors.is_empty());
}

#[test]
fn nested_unclosed_interpolations_in_heredocs_lex_in_linear_time() {
    quick(include_str!("data/heredoc_blowup.txt"));
    quick(include_str!("data/heredoc_blowup2.txt"));
}

#[test]
fn an_interpolation_may_span_heredoc_lines() {
    let src = "x = <<-T\n  a #{1 +\n  2} b\n  T\ny = 1\n";
    let parsed = rain_syntax::parse(FileId(0), src);
    assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
}
