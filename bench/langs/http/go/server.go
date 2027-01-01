// The throughput benchmark's server: "Hello, World!" with net/http.
package main

import (
	"net/http"
	"os"
)

func main() {
	port := "8092"
	if len(os.Args) > 1 {
		port = os.Args[1]
	}
	body := []byte("Hello, World!")
	http.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "text/plain")
		w.Write(body)
	})
	println("listening")
	http.ListenAndServe("127.0.0.1:"+port, nil)
}
