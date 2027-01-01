package main

import "fmt"

func main() {
	n := int64(10_000_000)
	var values []int64
	for i := int64(0); i < n; i++ {
		values = append(values, i%1000)
	}
	total := int64(0)
	for r := 0; r < 40; r++ {
		for j := 0; j < len(values); j++ {
			total += values[j]
		}
		for _, v := range values {
			total += v
		}
	}
	fmt.Println(total)
}
