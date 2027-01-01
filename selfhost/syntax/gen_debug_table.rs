fn ranges(pred: impl Fn(char) -> bool) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for u in 0..=0x10FFFFu32 {
        let Some(c) = char::from_u32(u) else { continue };
        if pred(c) {
            match out.last_mut() {
                Some(r) if r.1 + 1 == u => r.1 = u,
                _ => out.push((u, u)),
            }
        }
    }
    out
}
fn main() {
    let special = |c: char| matches!(c, '\0' | '\t' | '\r' | '\n' | '\\' | '"' | '\'');
    // Escaped even when not first: not printable.
    let unprintable = ranges(|c| !special(c) && format!("{:?}", format!("a{c}")).contains("\\u{"));
    // Escaped only when first: grapheme extend (and printable).
    let extend = ranges(|c| {
        !special(c)
            && format!("{:?}", c.to_string()).contains("\\u{")
            && !format!("{:?}", format!("a{c}")).contains("\\u{")
    });
    for (name, rs) in [("unprintable", unprintable), ("extend", extend)] {
        println!("{name} {}", rs.len());
        for (a, b) in rs {
            println!("{a:x} {b:x}");
        }
    }
}
