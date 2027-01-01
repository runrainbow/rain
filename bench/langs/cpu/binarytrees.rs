// binary-trees (Benchmarks Game): see binarytrees.rn.
struct Node {
    left: Option<Box<Node>>,
    right: Option<Box<Node>>,
}

impl Node {
    fn check(&self) -> i64 {
        let mut total = 1;
        if let Some(l) = &self.left {
            total += l.check();
        }
        if let Some(r) = &self.right {
            total += r.check();
        }
        total
    }
}

fn make(depth: i64) -> Box<Node> {
    if depth == 0 {
        return Box::new(Node { left: None, right: None });
    }
    Box::new(Node { left: Some(make(depth - 1)), right: Some(make(depth - 1)) })
}

fn main() {
    let max_depth: i64 = std::hint::black_box(18);
    let stretch = max_depth + 1;
    println!("stretch tree of depth {stretch} check: {}", make(stretch).check());
    let long_lived = make(max_depth);
    let mut d = 4;
    while d <= max_depth {
        let iterations: i64 = 1 << (max_depth - d + 4);
        let mut check = 0;
        for _ in 0..iterations {
            check += make(d).check();
        }
        println!("{iterations} trees of depth {d} check: {check}");
        d += 2;
    }
    println!("long lived tree of depth {max_depth} check: {}", long_lived.check());
}
