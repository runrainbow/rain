// mandelbrot (Benchmarks Game's sum): see mandelbrot.rn. float64(...)
// stops FMA fusion, as in nbody.go.
package main

import "fmt"

func main() {
	n := 4000
	inside := 0
	for y := 0; y < n; y++ {
		ci := float64(2.0*float64(y))/float64(n) - 1.0
		for x := 0; x < n; x++ {
			cr := float64(2.0*float64(x))/float64(n) - 1.5
			zr, zi := 0.0, 0.0
			escaped := false
			for k := 0; k < 50; k++ {
				tr := float64(zr*zr) - float64(zi*zi) + cr
				ti := float64(2.0*zr*zi) + ci
				zr, zi = tr, ti
				if float64(zr*zr)+float64(zi*zi) > 4.0 {
					escaped = true
					break
				}
			}
			if !escaped {
				inside++
			}
		}
	}
	fmt.Println(inside)
}
