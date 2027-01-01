trait Shape {
    fn area(&self) -> f64;
}

struct Square {
    side: f64,
}
impl Shape for Square {
    fn area(&self) -> f64 {
        self.side * self.side
    }
}

struct Circle {
    r: f64,
}
impl Shape for Circle {
    fn area(&self) -> f64 {
        3.0 * self.r * self.r
    }
}

fn main() {
    let n = std::hint::black_box(1000);
    let mut shapes: Vec<Box<dyn Shape>> = Vec::new();
    for k in 0..n {
        if k % 2 == 0 {
            shapes.push(Box::new(Square { side: 1.5 }));
        } else {
            shapes.push(Box::new(Circle { r: 0.5 }));
        }
    }
    let mut total = 0.0;
    for _ in 0..300_000 {
        for s in &shapes {
            total += s.area();
        }
    }
    println!("{:?}", total);
}
