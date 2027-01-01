//! `rain audit --copies` (SPEC §1): every place the compiler copies a lent
//! `String`, or a constant, because the code keeps it. The copies aren't
//! written in the code, so this is how to find one that costs too much.
//!
//! Only the program's own code and its dependencies' are listed, not the
//! standard library's.

use crate::drop::Project;
use rain_mir::Program;
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// The report as JSON (`--format=json`; version 1).
pub fn json(project: &Project, p: &Program) -> Value {
    let std: BTreeSet<u32> = p
        .drops
        .iter()
        .filter(|d| d.core || project.drops.iter().any(|x| x.std && x.name == d.name))
        .flat_map(|d| d.files.iter().map(|f| f.0))
        .collect();
    let copies: Vec<Value> = p
        .copies
        .iter()
        .filter(|(s, _)| !std.contains(&s.file.0))
        .map(|(s, captured)| {
            let f = project.map.file(s.file);
            let at = f.line_col(s.start);
            let text = f.text.get(s.start as usize..s.end as usize).unwrap_or("");
            json!({"file": f.name, "line": at.line, "col": at.col, "text": text, "captured": captured})
        })
        .collect();
    json!({"version": 1, "count": copies.len(), "copies": copies})
}

/// The report as text.
pub fn text(project: &Project, p: &Program) -> String {
    let v = json(project, p);
    let mut out = String::new();
    for c in v["copies"].as_array().into_iter().flatten() {
        let text = c["text"].as_str().unwrap_or("");
        let mut lines = text.lines();
        let first = lines.next().unwrap_or("");
        let more = if lines.next().is_some() { " ..." } else { "" };
        let what = match c["captured"].as_str() {
            Some(name) => format!("`{name}`, captured here, is copied"),
            None => format!("`{first}{more}` is copied"),
        };
        out.push_str(&format!(
            "{}:{}:{}: {what}\n",
            c["file"].as_str().unwrap_or("?"),
            c["line"],
            c["col"],
        ));
    }
    let n = v["count"].as_u64().unwrap_or(0);
    out.push_str(&format!(
        "{n} automatic cop{} (written `.clone`s aren't listed)\n",
        if n == 1 { "y" } else { "ies" }
    ));
    out
}
