// The same tasks as bench.rn, with Go's standard library.
package main

import (
	"archive/zip"
	"bytes"
	"compress/gzip"
	"encoding/csv"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/url"
	"os"
	"strconv"
	"strings"
	"time"
)

var urls = []string{
	"https://example.com/",
	"http://user:secret@api.example.com:8080/v1/people/42?fields=name,email&page=3#top",
	"https://www.example.org/a/long/path/to/some/page.html?utm_source=news&utm_medium=email",
	"http://127.0.0.1:3332/loops/12",
	"/search?q=rain+language&sort=newest",
	"https://cdn.example.net/assets/app-3f2a9c.js",
	"http://[2001:db8::1]:8443/status",
	"https://shop.example.com/items/9001?color=blue&size=10&ref=home#reviews",
}
var refs = []string{"../images/logo.png", "/about", "page2.html?x=1", "./a/./b/../c", "https://other.example.com/x", "?page=2"}

const text = "Rain & Reflect: 100% of the café's orders / day = fast?"
const form = "name=Ada+Lovelace&email=ada%40example.com&city=London&page=3&sort=newest&tags=a&tags=b&note=caf%C3%A9+at+noon%2C+maybe"
const cookies = "sid=3f9a8c7b6d5e4f3a2b1c0d9e8f7a6b5c; theme=dark; lang=en-GB; _ga=GA1.2.1234567890.1700000000; csrftoken=Zm9vYmFyYmF6cXV4; seen=1; tz=Europe/London; cart=9001.42.7"
const setCookie = "sid=3f9a8c7b6d5e4f3a2b1c0d9e8f7a6b5c; Path=/app; Domain=example.com; Expires=Wed, 21 Oct 2026 07:28:00 GMT; Max-Age=86400; HttpOnly; Secure; SameSite=Lax"

func must[T any](v T, err error) T {
	if err != nil {
		panic(err)
	}
	return v
}

func plainCSV() string {
	var b strings.Builder
	for i := 1; i <= 100_000; i++ {
		fmt.Fprintf(&b, "%d,person number %d,person%d@example.com,%d,2026-01-01,note note note\n", i, i, i, i/4)
	}
	return b.String()
}

func quotedCSV() string {
	var b strings.Builder
	for i := 1; i <= 100_000; i++ {
		fmt.Fprintf(&b, "%d,\"person \"\"number\"\" %d\",\"London, UK\",\"two\nlines\",\"plain\",end\n", i, i)
	}
	return b.String()
}

type person struct {
	ID     int      `json:"id"`
	Name   string   `json:"name"`
	Email  string   `json:"email"`
	Score  float64  `json:"score"`
	Active bool     `json:"active"`
	Tags   []string `json:"tags"`
	Note   string   `json:"note"`
}

type people struct {
	People []person `json:"people"`
}

func peopleJSON() []byte {
	var b strings.Builder
	b.WriteString(`{"people":[`)
	for i := 1; i <= 2000; i++ {
		if i > 1 {
			b.WriteString(",")
		}
		fmt.Fprintf(&b, `{"id":%d,"name":"person number %d","email":"person%d@example.com","score":%d.5,"active":%v,"tags":["reader","writer"],"note":"one line\nand a \"quoted\" café"}`, i, i, i, i, i%2 == 0)
	}
	b.WriteString("]}")
	return []byte(b.String())
}

func logText() []byte {
	var b bytes.Buffer
	for i := 1; i <= 12000; i++ {
		fmt.Fprintf(&b, "2026-12-27T10:00:00Z INFO app.web: request served -- path: /loops/%d -- ms: %d\n", i*7919%10007, i*31%977)
	}
	return b.Bytes()
}

func pack(data []byte) []byte {
	var b bytes.Buffer
	w := gzip.NewWriter(&b)
	must(w.Write(data))
	must(0, w.Close())
	return b.Bytes()
}

func unpack(data []byte) []byte {
	return must(io.ReadAll(must(gzip.NewReader(bytes.NewReader(data)))))
}

