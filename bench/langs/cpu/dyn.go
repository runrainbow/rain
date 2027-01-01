package main

import (
	"fmt"
	"strconv"
)

type Shape interface{ Area() float64 }

type Square struct{ side float64 }

func (s *Square) Area() float64 { return s.side * s.side }

type Circle struct{ r float64 }

func (c *Circle) Area() float64 { return 3.0 * c.r * c.r }

func main() {
	var shapes []Shape
	for k := 0; k < 1000; k++ {
		if k%2 == 0 {
			shapes = append(shapes, &Square{1.5})
		} else {
			shapes = append(shapes, &Circle{0.5})
		}
	}
	total := 0.0
	for r := 0; r < 300_000; r++ {
		for _, s := range shapes {
			total += s.Area()
		}
	}
	fmt.Println(strconv.FormatFloat(total, 'f', 1, 64))
}
