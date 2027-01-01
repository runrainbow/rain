package main

import "fmt"

func main() {
	n := int64(1_000_000)
	h := map[int64]int64{}
	for i := int64(0); i < n; i++ {
		h[i] = i * 2
	}
	total := int64(0)
	for j := int64(0); j < 5*n; j++ {
		total += h[j%n]
	}
	fmt.Println(total)
	fmt.Println(len(h))
}
