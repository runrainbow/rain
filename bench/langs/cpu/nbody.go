// n-body (Benchmarks Game): see nbody.rn. Products are wrapped in
// float64(...) so Go doesn't fuse them into FMA instructions, which the
// other languages don't use; that keeps the outputs identical.
package main

import (
	"fmt"
	"math"
)

const (
	pi        = 3.141592653589793
	solarMass = 4.0 * pi * pi
	days      = 365.24
	n         = 5
)

func energy(x, y, z, vx, vy, vz, m []float64) float64 {
	e := 0.0
	for i := 0; i < n; i++ {
		e += float64(0.5*m[i]) * (float64(vx[i]*vx[i]) + float64(vy[i]*vy[i]) + float64(vz[i]*vz[i]))
		for j := i + 1; j < n; j++ {
			dx := x[i] - x[j]
			dy := y[i] - y[j]
			dz := z[i] - z[j]
			e -= float64(m[i]*m[j]) / math.Sqrt(float64(dx*dx)+float64(dy*dy)+float64(dz*dz))
		}
	}
	return e
}

func advance(x, y, z, vx, vy, vz, m []float64, dt float64) {
	for i := 0; i < n; i++ {
		for j := i + 1; j < n; j++ {
			dx := x[i] - x[j]
			dy := y[i] - y[j]
			dz := z[i] - z[j]
			d2 := float64(dx*dx) + float64(dy*dy) + float64(dz*dz)
			mag := dt / (d2 * math.Sqrt(d2))
			mj := m[j] * mag
			vx[i] -= float64(dx * mj)
			vy[i] -= float64(dy * mj)
			vz[i] -= float64(dz * mj)
			mi := m[i] * mag
			vx[j] += float64(dx * mi)
			vy[j] += float64(dy * mi)
			vz[j] += float64(dz * mi)
		}
	}
	for i := 0; i < n; i++ {
		x[i] += float64(dt * vx[i])
		y[i] += float64(dt * vy[i])
		z[i] += float64(dt * vz[i])
	}
}

func main() {
	x := []float64{0.0, 4.84143144246472090e+00, 8.34336671824457987e+00, 1.28943695621391310e+01, 1.53796971148509165e+01}
	y := []float64{0.0, -1.16032004402742839e+00, 4.12479856412430479e+00, -1.51111514016986312e+01, -2.59193146099879641e+01}
	z := []float64{0.0, -1.03622044471123109e-01, -4.03523417114321381e-01, -2.23307578892655734e-01, 1.79258772950371181e-01}
	vx := []float64{0.0, 1.66007664274403694e-03 * days, -2.76742510726862411e-03 * days, 2.96460137564761618e-03 * days, 2.68067772490389322e-03 * days}
	vy := []float64{0.0, 7.69901118419740425e-03 * days, 4.99852801234917238e-03 * days, 2.37847173959480950e-03 * days, 1.62824170038242295e-03 * days}
	vz := []float64{0.0, -6.90460016972063023e-05 * days, 2.30417297573763929e-05 * days, -2.96589568540237556e-05 * days, -9.51592254519715870e-05 * days}
	m := []float64{solarMass, 9.54791938424326609e-04 * solarMass, 2.85885980666130812e-04 * solarMass, 4.36624404335156298e-05 * solarMass, 5.15138902046611451e-05 * solarMass}
	px, py, pz := 0.0, 0.0, 0.0
	for i := 0; i < n; i++ {
		px += float64(vx[i] * m[i])
		py += float64(vy[i] * m[i])
		pz += float64(vz[i] * m[i])
	}
	vx[0] = -px / solarMass
	vy[0] = -py / solarMass
	vz[0] = -pz / solarMass
	fmt.Println(int64(math.Round(energy(x, y, z, vx, vy, vz, m) * 1e9)))
	for s := 0; s < 10_000_000; s++ {
		advance(x, y, z, vx, vy, vz, m, 0.01)
	}
	fmt.Println(int64(math.Round(energy(x, y, z, vx, vy, vz, m) * 1e9)))
}
