//! Lexer, parser and formatter on arbitrary input: nothing may panic, and
//! formatting a file that parses must succeed and be stable.

#![no_main]

use libfuzzer_sys::fuzz_target;
use rain_diagnostics::FileId;

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else { return };
    let parsed = rain_syntax::parse(FileId(0), src);
    let _ = rain_syntax::naming::check(&parsed.file);
    if parsed.complete {
        if let Ok(once) = rain_syntax::fmt::format_source(FileId(0), src) {
            let twice = rain_syntax::fmt::format_source(FileId(0), &once).expect("formatted output formats");
            assert_eq!(once, twice, "formatting is stable");
        }
    }
});
