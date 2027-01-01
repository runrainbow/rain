// The tasks for files, folders, paths, time and processes, as in system.rn.
package main

import (
	"bufio"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"
)

const logLine = "2026-12-27T21:56:03Z INFO request finished method=GET path=/loops/12 status=200\n"

func systemTask(task string, n int) (time.Duration, int64) {
	var sum int64
	dir := must(os.MkdirTemp("", "go-bench"))
	defer os.RemoveAll(dir)
	path := filepath.Join(dir, "file.txt")
	write := func(p, text string) {
		if err := os.WriteFile(p, []byte(text), 0o644); err != nil {
			panic(err)
		}
	}
	start := time.Now()
	switch task {
	case "file_small":
		text := strings.Repeat(logLine, 10)
		for i := 0; i < n; i++ {
			write(path, text)
			sum += must(os.Stat(path)).Size() + int64(len(string(must(os.ReadFile(path)))))
			os.Remove(path)
		}
	case "file_lines", "file_gets", "io_lines":
		count := map[string]int{"file_lines": 100000, "file_gets": 20000, "io_lines": 50000}[task]
		text := strings.Repeat(logLine, count)
		if task != "io_lines" {
			write(path, text)
		}
		start = time.Now()
		for i := 0; i < n; i++ {
			var from io.Reader = strings.NewReader(text)
			if task != "io_lines" {
				from = must(os.Open(path))
			}
			s := bufio.NewScanner(from)
			for s.Scan() {
				sum += int64(len(s.Text()))
			}
			if c, ok := from.(io.Closer); ok {
				c.Close()
			}
		}
	case "file_copy":
		write(path, strings.Repeat(logLine, 400000))
		to := filepath.Join(dir, "copy.txt")
		start = time.Now()
		for i := 0; i < n; i++ {
			a, b := must(os.Open(path)), must(os.Create(to))
			must(io.Copy(b, a))
			a.Close()
			b.Close()
			sum += must(os.Stat(to)).Size()
		}
	case "dir_glob":
		for a := 0; a < 40; a++ {
			sub := filepath.Join(dir, "d"+strconv.Itoa(a), "inner")
			os.MkdirAll(sub, 0o755)
			for b := 0; b < 25; b++ {
				write(filepath.Join(sub, "f"+strconv.Itoa(b)+".txt"), "")
				write(filepath.Join(sub, "f"+strconv.Itoa(b)+".md"), "")
			}
		}
		start = time.Now()
		for i := 0; i < n; i++ {
			filepath.WalkDir(dir, func(p string, d fs.DirEntry, err error) error {
				if ok, _ := filepath.Match("*.txt", d.Name()); ok {
					sum++
				}
				return nil
			})
		}
	case "time_parts":
		for i := 0; i < n; i++ {
			t := time.Unix(int64(i)*7919+951782400, 0).UTC()
			sum += int64(t.Year() + int(t.Month()) + t.Day() + t.Hour() + t.Minute() + t.Second())
		}
	case "time_zone", "time_wall":
		zone := must(time.LoadLocation("America/New_York"))
		start = time.Now()
		for i := 0; i < n; i++ {
			if task == "time_zone" {
				t := time.Unix(int64(i)*7919+951782400, 0).In(zone)
				sum += int64(t.Hour() + t.Day())
			} else {
				sum += time.Date(2000+i%30, time.Month(1+i%12), 1+i%28, 12, 30, 0, 0, zone).Unix()
			}
		}
	case "zone_load":
		for i := 0; i < n; i++ {
			if must(time.LoadLocation("Europe/Berlin")).String() == "Europe/Berlin" {
				sum++
			}
		}
	case "process_run":
		for i := 0; i < n; i++ {
			sum += int64(len(must(exec.Command("/bin/echo", "hello").Output())))
		}
	case "env_read":
		os.Setenv("RAIN_BENCH", "value")
		for i := 0; i < n; i++ {
			sum += int64(len(os.Getenv("RAIN_BENCH")))
		}
	}
	return time.Since(start), sum
}
