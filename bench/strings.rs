fn main() {
    let n: i64 = std::hint::black_box(3_000_000);
    let mut words: i64 = 0;
    let mut chars: i64 = 0;
    let mut i = 0;
    while i < n {
        let line = format!("item {i} has some words in it");
        words += line.split_whitespace().collect::<Vec<_>>().len() as i64;
        chars += line.chars().count() as i64;
        i += 1;
    }
    println!("{words}");
    println!("{chars}");
}
