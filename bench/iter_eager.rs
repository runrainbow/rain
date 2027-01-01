// Lazy iterators: eager chains, a Vec at each step (iter_eager.rn).
use std::hint::black_box;

fn main() {
    let k: i64 = black_box(3);
    let n: i64 = 10_000_000;
    let mut total: i64 = 0;
    for _ in 0..20 {
        let kept: Vec<i64> = (0..n).filter(|x| x % k == 0).collect();
        let doubled: Vec<i64> = kept.iter().map(|x| x * 2).collect();
        total += doubled.iter().sum::<i64>();
    }
    println!("{total}");

    let words: Vec<String> = (0..100_000).map(|i| format!("w{i}")).collect();
    let prefix = black_box("w9");
    let mut sizes: i64 = 0;
    for _ in 0..200 {
        let kept: Vec<String> = words.iter().filter(|w| w.starts_with(prefix)).cloned().collect();
        let lens: Vec<i64> = kept.iter().map(|w| w.len() as i64).collect();
        let firsts: Vec<i64> = lens[..3].to_vec();
        sizes += firsts[0] + firsts[1] + firsts[2];
    }
    println!("{sizes}");
}
