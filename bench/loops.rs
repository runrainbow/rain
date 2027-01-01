fn main() {
    let n: i64 = std::hint::black_box(300_000_000);
    let mut total: i64 = 0;
    let mut i: i64 = 0;
    while i < n {
        total += (i * i) % 7;
        i += 1;
    }
    println!("{total}");
}
