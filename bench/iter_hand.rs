// Lazy iterators, the baseline: the loops written by hand (iter_hand.rn).
use std::hint::black_box;

fn main() {
    let k: i64 = black_box(3);
    let n: i64 = 10_000_000;
    let mut total: i64 = 0;
    for _ in 0..20 {
        let mut i = 0;
        while i < n {
            if i % k == 0 {
                total += i * 2;
            }
            i += 1;
        }
    }
    println!("{total}");

    let words: Vec<String> = (0..100_000).map(|i| format!("w{i}")).collect();
    let prefix = black_box("w9");
    let mut sizes: i64 = 0;
    for _ in 0..200 {
        let mut firsts: Vec<i64> = Vec::new();
        let mut j = 0;
        while j < words.len() && firsts.len() < 3 {
            if words[j].starts_with(prefix) {
                firsts.push(words[j].len() as i64);
            }
            j += 1;
        }
        sizes += firsts[0] + firsts[1] + firsts[2];
    }
    println!("{sizes}");
}
