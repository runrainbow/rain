use std::collections::VecDeque;

fn main() {
    let n: i64 = std::hint::black_box(1_000_000);
    let mut q: VecDeque<i64> = VecDeque::new();
    let mut i = 0;
    while i < n {
        q.push_back(i);
        i += 1;
    }
    let mut total: i64 = 0;
    while let Some(x) = q.pop_front() {
        total += x;
    }
    let mut i = 0;
    while i < 1_000 {
        q.push_back(i);
        i += 1;
    }
    let mut j: i64 = 0;
    while j < 20 * n {
        if let Some(x) = q.pop_front() {
            total += x;
            q.push_back((x + j) % n);
        }
        j += 1;
    }
    println!("{total}");
    println!("{}", q.len());
}
