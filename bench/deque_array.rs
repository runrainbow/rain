fn main() {
    let n: i64 = std::hint::black_box(1_000_000);
    let mut q: Vec<i64> = Vec::new();
    let mut total: i64 = 0;
    let mut i = 0;
    while i < 1_000 {
        q.push(i);
        i += 1;
    }
    let mut j: i64 = 0;
    while j < 2 * n {
        if !q.is_empty() {
            let x = q.remove(0);
            total += x;
            q.push((x + j) % n);
        }
        j += 1;
    }
    println!("{total}");
    println!("{}", q.len());
}