func zipOf(names []string, data []byte) []byte {
	var b bytes.Buffer
	z := zip.NewWriter(&b)
	for _, name := range names {
		must(must(z.Create(name)).Write(data))
	}
	must(0, z.Close())
	return b.Bytes()
}

func main() {
	task := os.Args[1]
	n := must(strconv.Atoi(os.Args[2]))
	port := os.Args[3]
	sum := 0
	var start time.Time
	switch task {
	case "csv", "csv_quoted":
		t := plainCSV()
		if task == "csv_quoted" {
			t = quotedCSV()
		}
		start = time.Now()
		for i := 0; i < n; i++ {
			r := csv.NewReader(strings.NewReader(t))
			for {
				row, err := r.Read()
				if err == io.EOF {
					break
				}
				must(row, err)
				for _, c := range row {
					sum += len(c)
				}
				sum++
			}
		}
	case "csv_build":
		rows := must(csv.NewReader(strings.NewReader(quotedCSV())).ReadAll())
		start = time.Now()
		for i := 0; i < n; i++ {
			var b bytes.Buffer
			w := csv.NewWriter(&b)
			must(0, w.WriteAll(rows))
			sum += len(b.String())
		}
	case "uri_parse":
		start = time.Now()
		for i := 0; i < n; i++ {
			u := must(url.Parse(urls[i%len(urls)]))
			h := len(u.Hostname())
			if strings.HasPrefix(u.Host, "[") {
				h += 2
			}
			sum += len(u.Path) + h + len(u.RawQuery)
		}
	case "uri_text":
		all := []*url.URL{}
		for _, t := range urls {
			all = append(all, must(url.Parse(t)))
		}
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(all[i%len(all)].String())
		}
	case "uri_resolve":
		base := must(url.Parse("https://example.com/docs/guide/page1.html?x=0"))
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(must(base.Parse(refs[i%len(refs)])).String())
		}
	case "escape":
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(url.QueryEscape(text))
		}
	case "unescape":
		t := url.QueryEscape(text)
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(must(url.QueryUnescape(t)))
		}
	case "form_read":
		start = time.Now()
		for i := 0; i < n; i++ {
			p := must(url.ParseQuery(form))
			sum += len(p.Get("email")) + len(p.Get("note"))
		}
	case "form_write":
		start = time.Now()
		for i := 0; i < n; i++ {
			p := url.Values{}
			p.Add("city", "London")
			p.Add("email", "ada@example.com")
			p.Add("name", "Ada Lovelace")
			p.Add("note", "café at noon, maybe")
			sum += len(p.Encode())
		}
	case "cookies_read":
		r := http.Request{Header: http.Header{"Cookie": {cookies}}}
		start = time.Now()
		for i := 0; i < n; i++ {
			all := r.Cookies()
			for _, c := range all {
				if c.Name == "sid" || c.Name == "cart" {
					sum += len(c.Value)
				}
			}
			sum += len(all)
		}
	case "cookie_write":
		at := time.Unix(1_792_567_680, 0)
		start = time.Now()
		for i := 0; i < n; i++ {
			c := http.Cookie{Name: "sid", Value: "3f9a8c7b6d5e4f3a", Path: "/app", Expires: at, HttpOnly: true, Secure: true, SameSite: http.SameSiteLaxMode}
			sum += len(c.String())
		}
	case "set_cookie_read":
		start = time.Now()
		for i := 0; i < n; i++ {
			c := must(http.ParseSetCookie(setCookie))
			sum += len(c.Value) + int(c.Expires.Unix()%1000)
		}
	case "get_small", "get_big", "get_chunked":
		u := "http://127.0.0.1:" + port + "/" + strings.TrimPrefix(task, "get_")
		start = time.Now()
		for i := 0; i < n; i++ {
			r := must(http.Get(u))
			b := must(io.ReadAll(r.Body))
			r.Body.Close()
			sum += len(b) + r.StatusCode
		}
	case "json_parse":
		t := peopleJSON()
		start = time.Now()
		for i := 0; i < n; i++ {
			var v any
			must(0, json.Unmarshal(t, &v))
			sum += len(v.(map[string]any))
		}
	case "json_write":
		var v any
		must(0, json.Unmarshal(peopleJSON(), &v))
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(string(must(json.Marshal(v))))
		}
	case "json_struct_read":
		t := peopleJSON()
		start = time.Now()
		for i := 0; i < n; i++ {
			var v people
			must(0, json.Unmarshal(t, &v))
			sum += len(v.People) + len(v.People[7].Note)
		}
	case "json_struct_write":
		var v people
		must(0, json.Unmarshal(peopleJSON(), &v))
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(string(must(json.Marshal(v))))
		}
	case "gzip_pack":
		data := logText()
		start = time.Now()
		for i := 0; i < n; i++ {
			if len(pack(data)) < len(data)/3 {
				sum++
			}
		}
	case "gzip_unpack":
		packed := pack(logText())
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(unpack(packed))
		}
	case "gzip_small":
		data := logText()[:1000]
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(unpack(pack(data)))
		}
	case "gzip_stream":
		packed := pack(logText())
		part := make([]byte, 4096)
		start = time.Now()
		for i := 0; i < n; i++ {
			r := must(gzip.NewReader(bytes.NewReader(packed)))
			for {
				got, err := r.Read(part)
				sum += got
				if err == io.EOF {
					break
				}
				must(got, err)
			}
		}
	case "zip_write", "zip_read":
		data := logText()[:2000]
		names := make([]string, 300)
		for k := range names {
			names[k] = fmt.Sprintf("folder/file %d.txt", k)
		}
		packed := zipOf(names, data)
		start = time.Now()
		for i := 0; i < n; i++ {
			if task == "zip_write" {
				if len(zipOf(names, data)) > 30000 {
					sum++
				}
				continue
			}
			z := must(zip.NewReader(bytes.NewReader(packed), int64(len(packed))))
			for k := range names {
				f := must(z.Open(fmt.Sprintf("folder/file %d.txt", k)))
				sum += len(must(io.ReadAll(f)))
			}
		}
	case "json_quote":
		t := strings.Repeat("a \"quoted\" line\n\tand a \\ path, then plain text to the end of it\n", 20)
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += len(string(must(json.Marshal(t))))
		}
	case "log_line", "log_off":
		f := must(os.OpenFile("/dev/null", os.O_WRONLY, 0))
		l := slog.New(slog.NewTextHandler(f, nil)).With("source", "app.web")
		start = time.Now()
		if task == "log_line" {
			for i := 0; i < n; i++ {
				l.Info("request served", "path", "/loops/12", "status", 200, "ms", 12.5)
				sum++
			}
		} else {
			for i := 0; i < n; i++ {
				l.Debug("request served", "i", i)
				sum++
			}
		}
	case "options":
		args := []string{"-v", "--name=ada", "--count", "3", "-o", "out.txt", "first.txt", "second.txt"}
		start = time.Now()
		for i := 0; i < n; i++ {
			p := flag.NewFlagSet("x", flag.ContinueOnError)
			p.Bool("v", false, "say more")
			name := p.String("name", "", "who")
			p.String("count", "", "how many")
			p.String("o", "", "where")
			must(0, p.Parse(args))
			sum += p.NArg() + p.NFlag() + len(*name)
		}
	case "file_small", "file_lines", "file_gets", "file_copy", "dir_glob", "io_lines", "time_parts", "time_zone", "time_wall", "zone_load", "process_run", "env_read":
		took, sum := systemTask(task, n)
		fmt.Println(took.Seconds(), sum)
		return
	case "pbkdf2", "same_secret", "tls_handshake", "tls_bulk", "tls_echo":
		took, sum := secretTask(task, n)
		fmt.Println(took.Seconds(), sum)
		return
	default:
		took, sum := numberTask(task, n)
		fmt.Println(took.Seconds(), sum)
		return
	}
	fmt.Println(time.Since(start).Seconds(), sum)
}
