package main

import "fmt"

func main() {
	n := int64(300_000_000)
	total := int64(0)
	for i := int64(0); i < n; i++ {
		total += (i * i) % 7
	}
	fmt.Println(total)
}
