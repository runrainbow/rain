// The tasks for keys and TLS, as in secrets.rn. Go's bcrypt and OAuth2
// aren't in its standard library.
package main

import (
	"crypto/pbkdf2"
	"crypto/sha256"
	"crypto/subtle"
	"crypto/tls"
	"crypto/x509"
	"io"
	"net"
	"os"
	"strconv"
	"strings"
	"time"
)

const certs = "tests/fixtures/tls/"

func value[T any](v T, err error) T {
	if err != nil {
		panic(err)
	}
	return v
}

func tlsTask(task string, n int) (time.Duration, int64) {
	pair := value(tls.LoadX509KeyPair(certs+"localhost.pem", certs+"localhost.key"))
	server := &tls.Config{Certificates: []tls.Certificate{pair}}
	pool := x509.NewCertPool()
	pool.AppendCertsFromPEM(value(os.ReadFile(certs + "ca.pem")))
	client := &tls.Config{RootCAs: pool, ServerName: "localhost"}
	listener := value(net.Listen("tcp", "127.0.0.1:0"))
	at := "localhost:" + strconv.Itoa(listener.Addr().(*net.TCPAddr).Port)
	var sum int64
	start := time.Now()
	if task == "tls_handshake" {
		go func() {
			for i := 0; i < n; i++ {
				c := tls.Server(value(listener.Accept()), server)
				value(c.Write([]byte("x")))
				c.Close()
			}
		}()
		one := make([]byte, 1)
		for i := 0; i < n; i++ {
			c := value(tls.Dial("tcp", at, client))
			sum += int64(value(io.ReadFull(c, one)))
			c.Close()
		}
		return time.Since(start), sum
	}
	size := 100
	if task == "tls_bulk" {
		size = 65536
	}
	go func() {
		c := tls.Server(value(listener.Accept()), server)
		buffer := make([]byte, size)
		if task == "tls_bulk" {
			got := 0
			for got < n*size {
				got += value(c.Read(buffer))
			}
			value(c.Write([]byte(strconv.Itoa(got))))
		} else {
			back := []byte(strings.Repeat("b", 100))
			for i := 0; i < n; i++ {
				value(io.ReadFull(c, buffer))
				value(c.Write(back))
			}
		}
		c.Close()
	}()
	c := value(tls.Dial("tcp", at, client))
	message := []byte(strings.Repeat("a", size))
	buffer := make([]byte, 100)
	for i := 0; i < n; i++ {
		value(c.Write(message))
		if task != "tls_bulk" {
			sum += int64(value(io.ReadFull(c, buffer)))
		}
	}
	if task == "tls_bulk" {
		sum = int64(value(strconv.Atoi(string(buffer[:value(c.Read(buffer))]))))
	}
	return time.Since(start), sum
}

func secretTask(task string, n int) (time.Duration, int64) {
	if strings.HasPrefix(task, "tls_") {
		return tlsTask(task, n)
	}
	var sum int64
	start := time.Now()
	switch task {
	case "pbkdf2":
		for i := 0; i < n; i++ {
			k := value(pbkdf2.Key(sha256.New, "correct horse battery staple", []byte("salt"+strconv.Itoa(i)), 100000, 32))
			sum += int64(k[0]) + int64(k[31])
		}
	case "same_secret":
		a := strings.Repeat("0123456789abcdef", 4)
		b := []string{strings.Clone(a), strings.Repeat("0123456789abcdef", 3) + "0123456789abcdeF"}
		start = time.Now()
		for i := 0; i < n; i++ {
			sum += int64(subtle.ConstantTimeCompare([]byte(a), []byte(b[i%2])))
		}
	}
	return time.Since(start), sum
}
