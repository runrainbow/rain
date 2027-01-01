fn main() {
    let n: i64 = std::hint::black_box(10_000_000);
    let mut values: Vec<i64> = Vec::new();
    let mut i = 0;
    while i < n {
        values.push(i % 1000);
        i += 1;
    }
    let mut total: i64 = 0;
    for _ in 0..40 {
        let mut j = 0;
        while j < values.len() {
            total += values[j];
            j += 1;
        }
        for v in &values {
            total += v;
        }
    }
    println!("{total}");
}
