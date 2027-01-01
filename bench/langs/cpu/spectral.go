// spectral-norm (Benchmarks Game): see spectral.rn. float64(...) stops
// FMA fusion, as in nbody.go.
package main

import (
	"fmt"
	"math"
)

func a(i, j int64) float64 { return 1.0 / float64((i+j)*(i+j+1)/2+i+1) }

func mulAv(v, out []float64) {
	for i := range v {
		s := 0.0
		for j := range v {
			s += float64(a(int64(i), int64(j)) * v[j])
		}
		out[i] = s
	}
}

func mulAtv(v, out []float64) {
	for i := range v {
		s := 0.0
		for j := range v {
			s += float64(a(int64(j), int64(i)) * v[j])
		}
		out[i] = s
	}
}

func mulAtAv(v, out, tmp []float64) {
	mulAv(v, tmp)
	mulAtv(tmp, out)
}

func main() {
	n := 3000
	u := make([]float64, n)
	for i := range u {
		u[i] = 1.0
	}
	v := make([]float64, n)
	tmp := make([]float64, n)
	for k := 0; k < 10; k++ {
		mulAtAv(u, v, tmp)
		mulAtAv(v, u, tmp)
	}
	vbv, vv := 0.0, 0.0
	for i := 0; i < n; i++ {
		vbv += float64(u[i] * v[i])
		vv += float64(v[i] * v[i])
	}
	fmt.Println(int64(math.Round(math.Sqrt(vbv/vv) * 1e9)))
}
