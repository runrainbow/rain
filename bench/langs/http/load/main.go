// A small HTTP/1.1 load generator, since wrk isn't installed and ab is
// single-threaded (it tops out before the faster servers do). C
// connections each send GET / and read the response, over and over, for
// a warmup and then for the measured time. Prints one JSON line:
// requests per second and latency percentiles.
//
//	load -addr 127.0.0.1:8091 -c 64 -d 10s -warmup 2s
package main

import (
	"bufio"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

func main() {
	addr := flag.String("addr", "127.0.0.1:8091", "server address")
	conns := flag.Int("c", 64, "connections")
	dur := flag.Duration("d", 10*time.Second, "measured time")
	warmup := flag.Duration("warmup", 2*time.Second, "time before measuring")
	flag.Parse()

	req := []byte("GET / HTTP/1.1\r\nHost: " + *addr + "\r\n\r\n")
	var measuring, stop atomic.Bool
	var errors atomic.Int64
	lat := make([][]time.Duration, *conns)
	var wg sync.WaitGroup
	for i := 0; i < *conns; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			c, err := net.Dial("tcp", *addr)
			if err != nil {
				errors.Add(1)
				return
			}
			defer c.Close()
			r := bufio.NewReaderSize(c, 16384)
			for !stop.Load() {
				start := time.Now()
				if _, err := c.Write(req); err != nil {
					errors.Add(1)
					return
				}
				if err := readResponse(r); err != nil {
					errors.Add(1)
					return
				}
				if measuring.Load() {
					lat[i] = append(lat[i], time.Since(start))
				}
			}
		}(i)
	}
	time.Sleep(*warmup)
	measuring.Store(true)
	t0 := time.Now()
	time.Sleep(*dur)
	measuring.Store(false)
	elapsed := time.Since(t0)
	stop.Store(true)
	wg.Wait()

	var all []time.Duration
	for _, l := range lat {
		all = append(all, l...)
	}
	sort.Slice(all, func(a, b int) bool { return all[a] < all[b] })
	pct := func(p float64) float64 {
		if len(all) == 0 {
			return 0
		}
		return float64(all[int(p*float64(len(all)-1))].Microseconds()) / 1000
	}
	json.NewEncoder(os.Stdout).Encode(map[string]any{
		"requests": len(all),
		"rps":      float64(len(all)) / elapsed.Seconds(),
		"p50_ms":   pct(0.50),
		"p99_ms":   pct(0.99),
		"max_ms":   pct(1.0),
		"errors":   errors.Load(),
	})
}

// readResponse reads one response: the status line, headers, and a body
// of Content-Length bytes or in chunks.
func readResponse(r *bufio.Reader) error {
	status, err := r.ReadString('\n')
	if err != nil {
		return err
	}
	if !strings.HasPrefix(status, "HTTP/1.1 200") {
		return fmt.Errorf("status %q", status)
	}
	length, chunked := -1, false
	for {
		line, err := r.ReadString('\n')
		if err != nil {
			return err
		}
		line = strings.TrimRight(line, "\r\n")
		if line == "" {
			break
		}
		k, v, _ := strings.Cut(line, ":")
		switch strings.ToLower(k) {
		case "content-length":
			length, _ = strconv.Atoi(strings.TrimSpace(v))
		case "transfer-encoding":
			chunked = strings.Contains(strings.ToLower(v), "chunked")
		}
	}
	if chunked {
		for {
			line, err := r.ReadString('\n')
			if err != nil {
				return err
			}
			n, err := strconv.ParseInt(strings.TrimSpace(line), 16, 64)
			if err != nil {
				return err
			}
			if _, err := io.CopyN(io.Discard, r, n+2); err != nil {
				return err
			}
			if n == 0 {
				return nil
			}
		}
	}
	if length < 0 {
		return fmt.Errorf("no length")
	}
	_, err = io.CopyN(io.Discard, r, int64(length))
	return err
}
