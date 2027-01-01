package main

import "fmt"

type Vec2 struct{ x, y float64 }

func (a Vec2) add(o Vec2) Vec2       { return Vec2{a.x + o.x, a.y + o.y} }
func (a Vec2) scale(k float64) Vec2 { return Vec2{a.x * k, a.y * k} }
func (a Vec2) dot(o Vec2) float64   { return float64(a.x*o.x) + float64(a.y*o.y) }

func main() {
	p := Vec2{0, 0}
	v := Vec2{0.5, -0.25}
	acc := 0.0
	for i := 0; i < 500_000_000; i++ {
		p = p.add(v.scale(0.001))
		acc += p.dot(v)
	}
	fmt.Println(acc > 0.0)
}
