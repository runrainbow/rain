fn main() {
    let step: i64 = std::hint::black_box(3);
    let f: Box<dyn Fn(i64) -> i64> = Box::new(move |x| (x * step + 1) % 1_000_003);
    let mut x: i64 = 1;
    let mut i = 0;
    while i < std::hint::black_box(100_000_000) {
        x = f(x);
        i += 1;
    }
    println!("{x}");
}
