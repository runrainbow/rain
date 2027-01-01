// What the HTTP client tasks fetch from. Prints its port, and stops when
// its input ends.
package main

import (
	"bytes"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"strconv"
)

func main() {
	big := bytes.Repeat([]byte("abcdefgh"), 1<<20)
	serve := func(path string, body []byte, chunked bool) {
		http.HandleFunc(path, func(w http.ResponseWriter, _ *http.Request) {
			h := w.Header()
			h.Set("Content-Type", "text/plain; charset=utf-8")
			h.Set("Cache-Control", "no-store")
			h.Set("X-Request-Id", "3f9a8c7b6d5e")
			if !chunked {
				h.Set("Content-Length", strconv.Itoa(len(body)))
				w.Write(body)
				return
			}
			for i := 0; i < len(body); i += 16384 {
				w.Write(body[i : i+16384])
				w.(http.Flusher).Flush()
			}
		})
	}
	serve("/small", []byte("Hello, World!"), false)
	serve("/big", big, false)
	serve("/chunked", big[:1<<20], true)
	l, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		panic(err)
	}
	fmt.Println(l.Addr().(*net.TCPAddr).Port)
	go func() {
		io.Copy(io.Discard, os.Stdin)
		os.Exit(0)
	}()
	http.Serve(l, nil)
}
