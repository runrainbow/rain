use std::collections::HashMap;

fn main() {
    let n: i64 = std::hint::black_box(1_000_000);
    let mut h: HashMap<i64, i64> = HashMap::new();
    let mut i = 0;
    while i < n {
        h.insert(i, i * 2);
        i += 1;
    }
    let mut total: i64 = 0;
    let mut j = 0;
    while j < 5 * n {
        total += h[&(j % n)];
        j += 1;
    }
    println!("{total}");
    println!("{}", h.len());
}
