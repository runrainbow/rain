package main

import "fmt"

// A function value held in a variable the compiler can't see through,
// like Rust's Box<dyn Fn>.
var f func(int64) int64

func main() {
	step := int64(3)
	f = func(x int64) int64 { return (x*step + 1) % 1_000_003 }
	x := int64(1)
	for i := 0; i < 100_000_000; i++ {
		x = f(x)
	}
	fmt.Println(x)
}
