#[derive(Clone, Copy)]
struct Vec2 {
    x: f64,
    y: f64,
}

impl Vec2 {
    fn add(self, o: Vec2) -> Vec2 {
        Vec2 { x: self.x + o.x, y: self.y + o.y }
    }
    fn scale(self, k: f64) -> Vec2 {
        Vec2 { x: self.x * k, y: self.y * k }
    }
    fn dot(self, o: Vec2) -> f64 {
        self.x * o.x + self.y * o.y
    }
}

fn main() {
    let n: i64 = std::hint::black_box(500_000_000);
    let mut p = Vec2 { x: 0.0, y: 0.0 };
    let v = Vec2 { x: 0.5, y: -0.25 };
    let mut acc = 0.0;
    let mut i = 0;
    while i < n {
        p = p.add(v.scale(0.001));
        acc += p.dot(v);
        i += 1;
    }
    println!("{}", acc > 0.0);
}
