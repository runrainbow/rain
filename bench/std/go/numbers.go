// The tasks for big integers and fractions, as in numbers.rn, with
// math/big. A new number is made for each result, as Rain does.
package main

import (
	"math/big"
	"strings"
	"time"
)

func digits(count int, seed int64) string {
	var b strings.Builder
	b.WriteByte('7')
	x := seed
	for b.Len() < count {
		x = (x*1103515245 + 12345) % 2147483648
		b.WriteByte(byte('0' + x/65536%10))
	}
	return b.String()
}

func parsed(text string, base int) *big.Int {
	v, ok := new(big.Int).SetString(text, base)
	if !ok {
		panic(text)
	}
	return v
}

func bigOf(count int, seed int64) *big.Int { return parsed(digits(count, seed), 10) }

func check(n *big.Int) int {
	return int(new(big.Int).Mod(n, big.NewInt(1000000007)).Int64())
}

func add(a, b *big.Int) *big.Int { return new(big.Int).Add(a, b) }
func mul(a, b *big.Int) *big.Int { return new(big.Int).Mul(a, b) }
func div(a, b *big.Int) *big.Int { return new(big.Int).Div(a, b) }
func mod(a, b *big.Int) *big.Int { return new(big.Int).Mod(a, b) }

func numberTask(task string, n int) (time.Duration, int) {
	sum := 0
	start := time.Now()
	switch task {
	case "big_parse", "big_parse_long":
		text := digits(map[string]int{"big_parse": 1000, "big_parse_long": 50000}[task], 1)
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += check(parsed(text, 10))
		}
	case "big_text", "big_text_long":
		v := bigOf(map[string]int{"big_text": 1000, "big_text_long": 50000}[task], 2)
		start = time.Now()
		for i := 0; i < n; i++ {
			t := v.String()
			sum += len(t) + int(t[700])
		}
	case "big_hex":
		v := bigOf(1000, 3)
		start = time.Now()
		for i := 0; i < n; i++ {
			t := v.Text(16)
			sum += len(t)
			if parsed(t, 16).Cmp(v) == 0 {
				sum++
			}
		}
	case "big_small":
		x, a, c, m := big.NewInt(12345), big.NewInt(1103515245), big.NewInt(12345), big.NewInt(2305843009213693951)
		start = time.Now()
		for i := 0; i < n; i++ {
			x = mod(add(mul(x, a), c), m)
		}
		sum = check(x)
	case "big_add":
		for i := 0; i < n; i++ {
			a, b := big.NewInt(0), big.NewInt(1)
			for k := 0; k < 10000; k++ {
				a, b = b, add(a, b)
			}
			sum += check(a)
		}
	case "big_mul", "big_mul_mid", "big_mul_long":
		size := map[string]int{"big_mul": 300, "big_mul_mid": 3000, "big_mul_long": 100000}[task]
		a, b := bigOf(size, 4), bigOf(size, 5)
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += mul(a, b).BitLen()
		}
		took := time.Since(start)
		return took, sum + check(mul(a, b))
	case "big_div", "big_div_long":
		size := map[string]int{"big_div": 300, "big_div_long": 20000}[task]
		a, b := bigOf(size*2, 6), bigOf(size, 7)
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += div(a, b).BitLen()
		}
		took := time.Since(start)
		return took, sum + check(div(a, b))
	case "big_modpow":
		base, exponent, m := bigOf(300, 8), bigOf(300, 9), bigOf(308, 10)
		start = time.Now()
		for i := 0; i < n; i++ {
			r := big.NewInt(1)
			for k := exponent.BitLen() - 1; k >= 0; k-- {
				r = mod(mul(r, r), m)
				if exponent.Bit(k) == 1 {
					r = mod(mul(r, base), m)
				}
			}
			sum += check(r)
		}
	case "big_gcd":
		g := bigOf(100, 11)
		a, b := mul(bigOf(1000, 12), g), mul(bigOf(1000, 13), g)
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += new(big.Int).GCD(nil, nil, a, b).BitLen()
		}
	case "big_factorial":
		for i := 0; i < n; i++ {
			sum += check(new(big.Int).MulRange(1, 3000))
		}
	case "big_pow":
		for i := 0; i < n; i++ {
			sum += new(big.Int).Exp(big.NewInt(3), big.NewInt(50000), nil).BitLen()
		}
	case "big_isqrt":
		a := bigOf(2000, 14)
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += new(big.Int).Sqrt(a).BitLen()
		}
	case "big_pi":
		for i := 0; i < n; i++ {
			sum += piDigits(1000)
		}
	case "rational_small":
		x, half, seventh := big.NewRat(1, 3), big.NewRat(1, 2), big.NewRat(1, 7)
		start = time.Now()
		for i := 0; i < n; i++ {
			x = new(big.Rat).Add(new(big.Rat).Mul(x, half), seventh)
			if i%8 == 7 {
				x = big.NewRat(1, 3)
			}
		}
		sum = check(x.Num()) + check(x.Denom())
	case "rational_sum":
		for i := 0; i < n; i++ {
			h := new(big.Rat)
			for k := int64(1); k <= 1000; k++ {
				h = new(big.Rat).Add(h, big.NewRat(1, k))
			}
			sum += check(h.Num()) + check(h.Denom())
		}
	default:
		sum = -1
	}
	return time.Since(start), sum
}

func piDigits(count int) int {
	q, r, t := big.NewInt(1), big.NewInt(0), big.NewInt(1)
	k, sum, seen := int64(1), 0, 0
	for seen < count {
		odd := big.NewInt(2*k + 1)
		r = mul(add(mul(q, big.NewInt(2)), r), odd)
		t = mul(t, odd)
		q = mul(q, big.NewInt(k))
		k++
		if q.Cmp(r) > 0 {
			continue
		}
		d := div(add(mul(q, big.NewInt(3)), r), t)
		if d.Cmp(div(add(mul(q, big.NewInt(4)), r), t)) != 0 {
			continue
		}
		seen++
		sum += int(d.Int64()) * (seen % 97)
		r = mul(new(big.Int).Sub(r, mul(d, t)), big.NewInt(10))
		q = mul(q, big.NewInt(10))
	}
	return sum
}
