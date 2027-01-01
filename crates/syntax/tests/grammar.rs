//! Keeps GRAMMAR.md honest: every ```rain block must parse without errors and
//! already be in `rain fmt` style; every ```rain-error CODE block must report
//! that code.

use rain_diagnostics::FileId;
use rain_syntax::{fmt, parse};

struct Example {
    line: usize,
    expect_error: Option<String>,
    code: String,
}

fn examples() -> Vec<Example> {
    let text =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../GRAMMAR.md")).unwrap();
    let mut out = Vec::new();
    let mut current: Option<Example> = None;
    for (i, line) in text.lines().enumerate() {
        match &mut current {
            None => {
                if let Some(rest) = line.strip_prefix("```rain") {
                    let rest = rest.trim();
                    let expect_error = rest.strip_prefix("-error").map(|c| c.trim().to_string());
                    if rest.is_empty() || expect_error.is_some() {
                        current = Some(Example {
                            line: i + 1,
                            expect_error,
                            code: String::new(),
                        });
                    }
                }
            }
            Some(ex) => {
                if line == "```" {
                    out.push(current.take().unwrap());
                } else {
                    ex.code.push_str(line);
                    ex.code.push('\n');
                }
            }
        }
    }
    out
}

#[test]
fn grammar_examples() {
    let examples = examples();
    assert!(
        examples.len() >= 10,
        "found only {} examples",
        examples.len()
    );
    let mut failures = Vec::new();
    for ex in &examples {
        let p = parse(FileId(0), &ex.code);
        let codes: Vec<&str> = p.errors.iter().map(|e| e.code.id).collect();
        match &ex.expect_error {
            Some(code) => {
                if !codes.contains(&code.as_str()) {
                    failures.push(format!(
                        "GRAMMAR.md:{}: expected {code}, got {codes:?}",
                        ex.line
                    ));
                }
            }
            None => {
                if !p.errors.is_empty() {
                    failures.push(format!(
                        "GRAMMAR.md:{}: {}",
                        ex.line,
                        p.errors
                            .iter()
                            .map(|e| format!("{} {}", e.code.id, e.message))
                            .collect::<Vec<_>>()
                            .join("; ")
                    ));
                    continue;
                }
                match fmt::format_source(FileId(0), &ex.code) {
                    Ok(formatted) if formatted == ex.code => {}
                    Ok(formatted) => failures.push(format!(
                        "GRAMMAR.md:{}: not in rain fmt style; rain fmt gives:\n{formatted}",
                        ex.line
                    )),
                    Err(e) => {
                        failures.push(format!("GRAMMAR.md:{}: rain fmt failed: {e}", ex.line))
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
