// Lazy iterators: Rust's iterator chains, which borrow the words (what
// Rain's lent chains are designed to match; iter_lazy.rn).
use std::hint::black_box;

fn main() {
    let k: i64 = black_box(3);
    let n: i64 = 10_000_000;
    let mut total: i64 = 0;
    for _ in 0..20 {
        total += (0..n).filter(|x| x % k == 0).map(|x| x * 2).sum::<i64>();
    }
    println!("{total}");

    let words: Vec<String> = (0..100_000).map(|i| format!("w{i}")).collect();
    let prefix = black_box("w9");
    let mut sizes: i64 = 0;
    for _ in 0..200 {
        sizes += words
            .iter()
            .filter(|w| w.starts_with(prefix))
            .map(|w| w.len() as i64)
            .take(3)
            .sum::<i64>();
    }
    println!("{sizes}");
}
