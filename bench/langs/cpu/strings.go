package main

import (
	"fmt"
	"strings"
	"unicode/utf8"
)

func main() {
	words, chars := 0, 0
	for i := 0; i < 3_000_000; i++ {
		line := fmt.Sprintf("item %d has some words in it", i)
		words += len(strings.Fields(line))
		chars += utf8.RuneCountInString(line)
	}
	fmt.Println(words)
	fmt.Println(chars)
}
